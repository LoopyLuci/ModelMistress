use std::sync::Arc;

use futures::future::BoxFuture;
use futures::FutureExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::manifest::{self, shipping_problems};
use super::*;

const PARAKEET: &str = r#"
id = "parakeet-tdt-0.6b-v3"
aliases = ["parakeet"]
kind = "asr"
format = "onnx"
backend = "sherpa-onnx"
dir = "models/asr/parakeet"

[files]
encoder = "encoder.int8.onnx"
decoder = "decoder.int8.onnx"
joiner = "joiner.int8.onnx"
tokens = "tokens.txt"

[licence]
spdx = "CC-BY-4.0"
status = "cleared"
attribution = "Parakeet TDT 0.6B v3 by NVIDIA"

[options]
num_threads = 4
"#;

/// A backend that serves whatever it is told to, for routing tests.
struct Fake {
    id: &'static str,
    kinds: &'static [ModelKind],
    formats: &'static [Format],
    available: bool,
}

impl Backend for Fake {
    fn info(&self) -> BackendInfo {
        BackendInfo {
            id: self.id,
            kinds: self.kinds,
            formats: self.formats,
            hardware: &[Hardware::Cpu],
            available: self.available,
            note: "fake".into(),
        }
    }
    fn start<'a>(&'a self, _m: &'a Manifest) -> BoxFuture<'a, crate::engine::Result<()>> {
        async { Ok(()) }.boxed()
    }
    fn health<'a>(&'a self, _m: &'a Manifest) -> BoxFuture<'a, Health> {
        async { Health::Ready }.boxed()
    }
    fn stop(&self, _m: &Manifest) -> bool {
        false
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn fake(id: &'static str, kinds: &'static [ModelKind], formats: &'static [Format]) -> Arc<dyn Backend> {
    Arc::new(Fake {
        id,
        kinds,
        formats,
        available: true,
    })
}

fn registry() -> Registry {
    let mut r = Registry::default();
    r.register(fake(
        "llama-server",
        &[ModelKind::Llm, ModelKind::Embedding],
        &[Format::Gguf],
    ));
    r.register(fake("whisper.cpp", &[ModelKind::Asr], &[Format::Ggml]));
    r.register(fake("sherpa-onnx", &[ModelKind::Asr], &[Format::Onnx]));
    r
}

fn parakeet() -> Manifest {
    Manifest::parse(PARAKEET).unwrap()
}

#[test]
fn a_manifest_parses_with_its_licence_and_files() {
    let m = parakeet();
    assert_eq!(
        (m.kind, m.format, m.backend.as_str()),
        (ModelKind::Asr, Format::Onnx, "sherpa-onnx")
    );
    assert_eq!(m.licence.spdx.as_deref(), Some("CC-BY-4.0"));
    assert_eq!(m.licence.status, LicenceStatus::Cleared);
    assert!(m.answers_to("PARAKEET") && m.answers_to("parakeet-tdt-0.6b-v3") && !m.answers_to(""));
    assert_eq!(m.option_u64("num_threads"), Some(4));
    assert!(m.file("encoder").unwrap().ends_with("encoder.int8.onnx"));
    assert!(m.file("nope").unwrap_err().contains("files.nope"));
}

#[test]
fn a_manifest_without_a_licence_or_with_a_typo_is_refused() {
    let no_licence = PARAKEET.split("[licence]").next().unwrap();
    assert!(Manifest::parse(no_licence).unwrap_err().contains("licence"));
    let typo = PARAKEET.replace("backend =", "backnd =");
    assert!(Manifest::parse(&typo).is_err());
    let bad_kind = PARAKEET.replace("kind = \"asr\"", "kind = \"telepathy\"");
    assert!(Manifest::parse(&bad_kind).is_err());
}

#[test]
fn kinds_formats_and_hardware_have_stable_names() {
    for k in ModelKind::ALL {
        assert_eq!(serde_json::to_value(k).unwrap(), k.name());
    }
    assert_eq!(serde_json::to_value(Format::Safetensors).unwrap(), "safetensors");
    assert_eq!(serde_json::to_value(Hardware::DirectMl).unwrap(), "directml");
    assert_eq!(
        serde_json::to_value(ModelKind::StemSeparation).unwrap(),
        "stem-separation"
    );
}

#[test]
fn routing_by_kind_picks_the_default_backend_without_a_manifest() {
    let r = registry();
    let llm = route(&r, &[], ModelKind::Llm, "qwen3-8b").unwrap();
    assert_eq!((llm.backend.info().id, llm.manifest.is_none()), ("llama-server", true));
    // speech without a manifest goes to whisper.cpp, as every request did before the registry
    for name in ["", "whisper-1", "base.en"] {
        assert_eq!(
            route(&r, &[], ModelKind::Asr, name).unwrap().backend.info().id,
            "whisper.cpp"
        );
    }
    let none = route(&r, &[], ModelKind::Tts, "kokoro").unwrap_err();
    assert_eq!(none.status, 501);
}

#[test]
fn routing_follows_the_manifest() {
    let r = registry();
    let ms = [parakeet()];
    for name in ["parakeet", "Parakeet-TDT-0.6B-v3"] {
        let got = route(&r, &ms, ModelKind::Asr, name).unwrap();
        assert_eq!(got.backend.info().id, "sherpa-onnx");
        assert_eq!(got.manifest.unwrap().id, "parakeet-tdt-0.6b-v3");
    }
    // other names still go to the default
    assert_eq!(
        route(&r, &ms, ModelKind::Asr, "base.en").unwrap().backend.info().id,
        "whisper.cpp"
    );
    // the wrong kind is the caller's mistake
    let e = route(&r, &ms, ModelKind::Llm, "parakeet").unwrap_err();
    assert_eq!((e.status, e.message.contains("asr")), (400, true), "{}", e.message);
}

#[test]
fn a_manifest_alias_can_take_over_an_openai_name() {
    let r = registry();
    let m = Manifest::parse(&PARAKEET.replace("[\"parakeet\"]", "[\"parakeet\", \"whisper-1\"]")).unwrap();
    assert_eq!(
        route(&r, &[m], ModelKind::Asr, "whisper-1").unwrap().backend.info().id,
        "sherpa-onnx"
    );
}

#[test]
fn routing_refuses_blocked_unknown_mismatched_and_unavailable_backends() {
    let mut r = registry();
    let blocked = Manifest::parse(&PARAKEET.replace("status = \"cleared\"", "status = \"blocked\"")).unwrap();
    let e = route(&r, &[blocked], ModelKind::Asr, "parakeet").unwrap_err();
    assert_eq!((e.status, e.code), (403, "licence_blocked"));

    let unknown = Manifest::parse(&PARAKEET.replace("\"sherpa-onnx\"", "\"nemo\"")).unwrap();
    assert_eq!(
        route(&r, &[unknown], ModelKind::Asr, "parakeet").unwrap_err().code,
        "unknown_backend"
    );

    let wrong_format = Manifest::parse(&PARAKEET.replace("\"onnx\"", "\"safetensors\"")).unwrap();
    let e = route(&r, &[wrong_format], ModelKind::Asr, "parakeet").unwrap_err();
    assert!(e.message.contains("Safetensors"), "{}", e.message);

    r.register(Arc::new(Fake {
        id: "sherpa-onnx",
        kinds: &[ModelKind::Asr],
        formats: &[Format::Onnx],
        available: false,
    }));
    assert_eq!(
        route(&r, &[parakeet()], ModelKind::Asr, "parakeet").unwrap_err().status,
        501
    );
}

#[test]
fn registering_an_id_again_replaces_the_backend() {
    let mut r = registry();
    assert_eq!(r.list().len(), 3);
    r.register(fake("whisper.cpp", &[ModelKind::Asr, ModelKind::Tts], &[Format::Ggml]));
    assert_eq!(r.list().len(), 3);
    assert_eq!(r.for_kind(ModelKind::Tts).len(), 1);
}

#[test]
fn the_built_in_registry_wraps_llama_server_for_the_language_models() {
    let home = crate::testing::TestDir::new("mm-runtimes-builtin");
    let rt = Runtimes::new(&home);
    let ids: Vec<_> = rt.registry.list().iter().map(|b| b.id).collect();
    assert_eq!(ids, ["llama-server", "whisper.cpp", "sherpa-onnx"]);
    let llm = rt.route(ModelKind::Llm, "anything").unwrap();
    assert_eq!(llm.backend.info().id, "llama-server");
    assert!(llm.backend.info().serves(ModelKind::Llm, Format::Gguf));
    for k in [ModelKind::Embedding, ModelKind::Rerank] {
        assert_eq!(rt.route(k, "x").unwrap().backend.info().id, "llama-server");
    }
    assert_eq!(rt.route(ModelKind::Asr, "").unwrap().backend.info().id, "whisper.cpp");
}

#[test]
fn manifests_load_from_the_home_with_errors_reported() {
    let home = crate::testing::TestDir::new("mm-runtimes-manifests");
    let dir = home.join("manifests");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a-parakeet.toml"), PARAKEET).unwrap();
    std::fs::write(dir.join("b-same-id.toml"), PARAKEET).unwrap();
    std::fs::write(dir.join("c-broken.toml"), "id = ").unwrap();
    std::fs::write(dir.join("notes.txt"), "ignored").unwrap();
    let (ms, errors) = manifest::load_dir(&dir, &home);
    assert_eq!(ms.len(), 1);
    assert_eq!(ms[0].dir.as_deref(), Some(home.join("models/asr/parakeet").as_path()));
    assert_eq!(errors.len(), 2, "{errors:?}");
    assert!(errors[0].starts_with("b-same-id.toml") && errors[1].starts_with("c-broken.toml"));
    let rt = Runtimes::new(&home);
    assert!(rt.has_kind(ModelKind::Asr) && !rt.has_kind(ModelKind::Tts));
    assert_eq!(manifest::load_dir(&home.join("none"), &home), (vec![], vec![]));
}

#[test]
fn shipping_needs_a_cleared_licence_with_an_spdx_id() {
    let ok = parakeet();
    let unclear = Manifest::parse(
        &PARAKEET
            .replace(
                "status = \"cleared\"",
                "status = \"unclear\"\nnote = \"no licence in the card\"",
            )
            .replace("parakeet-tdt-0.6b-v3", "htdemucs"),
    )
    .unwrap();
    let no_spdx = Manifest::parse(
        &PARAKEET
            .replace("spdx = \"CC-BY-4.0\"\n", "")
            .replace("parakeet-tdt", "x"),
    )
    .unwrap();
    assert!(shipping_problems(std::slice::from_ref(&ok)).is_empty());
    let p = shipping_problems(&[ok, unclear, no_spdx]);
    assert_eq!(p.len(), 2, "{p:?}");
    assert!(p[0].starts_with("htdemucs") && p[0].contains("no licence in the card"));
    assert!(p[1].contains("no SPDX id"));
}

/// The manifests shipped as examples in docs/manifests must parse and be shippable.
#[test]
fn the_example_manifests_parse() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/manifests");
    let (ms, errors) = manifest::load_dir(&dir, std::path::Path::new("."));
    assert!(errors.is_empty(), "{errors:?}");
    assert!(ms.iter().any(|m| m.id == "parakeet-tdt-0.6b-v3"));
    assert!(shipping_problems(&ms).is_empty(), "{:?}", shipping_problems(&ms));
    let r = Runtimes::new(std::path::Path::new("."));
    for m in &ms {
        let b = r
            .registry
            .get(&m.backend)
            .unwrap_or_else(|| panic!("{}: no backend {}", m.id, m.backend));
        assert!(b.info().serves(m.kind, m.format), "{}", m.id);
    }
}

#[test]
fn sherpa_flags_come_from_the_manifest() {
    let home = crate::testing::TestDir::new("mm-runtimes-flags");
    let mut m = parakeet();
    let dir = home.join("model");
    std::fs::create_dir_all(&dir).unwrap();
    m.dir = Some(dir.clone());
    let missing = sherpa::SherpaOnnx::args(&m, 1234, &home.join("log.txt")).unwrap_err();
    assert!(missing.contains("files.decoder"), "{missing}"); // sorted keys: decoder is checked first
    for f in m.files.values() {
        std::fs::write(dir.join(f), b"x").unwrap();
    }
    let a = sherpa::SherpaOnnx::args(&m, 1234, &home.join("log.txt")).unwrap();
    assert_eq!(a[0], "--port=1234");
    let has = |p: &str| a.iter().any(|x| x.starts_with(p));
    assert!(has("--encoder=") && has("--decoder=") && has("--joiner=") && has("--tokens="));
    assert!(
        a.contains(&"--num-threads=4".to_string()),
        "the manifest's option wins: {a:?}"
    );
    assert_eq!(a.iter().filter(|x| x.starts_with("--num-threads=")).count(), 1);
    assert!(has("--provider=cpu") && has("--decoding-method=greedy_search") && has("--log-file="));
}

#[test]
fn sherpa_results_become_sentences_with_times() {
    let answer = r#"{"text": "Hi there. How are you?", "tokens": [" Hi", " there", ".", " How", " are", " you", "?"],
        "timestamps": [0.0, 0.25, 0.5, 1.0, 1.25, 1.5, 1.5], "durations": [0.25, 0.25, 0.125, 0.25, 0.25, 0.25, 0.25]}"#;
    let t = sherpa::transcript(answer, 2.0, Some("en"));
    assert_eq!(t.segments.len(), 2);
    assert_eq!(t.segments[0].text, "Hi there.");
    assert_eq!((t.segments[1].start, t.segments[1].end), (1.0, 1.75));
    assert_eq!(t.text(), "Hi there. How are you?");
    assert_eq!(t.language, "en");
    // no token times: one segment over the whole clip; plain text is accepted too
    let plain = sherpa::transcript(r#"{"text": " one two "}"#, 3.0, None);
    assert_eq!(
        (plain.segments.len(), plain.segments[0].end, plain.language.as_str()),
        (1, 3.0, "auto")
    );
    assert_eq!(sherpa::transcript("bare words", 1.0, None).text(), "bare words");
    assert!(sherpa::transcript(r#"{"text": ""}"#, 1.0, None).segments.is_empty());
}

#[test]
fn base64_matches_the_rfc_examples() {
    let cases = [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foobar", "Zm9vYmFy"),
    ];
    for (i, o) in cases {
        assert_eq!(ws::base64(i.as_bytes()), o);
    }
}

/// Read one client frame (masked) from a raw socket: (opcode, payload).
async fn server_frame(s: &mut tokio::net::TcpStream) -> (u8, Vec<u8>) {
    let mut h = [0u8; 2];
    s.read_exact(&mut h).await.unwrap();
    assert!(h[1] & 0x80 != 0, "a client frame must be masked");
    let mut len = (h[1] & 0x7F) as usize;
    if len == 126 {
        let mut l = [0u8; 2];
        s.read_exact(&mut l).await.unwrap();
        len = u16::from_be_bytes(l) as usize;
    } else if len == 127 {
        let mut l = [0u8; 8];
        s.read_exact(&mut l).await.unwrap();
        len = u64::from_be_bytes(l) as usize;
    }
    let mut mask = [0u8; 4];
    s.read_exact(&mut mask).await.unwrap();
    let mut p = vec![0u8; len];
    s.read_exact(&mut p).await.unwrap();
    p.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
    (h[0] & 0x0F, p)
}

/// A stand-in for sherpa-onnx's offline server: checks the request's layout, answers with a fixed result.
async fn fake_sherpa_server() -> (u16, tokio::task::JoinHandle<Vec<f32>>) {
    let l = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let port = l.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (mut s, _) = l.accept().await.unwrap();
        let mut head = Vec::new();
        let mut b = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            s.read_exact(&mut b).await.unwrap();
            head.push(b[0]);
        }
        let head = String::from_utf8(head).unwrap();
        assert!(head.contains("Upgrade: websocket") && head.contains("Sec-WebSocket-Key: "));
        s.write_all(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\r\n")
            .await
            .unwrap();
        let mut data = Vec::new();
        let mut messages = 0;
        loop {
            let (op, p) = server_frame(&mut s).await;
            assert_eq!(op, 2, "binary messages");
            messages += 1;
            data.extend(p);
            if data.len() >= 8 {
                let want = i32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
                if data.len() >= 8 + want {
                    break;
                }
            }
        }
        assert_eq!(i32::from_le_bytes(data[..4].try_into().unwrap()), 16_000);
        assert!(messages >= 2, "a long clip goes in several messages");
        // a ping first: the client must answer it and keep waiting for the result
        s.write_all(&[0x89, 0]).await.unwrap();
        let answer = br#"{"text": "ok", "tokens": [" ok"], "timestamps": [0.0], "durations": [0.5]}"#;
        let mut f = vec![0x81, 126];
        f.extend_from_slice(&(answer.len() as u16).to_be_bytes());
        f.extend_from_slice(answer);
        s.write_all(&f).await.unwrap();
        assert_eq!(server_frame(&mut s).await.0, 10, "pong");
        assert_eq!(server_frame(&mut s).await, (1, b"Done".to_vec()));
        data[8..]
            .chunks(4)
            .map(|c| f32::from_le_bytes(c.try_into().unwrap()))
            .collect()
    });
    (port, task)
}

#[tokio::test]
async fn the_sherpa_protocol_round_trips_through_the_websocket_client() {
    let (port, server) = fake_sherpa_server().await;
    let samples: Vec<f32> = (0..400_000).map(|i| (i as f32 * 0.001).sin()).collect(); // 25 s, 1.6 MB
    let answer = sherpa::request(port, &samples).await.unwrap();
    assert!(answer.contains("\"ok\""), "{answer}");
    assert_eq!(server.await.unwrap(), samples);
}

#[tokio::test]
async fn the_sherpa_backend_says_how_to_install_it() {
    let home = crate::testing::TestDir::new("mm-runtimes-no-sherpa");
    let s = sherpa::SherpaOnnx::new(&home);
    if std::env::var_os("MM_SHERPA_ONNX_DIR").is_none() {
        assert!(!s.info().available);
        assert!(s.info().note.contains("runtimes"));
        let e = s.start(&parakeet()).await.unwrap_err();
        assert_eq!(e.status, 501);
    }
    assert_eq!(s.health(&parakeet()).await, Health::Stopped);
    assert!(!s.stop(&parakeet()));
}
