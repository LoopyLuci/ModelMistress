//! The `cacheit.*` operations (so also MCP tools) and `/v1/cacheit/...` routes. Owner only: none of it is in the peer
//! allowlist. `cacheit.a.b` is `/v1/cacheit/a/b`: GET (arguments in the query string) for a read-only operation,
//! POST with a JSON body for any.

use axum::Router;
use serde_json::{json, Value};

use super::{of, Config, EMBED_NS, WEB_NS};
use crate::engine::Fail;
use crate::hub::Hub;

fn op(id: &str, summary: &str, mutating: bool, destructive: bool, props: Value) -> Value {
    json!({"id": id, "group": "cacheit", "summary": summary, "mutating": mutating, "destructive": destructive,
           "input_schema": {"type": "object", "properties": props, "required": [], "additionalProperties": false}})
}

pub fn operations() -> Vec<Value> {
    let b = |d: &str| json!({"type": "boolean", "description": d});
    let n = |d: &str| json!({"type": "integer", "minimum": 1, "description": d});
    let t = |d: &str| json!({"type": "string", "description": d});
    vec![
        op(
            "cacheit.status",
            "CacheIt as this hub sees it: on or off, whether its daemon answers (and its address, pid, version), what each feature has done (hits, misses, stores, errors), CacheIt's own store figures, and whether cacheitd can be found",
            false,
            false,
            json!({}),
        ),
        op("cacheit.config.get", "The CacheIt settings", false, false, json!({})),
        op(
            "cacheit.config.set",
            "Change CacheIt settings (only the ones given). `enabled` is the master switch: off by default, and with it off nothing here touches CacheIt",
            true,
            false,
            json!({
                "enabled": b("use CacheIt"),
                "home": t("CacheIt's home folder (where control.json is); empty: CACHEIT_HOME, else CacheIt's default"),
                "bin": t("the cacheitd program; empty: next to this program, then the PATH"),
                "autostart": b("start cacheitd when nothing answers (at most once a minute)"),
                "timeout_ms": n("how long one request to CacheIt may take (100 to 60000)"),
                "embeddings": b("cache embedding vectors (/v1/embeddings and Misty's retrieval)"),
                "embeddings_ttl_s": n("how long a vector is kept"),
                "embeddings_max_lookups": n("a request with more texts than this skips the lookups (it still stores)"),
                "web_fetch": b("cache Misty's web_fetch pages"),
                "web_fetch_ttl_s": n("how long a page is kept"),
            }),
        ),
        op(
            "cacheit.start",
            "Start the CacheIt daemon (cacheitd) now if none answers, and wait for it. One daemon per home: if one runs, that one is used",
            true,
            false,
            json!({}),
        ),
        op(
            "cacheit.clear",
            "Remove what this hub cached in CacheIt: embedding vectors (do this after changing how a model embeds) and fetched pages. Other programs' values are not touched",
            true,
            true,
            json!({"namespace": {"type": "string", "enum": [EMBED_NS, WEB_NS], "description": "only this one (default: both)"}}),
        ),
    ]
}

fn bad(msg: String) -> Fail {
    Fail::invalid(msg)
}

/// `a` applied to `c`: only the settings it names change, and a name that is not a setting is an error (a typo would
/// otherwise do nothing, quietly).
fn apply(mut c: Config, a: &Value) -> Result<Config, Fail> {
    let Some(obj) = a.as_object() else {
        return Err(bad("the arguments must be an object".into()));
    };
    let flag = |k: &str, v: &Value| v.as_bool().ok_or_else(|| bad(format!("{k} is true or false")));
    let num = |k: &str, v: &Value, min: u64, max: u64| {
        v.as_u64()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| bad(format!("{k} is a whole number from {min} to {max}")))
    };
    let text = |k: &str, v: &Value| {
        v.as_str()
            .map(|s| s.trim().to_string())
            .ok_or_else(|| bad(format!("{k} is text")))
    };
    for (k, v) in obj {
        match k.as_str() {
            "enabled" => c.enabled = flag(k, v)?,
            "autostart" => c.autostart = flag(k, v)?,
            "embeddings" => c.embeddings = flag(k, v)?,
            "web_fetch" => c.web_fetch = flag(k, v)?,
            "home" => c.home = text(k, v)?,
            "bin" => c.bin = text(k, v)?,
            "timeout_ms" => c.timeout_ms = num(k, v, 100, 60_000)?,
            "embeddings_ttl_s" => c.embeddings_ttl_s = num(k, v, 1, u64::MAX / 2)?,
            "web_fetch_ttl_s" => c.web_fetch_ttl_s = num(k, v, 1, u64::MAX / 2)?,
            "embeddings_max_lookups" => c.embeddings_max_lookups = num(k, v, 1, 1_000_000)? as usize,
            other => return Err(bad(format!("{other} is not a CacheIt setting"))),
        }
    }
    Ok(c)
}

