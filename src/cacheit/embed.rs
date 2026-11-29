//! Embedding vectors through the cache: `/v1/embeddings` and Misty's retrieval share one namespace, so a text embedded
//! by one is found by the other.
//!
//! A key is the hash of the model's identity and the text. The identity is the model's id, the size of its file and
//! when the file was written (see `identity`), so a model that is replaced by another file under the same name
//! makes new keys instead of serving the old vectors. A vector is stored as `MME1`, its length, and its floats.
//!
//! Only the texts that are not in the cache go to the model, and what comes back is stored. Anything that goes wrong
//! on the way (a daemon that does not answer, bytes that do not decode) is a miss: the model is asked, as before.

use std::sync::Arc;
use std::time::UNIX_EPOCH;

use axum::body::Body;
use axum::response::Response;
use futures::StreamExt;
use serde_json::{json, Value};

use super::{of, Cache, Feature, EMBED_NS};
use crate::engine::{Fail, Target};
use crate::hub::{ApiError, Hub};

/// How many lookups (and stores) run at once.
const PARALLEL: usize = 16;

/// What makes two runs of a model give the same vectors: its id, its file's size and its file's time.
/// `None` for a model that is not a local file (`ollama/...`), and for a name that does not resolve.
pub fn identity(hub: &Hub, model: &str) -> Option<String> {
    let Ok(Target::Llama(e)) = hub.engine.resolve(model) else {
        return None;
    };
    let mtime = std::fs::metadata(&e.path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(format!("{}|{}|{mtime}", e.id, e.size_bytes))
}

fn key(identity: &str, text: &str) -> String {
    blake3::hash(format!("{identity}\0{text}").as_bytes())
        .to_hex()
        .to_string()
}

const MAGIC: &[u8; 4] = b"MME1";

pub fn encode(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + v.len() * 4);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&(v.len() as u32).to_le_bytes());
    for x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