pub async fn call(hub: &Hub, id: &str, a: &Value) -> Result<Value, Fail> {
    let cache = of(hub);
    Ok(match id {
        "cacheit.status" => cache.status().await,
        "cacheit.config.get" => json!(cache.config()),
        "cacheit.config.set" => {
            let new = apply(cache.config(), a)?;
            cache.set_config(new).map_err(|e| Fail::new(500, "io", e))?;
            json!(cache.config())
        }
        "cacheit.start" => cache.start().await.map_err(|e| Fail::new(502, "cacheit_start", e))?,
        "cacheit.clear" => {
            if !cache.config().enabled {
                return Err(bad("CacheIt is off (cacheit.config.set enabled: true)".into()));
            }
            let which = a["namespace"].as_str().filter(|n| !n.is_empty());
            if let Some(w) = which {
                if w != EMBED_NS && w != WEB_NS {
                    return Err(bad(format!("namespace is {EMBED_NS} or {WEB_NS}")));
                }
            }
            json!({"removed": cache.clear(which).await.map_err(|e| Fail::new(502, "cacheit_down", e))?})
        }
        _ => return Err(Fail::not_found(format!("no operation {id}"))),
    })
}

pub fn routes() -> Router<Hub> {
    crate::sentinel::ops::rest_routes(operations())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cacheit::fake;
    use crate::testing;

    #[test]
    fn the_operations_are_well_formed_and_their_routes_do_not_collide() {
        let ops = operations();
        let mut ids: Vec<&str> = ops.iter().map(|o| o["id"].as_str().unwrap()).collect();
        assert!(ids.iter().all(|i| i.starts_with("cacheit.")));
        let n = ids.len();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), n);
        let all: Vec<String> = crate::hub::operations()
            .iter()
            .map(|o| crate::sentinel::ops::route_of(o["id"].as_str().unwrap()))
            .collect();
        let mut sorted = all.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), all.len(), "two operations share a route");
    }

    #[test]
    fn a_setting_is_checked_and_a_typo_is_refused() {
        let c = Config::default();
        assert!(!c.enabled, "CacheIt is off until the owner turns it on");
        let c = apply(c, &json!({"enabled": true, "timeout_ms": 250, "home": "  D:/c  "})).unwrap();
        assert!(c.enabled && c.timeout_ms == 250 && c.home == "D:/c");
        assert!(apply(c.clone(), &json!({"enabld": true})).is_err());
        assert!(apply(c.clone(), &json!({"timeout_ms": 5})).is_err());
        assert!(apply(c.clone(), &json!({"enabled": "yes"})).is_err());
        assert!(apply(c, &json!([])).is_err());
    }

    #[tokio::test]
    async fn the_settings_are_kept_between_runs_and_start_off() {
        let home = testing::temp_home();
        let h = testing::hub(&home, &[]);
        assert_eq!(
            call(&h, "cacheit.config.get", &json!({})).await.unwrap()["enabled"],
            false
        );
        let r = call(
            &h,
            "cacheit.config.set",
            &json!({"enabled": true, "web_fetch_ttl_s": 60}),
        )
        .await
        .unwrap();
        assert!(r["enabled"] == true && r["web_fetch_ttl_s"] == 60, "{r}");
        // a new process reads the file
        assert_eq!(Config::load(&home).web_fetch_ttl_s, 60);
        assert!(Config::load(&home).enabled);
    }

    #[tokio::test]
    async fn status_says_whether_the_daemon_answers_and_what_the_features_did() {
        let home = testing::temp_home();
        let h = testing::hub(&home, &[]);
        let f = fake::start().await;
        f.use_in(&h, true);
        let st = call(&h, "cacheit.status", &json!({})).await.unwrap();
        assert_eq!(st["reachable"], true, "{st}");
        assert_eq!(st["hub"]["pid"], 4242, "{st}");
        assert_eq!(st["features"]["embeddings"]["on"], true);
        assert_eq!(st["store"]["entries"], 0, "{st}");
        let d = fake::dead();
        d.use_in(&h, true);
        let st = call(&h, "cacheit.status", &json!({})).await.unwrap();
        assert_eq!(st["reachable"], false, "{st}");
        assert!(st["hub"]["error"].as_str().unwrap().contains("does not answer"), "{st}");
    }

    #[tokio::test]
    async fn clear_removes_only_this_hubs_namespaces() {
        let home = testing::temp_home();
        let h = testing::hub(&home, &[]);
        let f = fake::start().await;
        f.use_in(&h, true);
        f.seed(EMBED_NS, "a", vec![1]);
        f.seed(WEB_NS, "b", vec![2]);
        f.seed("abp.web", "c", vec![3]);
        let r = call(&h, "cacheit.clear", &json!({"namespace": EMBED_NS}))
            .await
            .unwrap();
        assert_eq!(r["removed"][EMBED_NS], 1, "{r}");
        assert_eq!(f.stored(), 2);
        call(&h, "cacheit.clear", &json!({})).await.unwrap();
        assert_eq!(f.keys("abp.web").len(), 1, "another program's values stay");
        assert_eq!(f.stored(), 1);
        assert!(call(&h, "cacheit.clear", &json!({"namespace": "abp.web"}))
            .await
            .is_err());
        f.use_in(&h, false);
        assert!(call(&h, "cacheit.clear", &json!({})).await.is_err(), "off: refused");
    }

    /// The real CacheIt (needs a built `cacheitd`): the contract this module relies on, run against it.
    ///   CACHEIT_BIN=<path to cacheitd> cargo test -p model-mistress --lib against_a_real_cacheitd -- --ignored
    #[tokio::test]
    #[ignore = "needs a built cacheitd (CACHEIT_BIN)"]
    async fn against_a_real_cacheitd() {
        let bin = std::env::var("CACHEIT_BIN").expect("CACHEIT_BIN");
        let home = testing::temp_home();
        let cache_home = testing::TestDir::new("real-cacheit");
        let h = testing::hub(&home, &[]);
        let cache = of(&h);
        cache
            .set_config(Config {
                enabled: true,
                home: cache_home.to_string_lossy().into_owned(),
                bin,
                autostart: true,
                ..Default::default()
            })
            .unwrap();
        // nothing runs: the first use starts the daemon (and itself bypasses the cache), and then it answers
        assert!(cache.get(super::super::Feature::WebFetch, WEB_NS, "k").await.is_none());
        let started = cache.start().await.unwrap();
        assert!(started["pid"].as_u64().is_some(), "{started}");
        assert_eq!(
            cache.start().await.unwrap()["already_running"],
            true,
            "one daemon per home"
        );
        cache
            .put(super::super::Feature::WebFetch, WEB_NS, "k", b"page".to_vec(), 60)
            .await;
        assert_eq!(
            cache.get(super::super::Feature::WebFetch, WEB_NS, "k").await.as_deref(),
            Some(&b"page"[..])
        );
        assert!(cache
            .get(super::super::Feature::WebFetch, WEB_NS, "missing")
            .await
            .is_none());
        let st = cache.status().await;
        assert_eq!(st["reachable"], true, "{st}");
        assert!(st["store"]["l1"].is_object() || st["store"].is_object(), "{st}");
        assert_eq!(cache.clear(None).await.unwrap()[WEB_NS], 1);
        // stop it again, through its own hub
        let link = cache.discover().unwrap();
        let _ = reqwest::Client::new()
            .post(format!("{}/v1/service/stop", link.url))
            .bearer_auth(&link.token)
            .send()
            .await;
    }
}