pub fn decode(b: &[u8]) -> Option<Vec<f32>> {
    if b.len() < 8 || &b[..4] != MAGIC {
        return None;
    }
    let n = u32::from_le_bytes(b[4..8].try_into().ok()?) as usize;
    if n == 0 || b.len() != 8 + n * 4 {
        return None;
    }
    Some(
        b[8..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect(),
    )
}

/// What the cache had for a list of texts, and how to store the rest.
pub struct Plan {
    cache: Arc<Cache>,
    keys: Vec<String>,
    found: Vec<Option<Vec<f32>>>,
}

impl Plan {
    /// Looks every text up. `None` when the cache is off for embeddings or the model cannot be identified: the caller
    /// then does what it always did. A request for more than `embeddings_max_lookups` texts skips the lookups.
    pub async fn lookup(hub: &Hub, model: &str, texts: &[String]) -> Option<Plan> {
        let cache = of(hub);
        if !cache.on(Feature::Embeddings) {
            return None;
        }
        let identity = identity(hub, model)?;
        let keys: Vec<String> = texts.iter().map(|t| key(&identity, t)).collect();
        let looked = texts.len() <= cache.config().embeddings_max_lookups;
        let found: Vec<Option<Vec<f32>>> = if looked {
            // (owned keys: a closure that hands out futures borrowing its argument cannot be sent to another thread)
            futures::stream::iter(keys.clone())
                .map(|k: String| {
                    let cache = cache.clone();
                    async move {
                        cache
                            .get(Feature::Embeddings, EMBED_NS, &k)
                            .await
                            .and_then(|b| decode(&b))
                    }
                })
                .buffered(PARALLEL)
                .collect()
                .await
        } else {
            vec![None; texts.len()]
        };
        if looked {
            for f in &found {
                if f.is_some() {
                    cache.note_hit(Feature::Embeddings);
                } else {
                    cache.note_miss(Feature::Embeddings);
                }
            }
        }
        Some(Plan { cache, keys, found })
    }

    /// The positions the cache had nothing for.
    pub fn missing(&self) -> Vec<usize> {
        (0..self.found.len()).filter(|&i| self.found[i].is_none()).collect()
    }

    /// The vectors, when the cache had every text (see `missing`).
    pub fn all(self) -> Vec<Vec<f32>> {
        self.found.into_iter().flatten().collect()
    }

    /// The model's vectors for the positions `idx` (in that order) are stored, and the answer is the vectors of every
    /// text in the order of the question: the cached ones and the new ones.
    pub async fn complete(self, idx: &[usize], got: Vec<Vec<f32>>) -> Vec<Vec<f32>> {
        self.store(idx, &got).await;
        let mut got = got.into_iter();
        self.found
            .into_iter()
            .map(|f| f.unwrap_or_else(|| got.next().unwrap_or_default()))
            .collect()
    }

    /// Stores the vectors the model made for the positions `idx`.
    pub async fn store(&self, idx: &[usize], vectors: &[Vec<f32>]) {
        let ttl = self.cache.config().embeddings_ttl_s;
        let items: Vec<(String, Vec<u8>)> = idx
            .iter()
            .zip(vectors)
            .map(|(&i, v)| (self.keys[i].clone(), encode(v)))
            .collect();
        futures::stream::iter(items)
            .for_each_concurrent(PARALLEL, |(k, bytes): (String, Vec<u8>)| {
                let cache = self.cache.clone();
                async move { cache.put(Feature::Embeddings, EMBED_NS, &k, bytes, ttl).await }
            })
            .await;
    }
}

// ---- the `/v1/embeddings` route -------------------------------------------------------------------------------------

/// A `/v1/embeddings` request the cache may answer, with what it found.
pub struct Route {
    plan: Plan,
    asked: String,
}

impl Route {
    /// `None` when the cache is not to be used for this request: it is off, the input is not text (token ids), the
    /// vectors are not plain floats (`encoding_format`, `dimensions`), or the model is not a local file.
    pub async fn new(hub: &Hub, body: &Value) -> Option<Route> {
        let asked = body.get("model")?.as_str()?.trim().to_string();
        if asked.is_empty() || body.get("dimensions").is_some_and(|d| !d.is_null()) {
            return None;
        }
        match body.get("encoding_format") {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s == "float" => {}
            _ => return None,
        }
        let texts: Vec<String> = match body.get("input")? {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) if !a.is_empty() => a
                .iter()
                .map(|v| v.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?,
            _ => return None,
        };
        Some(Route {
            plan: Plan::lookup(hub, &asked, &texts).await?,
            asked,
        })
    }

    /// Does the cache have every text?
    pub fn complete(&self) -> bool {
        self.plan.missing().is_empty()
    }

    /// The answer, when the cache had every text (the model was not asked, so no tokens were counted).
    pub fn answer(&self) -> Response {
        let data: Vec<Value> = self
            .plan
            .found
            .iter()
            .enumerate()
            .map(|(i, v)| json!({"object": "embedding", "index": i, "embedding": v}))
            .collect();
        reply(
            json!({"object": "list", "data": data, "model": self.asked,
                   "usage": {"prompt_tokens": 0, "total_tokens": 0}}),
            "hit".into(),
        )
    }

    /// The request for the model: the same one when the cache had nothing, else with only the texts it lacks.
    pub fn missing_body(&self, body: &Value) -> Value {
        let idx = self.plan.missing();
        if idx.len() == self.plan.found.len() {
            return body.clone();
        }
        let all: Vec<String> = match &body["input"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(a) => a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect(),
            _ => vec![],
        };
        let mut b = body.clone();
        b["input"] = json!(idx.iter().map(|&i| all[i].clone()).collect::<Vec<_>>());
        b
    }

    /// The model's answer to [`missing_body`](Self::missing_body): its vectors are stored, and the answer is the one
    /// for the whole request (the cached vectors and the new ones, in the order of the texts).
    pub async fn merge(self, upstream: Response) -> Result<Response, ApiError> {
        let (mut parts, body) = upstream.into_parts();
        let bytes = axum::body::to_bytes(body, 512 << 20)
            .await
            .map_err(|e| ApiError::from(Fail::new(502, "backend_error", e.to_string())))?;
        let missing = self.plan.missing();
        let whole = missing.len() == self.plan.found.len(); // nothing was cached: the answer stays as it is
        let parsed = if parts.status.is_success() {
            serde_json::from_slice::<Value>(&bytes).ok().and_then(|v| {
                let vecs = vectors_of(&v)?;
                (vecs.len() == missing.len()).then_some((v, vecs))
            })
        } else {
            None
        };
        let Some((mut answer, new)) = parsed else {
            if whole || !parts.status.is_success() {
                return Ok(Response::from_parts(parts, Body::from(bytes))); // the model's own answer or error
            }
            return Err(Fail::new(502, "backend_error", "the embedding answer did not match the request").into());
        };
        self.plan.store(&missing, &new).await;
        if whole {
            parts.headers.insert("x-cache", "miss".parse().unwrap());
            return Ok(Response::from_parts(parts, Body::from(bytes)));
        }
        let mut new = new.into_iter();
        let data: Vec<Value> = self
            .plan
            .found
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let v: Vec<f32> = f.clone().or_else(|| new.next()).unwrap_or_default();
                json!({"object": "embedding", "index": i, "embedding": v})
            })
            .collect();
        answer["data"] = json!(data);
        answer["object"] = json!("list");
        Ok(reply(
            answer,
            format!(
                "partial {}/{}",
                self.plan.found.len() - missing.len(),
                self.plan.found.len()
            ),
        ))
    }
}

/// The vectors of an embeddings answer, in the order of its `index` fields (or of the list when it has none).
fn vectors_of(v: &Value) -> Option<Vec<Vec<f32>>> {
    let mut items: Vec<(u64, Vec<f32>)> = vec![];
    for (pos, item) in v["data"].as_array()?.iter().enumerate() {
        let e: Vec<f32> = item["embedding"]
            .as_array()?
            .iter()
            .filter_map(|x| x.as_f64().map(|x| x as f32))
            .collect();
        if e.is_empty() || e.len() != item["embedding"].as_array()?.len() {
            return None;
        }
        items.push((item["index"].as_u64().unwrap_or(pos as u64), e));
    }
    items.sort_by_key(|(i, _)| *i);
    Some(items.into_iter().map(|(_, e)| e).collect())
}

fn reply(v: Value, x_cache: String) -> Response {
    let mut r = Response::new(Body::from(v.to_string()));
    r.headers_mut()
        .insert("content-type", "application/json".parse().unwrap());
    r.headers_mut().insert("x-cache", x_cache.parse().unwrap());
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cacheit::fake;
    use crate::testing::{self, embedding_stand_in};

    #[test]
    fn a_vector_round_trips_and_damaged_bytes_do_not_decode() {
        let v = vec![0.5f32, -1.25, 3.0e-7];
        assert_eq!(decode(&encode(&v)), Some(v.clone()));
        let b = encode(&v);
        assert_eq!(decode(&b[..b.len() - 1]), None, "a short value");
        assert_eq!(decode(&[b.as_slice(), &[0]].concat()), None, "a long value");
        assert_eq!(decode(b"MME2\x01\x00\x00\x00\x00\x00\x00\x00"), None, "another format");
        assert_eq!(decode(&encode(&[])), None, "an empty vector is never a vector");
    }

    #[test]
    fn the_answers_vectors_come_in_index_order() {
        let v = json!({"data": [{"index": 1, "embedding": [2.0]}, {"index": 0, "embedding": [1.0]}]});
        assert_eq!(vectors_of(&v), Some(vec![vec![1.0], vec![2.0]]));
        assert_eq!(vectors_of(&json!({"data": [{"embedding": []}]})), None);
        assert_eq!(vectors_of(&json!({"data": [{"embedding": [1.0, "x"]}]})), None);
    }

    /// A hub whose model `emb` is served by an embedding stand-in, and a fake CacheIt that the hub is set to use.
    async fn rig(enabled: bool) -> (testing::TestDir, Hub, testing::StandIn, fake::Fake) {
        let home = testing::temp_home();
        let h = testing::hub(&home, &["emb"]);
        let s = embedding_stand_in().await;
        h.engine.adopt_as("emb", s.port, "k", true, Some(s.on_stop()));
        let f = fake::start().await;
        f.use_in(&h, enabled);
        (home, h, s, f)
    }

    fn texts(t: &[&str]) -> Vec<String> {
        t.iter().map(|s| s.to_string()).collect()
    }

    /// What Misty's retrieval does for a batch of texts.
    async fn misty_embeds(h: &Hub, t: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        crate::misty::Misty::get(h)
            .map_err(|f| f.message)?
            .embed_batch(h, "emb", &texts(t))
            .await
    }

    #[tokio::test]
    async fn only_the_texts_the_cache_lacks_reach_the_model_and_the_next_call_needs_none() {
        let (_home, h, s, _f) = rig(true).await;
        let first = misty_embeds(&h, &["alpha", "beta"]).await.unwrap();
        assert_eq!(*s.texts.lock(), texts(&["alpha", "beta"]));
        s.texts.lock().clear();
        // one old text, one new: only the new one is asked, and the answer is in the order of the question
        let second = misty_embeds(&h, &["gamma", "alpha"]).await.unwrap();
        assert_eq!(*s.texts.lock(), texts(&["gamma"]));
        assert_eq!(second[1], first[0]);
        assert_eq!(second.len(), 2);
        assert_ne!(second[0], second[1]);
        s.texts.lock().clear();
        let third = misty_embeds(&h, &["alpha", "beta", "gamma"]).await.unwrap();
        assert!(s.texts.lock().is_empty(), "the model was not asked");
        assert_eq!(third, vec![first[0].clone(), first[1].clone(), second[0].clone()]);
        let st = of(&h).status().await;
        assert_eq!(st["features"]["embeddings"]["puts"], 3, "{st}");
        assert_eq!(st["features"]["embeddings"]["hits"], 4, "{st}");
    }

    #[tokio::test]
    async fn with_the_cache_off_the_model_gets_everything_and_nothing_is_stored() {
        let (_home, h, s, f) = rig(false).await;
        misty_embeds(&h, &["a", "b"]).await.unwrap();
        assert_eq!(*s.texts.lock(), texts(&["a", "b"]));
        assert_eq!(f.stored(), 0);
        assert_eq!(f.requests(), 0, "a cache that is off is not even asked");
    }

    #[tokio::test]
    async fn a_dead_daemon_costs_nothing_but_the_first_try() {
        let (_home, h, s, _live) = rig(true).await;
        // the control file names a daemon that is gone
        let gone = fake::dead();
        gone.use_in(&h, true);
        let v = misty_embeds(&h, &["a", "b", "c"]).await.unwrap();
        assert_eq!(v.len(), 3);
        assert_eq!(
            *s.texts.lock(),
            texts(&["a", "b", "c"]),
            "the model answered as it always did"
        );
        let st = of(&h).status().await;
        assert_eq!(st["resting"], true, "{st}");
        assert!(st["last_error"].as_str().unwrap().contains("CacheIt"), "{st}");
        assert_eq!(st["trips"], 1, "one failure, however many texts: {st}");
    }

    #[tokio::test]
    async fn a_value_that_does_not_decode_is_a_miss() {
        let (_home, h, s, f) = rig(true).await;
        let id = identity(&h, "emb").unwrap();
        f.seed(EMBED_NS, &key(&id, "a"), b"garbage".to_vec());
        misty_embeds(&h, &["a"]).await.unwrap();
        assert_eq!(*s.texts.lock(), texts(&["a"]));
    }

    #[test]
    fn a_model_that_is_not_a_local_file_has_no_identity() {
        let home = testing::temp_home();
        let h = testing::hub(&home, &["emb"]);
        assert!(identity(&h, "emb").unwrap().starts_with("emb|"));
        assert_eq!(identity(&h, "ollama/x"), None);
        assert_eq!(identity(&h, "no-such-model"), None);
    }

    async fn embed_route(h: &Hub, body: Value) -> (u16, Option<String>, Value) {
        use axum::http::Request;
        use tower::ServiceExt;
        let r = Request::builder()
            .method("POST")
            .uri("/v1/embeddings")
            .header("authorization", format!("Bearer {}", testing::TOKEN))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let resp = crate::hub::router(h.clone()).oneshot(r).await.unwrap();
        let st = resp.status().as_u16();
        let x = resp
            .headers()
            .get("x-cache")
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 22).await.unwrap();
        (st, x, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    fn rows(v: &Value) -> Vec<Vec<f64>> {
        v["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| {
                d["embedding"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|x| x.as_f64().unwrap())
                    .collect()
            })
            .collect()
    }

    #[tokio::test]
    async fn the_embeddings_route_asks_the_model_only_for_what_the_cache_lacks() {
        let (_home, h, s, f) = rig(true).await;
        let (st, x, first) = embed_route(&h, json!({"model": "emb", "input": ["alpha", "beta"]})).await;
        assert!(st == 200 && x.as_deref() == Some("miss"), "{st} {x:?} {first}");
        assert_eq!(*s.texts.lock(), texts(&["alpha", "beta"]));
        s.texts.lock().clear();
        // every text cached: the model is not asked, and the vectors are the same
        let (st, x, again) = embed_route(&h, json!({"model": "emb", "input": ["alpha", "beta"]})).await;
        assert!(st == 200 && x.as_deref() == Some("hit"), "{st} {x:?} {again}");
        assert!(s.texts.lock().is_empty());
        assert_eq!(rows(&again), rows(&first));
        assert_eq!(again["model"], "emb");
        // part cached: only the new text is asked; the answer holds both, in the order of the question
        let (st, x, mixed) = embed_route(&h, json!({"model": "emb", "input": ["gamma", "beta"]})).await;
        assert!(st == 200 && x.as_deref() == Some("partial 1/2"), "{st} {x:?} {mixed}");
        assert_eq!(*s.texts.lock(), texts(&["gamma"]));
        assert_eq!(rows(&mixed)[1], rows(&first)[1]);
        assert_ne!(rows(&mixed)[0], rows(&mixed)[1]);
        let idx: Vec<u64> = mixed["data"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d["index"].as_u64().unwrap())
            .collect();
        assert_eq!(idx, vec![0, 1]);
        assert_eq!(mixed["usage"]["prompt_tokens"], 2, "only gamma was embedded: {mixed}");
        // a plain string is one text
        let (_, x, one) = embed_route(&h, json!({"model": "emb", "input": "alpha"})).await;
        assert_eq!(x.as_deref(), Some("hit"));
        assert_eq!(rows(&one), vec![rows(&first)[0].clone()]);
        assert_eq!(f.stored(), 3);
        assert_eq!(f.ttl_of(EMBED_NS, &f.keys(EMBED_NS)[0]), Some(30 * 24 * 3600));
    }

    #[tokio::test]
    async fn requests_the_cache_cannot_hold_go_to_the_model_untouched() {
        let (_home, h, s, f) = rig(true).await;
        for body in [
            json!({"model": "emb", "input": "a", "encoding_format": "base64"}),
            json!({"model": "emb", "input": "a", "dimensions": 8}),
        ] {
            let (st, x, _) = embed_route(&h, body.clone()).await;
            assert!(st == 200 && x.is_none(), "{body}: {st} {x:?}");
        }
        assert_eq!(s.texts.lock().len(), 2);
        assert_eq!((f.requests(), f.stored()), (0, 0), "CacheIt was not even asked");
    }

    #[tokio::test]
    async fn with_the_cache_off_the_route_is_the_model_alone() {
        let (_home, h, s, f) = rig(false).await;
        let (st, x, _) = embed_route(&h, json!({"model": "emb", "input": ["a"]})).await;
        assert!(st == 200 && x.is_none());
        assert_eq!(*s.texts.lock(), texts(&["a"]));
        assert_eq!(f.requests(), 0);
    }

    #[tokio::test]
    async fn a_big_batch_skips_the_lookups_but_still_stores() {
        let (_home, h, s, f) = rig(true).await;
        let cache = of(&h);
        cache
            .set_config(crate::cacheit::Config {
                enabled: true,
                home: f.home.to_string_lossy().into_owned(),
                autostart: false,
                embeddings_max_lookups: 2,
                ..Default::default()
            })
            .unwrap();
        let (_, x, _) = embed_route(&h, json!({"model": "emb", "input": ["a", "b", "c"]})).await;
        assert_eq!(x.as_deref(), Some("miss"));
        assert_eq!(f.stored(), 3, "stored");
        // 3 puts and no gets: the lookups were skipped
        assert_eq!(f.requests(), 3);
        s.texts.lock().clear();
        let (_, x, _) = embed_route(&h, json!({"model": "emb", "input": ["a", "b"]})).await;
        assert_eq!(x.as_deref(), Some("hit"), "a small batch looks them up");
        assert!(s.texts.lock().is_empty());
    }
}
