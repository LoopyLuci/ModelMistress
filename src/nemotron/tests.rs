use super::*;

fn entry(file: &str, arch: &str) -> ModelEntry {
    let mut meta = serde_json::Map::new();
    meta.insert("general.architecture".into(), json!(arch));
    ModelEntry {
        id: file.trim_end_matches(".gguf").into(),
        source: "folder",
        path: PathBuf::from("/m").join(file),
        size_bytes: 1,
        mmproj: None,
        meta,
        native: None,
    }
}

const R: Ranges = Ranges::PINNED;

/// A 32 x 32 grid for the sequence tests (not a size a request may ask for: the checks do not depend on it).
fn small_grid() -> Geometry {
    Geometry {
        width: 512,
        height: 512,
        rows: 32,
        cols: 32,
    }
}

/// A sequence for a `rows` x `cols` grid: a newline, the start marker, a header, rows of codes, the end marker.
fn sequence(rows: u32, cols: u32, header: &[u32]) -> Vec<u32> {
    let mut ids = vec![1010, R.img_start];
    ids.extend_from_slice(header);
    for r in 0..rows {
        ids.push(R.row);
        for c in 0..cols {
            ids.push(R.vis_start + (r * cols + c) % 1000);
        }
    }
    ids.push(R.img_end);
    ids
}

#[test]
fn the_model_is_found_by_architecture_and_name() {
    assert!(is_image_model(&entry(
        "Nemotron-Labs-Image-30B-A3B-Q4_0.gguf",
        "nemotron_h_moe"
    )));
    assert!(is_image_model(&entry("nemotron-image-q8.gguf", "nemotron_h")));
    // a Nemotron chat model, and an image model of another family, are not it
    assert!(!is_image_model(&entry(
        "NVIDIA-Nemotron-3-Nano-30B-A3B-Q4_0.gguf",
        "nemotron_h_moe"
    )));
    assert!(!is_image_model(&entry("flux-image-Q4.gguf", "flux")));
    assert!(!is_image_model(&entry("nemotron-image.gguf", "llama")));
}

#[test]
fn sizes_are_multiples_of_16_in_range_and_set_the_grid() {
    let g = geometry(1024, 1024).unwrap();
    assert_eq!((g.rows, g.cols), (64, 64));
    // the 1024 x 1024 run wrote 4176 tokens (header, rows, markers) and fits in the limit
    assert!(g.max_tokens() >= 4176, "{}", g.max_tokens());
    assert!(g.ctx(77) >= g.max_tokens() + 77);
    assert_eq!(g.ctx(77) % 256, 0);
    let wide = geometry(1248, 832).unwrap();
    assert_eq!((wide.rows, wide.cols), (52, 78));
    for (w, h) in [(1000, 1024), (256, 1024), (1024, 2048), (0, 0), (1032, 1024)] {
        assert!(geometry(w, h).is_err(), "{w}x{h}");
    }
    // measured: these came out unfinished, so they are refused before the model is loaded
    for (w, h) in [(512, 512), (768, 768)] {
        let why = geometry(w, h).unwrap_err();
        assert!(why.contains("one megapixel"), "{why}");
    }
    // and these were written
    for (w, h) in [(880, 1184), (1184, 880), (1248, 832), (1024, 1024)] {
        assert!(geometry(w, h).is_ok(), "{w}x{h}");
    }
}

#[test]
fn a_whole_image_is_split_into_header_and_codes() {
    let g = small_grid();
    let header = [7911, 1061, 1053, 1049, 1050];
    let p = parse_sequence(&sequence(32, 32, &header), &R, &g).unwrap();
    assert_eq!(p.header, header);
    assert_eq!(p.codes.len(), 32 * 32);
    // the vocabulary offset is taken off
    assert_eq!(p.codes[0], 0);
    assert_eq!(p.codes[1], 1);
}

#[test]
fn a_sequence_that_is_not_the_asked_size_is_refused() {
    let g = small_grid();
    let h = [7911];
    // the wrong grid: the model wrote a wider image (rows of 75, the failure that was seen)
    let wrong = parse_sequence(&sequence(32, 75, &h), &R, &g).unwrap_err();
    assert!(wrong.0.contains("row 0 has 75 codes"), "{wrong}");
    let short = parse_sequence(&sequence(31, 32, &h), &R, &g).unwrap_err();
    assert!(short.0.contains("31 rows"), "{short}");
    // cut off by the length limit: no end marker
    let mut cut = sequence(32, 32, &h);
    cut.truncate(500);
    assert!(parse_sequence(&cut, &R, &g).unwrap_err().0.contains("not finished"));
    // no start marker at all
    assert!(parse_sequence(&[1, 2, 3], &R, &g)
        .unwrap_err()
        .0
        .contains("start marker"));
}

#[test]
fn a_token_outside_the_image_vocabulary_is_refused() {
    let g = small_grid();
    let mut ids = sequence(32, 32, &[7911]);
    let i = ids.len() - 5;
    ids[i] = 5; // text inside the grid
    assert!(parse_sequence(&ids, &R, &g)
        .unwrap_err()
        .0
        .contains("not a visual code"));
    let mut ids = sequence(32, 32, &[7911]);
    ids.insert(2, R.vis_start + 1); // a code before the first row marker
    assert!(parse_sequence(&ids, &R, &g)
        .unwrap_err()
        .0
        .contains("before the first row"));
}

#[test]
fn the_token_ranges_come_from_the_tokenizer_answer() {
    let v = json!({"framing": {"<|img_start|>": 131072, "<|img_end|>": 131073, "<|vis_row|>": 131074},
                   "vision": {"token_format": "<|vis_{i}|>", "start_id": 131075, "end_id": 327635, "count": 196560}});
    assert_eq!(Ranges::from_json(&v), Some(Ranges::PINNED));
    assert_eq!(Ranges::from_json(&json!({"framing": {}})), None);
}

#[test]
fn the_server_gets_the_whole_model_and_small_batches() {
    let a = server_args(Path::new("/m/x.gguf"), 4608, 9000, 99);
    let at = |flag: &str| a.iter().position(|x| x == flag).map(|i| a[i + 1].clone());
    assert_eq!(at("-ngl").as_deref(), Some("99"));
    assert_eq!(at("-ub").as_deref(), Some("128"));
    assert_eq!(at("-b").as_deref(), Some("256"));
    assert_eq!(at("-c").as_deref(), Some("4608"));
    assert_eq!(at("--host").as_deref(), Some("127.0.0.1"));
    // a hub set to the CPU keeps the model off the card
    assert_eq!(server_args(Path::new("/m/x.gguf"), 4608, 9000, 0)[3], "0");
}

#[test]
fn the_completion_asks_for_token_ids_with_the_cards_sampling() {
    let b = completion_body(&[1, 2, 3], 4352, 7);
    assert_eq!(b["prompt"], json!([1, 2, 3]));
    assert_eq!(b["return_tokens"], true);
    assert_eq!(b["cache_prompt"], false);
    assert_eq!(b["temperature"], 0.9);
    assert_eq!(b["top_k"], 0);
    assert_eq!(b["seed"], 7);
}

#[test]
fn nvidias_folder_must_be_the_reviewed_one() {
    let d = std::env::temp_dir().join(format!("mm-nemo-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(d.join("Nemotron-Labs-Image-Tokenizer")).unwrap();
    // an empty folder: the first reviewed file is missing
    assert!(verify_folder(&d)
        .unwrap_err()
        .contains("tokenization_unitron_lazy_vision.py"));
    // a file with other content than the reviewed one
    std::fs::write(
        d.join("tokenization_unitron_lazy_vision.py"),
        "import os; os.system('x')",
    )
    .unwrap();
    let why = verify_folder(&d).unwrap_err();
    assert!(why.contains("not the file that was reviewed"), "{why}");
    assert!(why.contains(REVISION), "{why}");
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn the_reviewed_list_covers_every_file_that_runs_as_code() {
    let names: Vec<&str> = REVIEWED.iter().map(|(n, _)| *n).collect();
    for py in [
        "tokenization_unitron_lazy_vision.py",
        "modeling_nemotron_h.py",
        "Nemotron-Labs-Image-Tokenizer/modeling_l24sq_vit.py",
        "Nemotron-Labs-Image-Tokenizer/configuration_l24sq_vit.py",
    ] {
        assert!(names.contains(&py), "{py}");
    }
    assert!(REVIEWED
        .iter()
        .all(|(_, h)| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())));
}

#[test]
fn the_sidecar_opens_no_network_connection_and_runs_no_shell() {
    for bad in [
        "import socket",
        "urllib",
        "requests",
        "subprocess",
        "os.system",
        "os.popen",
        "__import__",
    ] {
        assert!(!SIDECAR.contains(bad), "{bad}");
    }
    // eval( and exec( as calls (a model's `.eval()` is torch's inference mode)
    for call in ["eval(", "exec("] {
        for (i, _) in SIDECAR.match_indices(call) {
            assert!(SIDECAR[..i].ends_with('.'), "{call} at {i}");
        }
    }
    assert!(SIDECAR.contains("local_files_only=True"));
}

#[test]
fn the_sidecar_is_written_once_and_only_when_it_differs() {
    let home = std::env::temp_dir().join(format!("mm-nemo-home-{}", uuid::Uuid::new_v4().simple()));
    let p = write_sidecar(&home).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), SIDECAR);
    std::fs::write(&p, "changed").unwrap();
    write_sidecar(&home).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), SIDECAR);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn nvidias_folder_is_looked_for_beside_the_gguf_and_in_the_home() {
    let c = hf_dir_candidates(Path::new("/home/mm"), Path::new("/models/x.gguf"));
    assert!(c.contains(&PathBuf::from("/home/mm").join("nemotron").join("source")));
    assert!(c.contains(&PathBuf::from("/models").join("Nemotron-Labs-Image-30B-A3B-source")));
}

/// The real model, end to end: `MM_TEST_NEMOTRON_GGUF` (the GGUF), `MM_TEST_NEMOTRON_DIR` (NVIDIA's folder) and
/// `MM_TEST_NEMOTRON_HOME` (a home whose `nemotron/venv` was made by `nemotron.install`) must be set. It needs a GPU with
/// 20 GB free and takes about two minutes.
#[tokio::test]
#[ignore = "needs the real model, NVIDIA's folder and the decoder environment"]
async fn the_real_model_draws_a_picture() {
    let (Ok(gguf), Ok(dir), Ok(home)) = (
        std::env::var("MM_TEST_NEMOTRON_GGUF"),
        std::env::var("MM_TEST_NEMOTRON_DIR"),
        std::env::var("MM_TEST_NEMOTRON_HOME"),
    ) else {
        panic!("set MM_TEST_NEMOTRON_GGUF, MM_TEST_NEMOTRON_DIR and MM_TEST_NEMOTRON_HOME");
    };
    let h = crate::testing::hub(Path::new(&home), &[]);
    let e = &h.engine;
    let model = Model {
        id: "nemotron".into(),
        gguf: gguf.into(),
        hf_dir: Some(dir.into()),
    };
    let req = crate::image::ImageRequest::from_json(&json!({"prompt": "a red fox in the snow", "size": "1024x1024"}))
        .unwrap();
    let out = std::env::temp_dir().join("mm-nemotron-real");
    let made = generate(e, &model, &req, 42, &out, "fox", None).await.unwrap();
    let png = std::fs::read(&made.files[0]).unwrap();
    assert!(png.starts_with(b"\x89PNG"), "not a PNG");
    assert!(png.len() > 100_000, "{} bytes", png.len());
}

#[test]
fn the_sidecar_is_valid_python() {
    // skipped when no Python is on the PATH (the check is a syntax check with the interpreter's own compiler)
    let py = if cfg!(windows) { "python" } else { "python3" };
    let dir = std::env::temp_dir().join(format!("mm-nemo-syntax-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("sidecar.py");
    std::fs::write(&file, SIDECAR).unwrap();
    let out = std::process::Command::new(py)
        .args([
            "-I",
            "-c",
            "import sys; compile(open(sys.argv[1], encoding='utf-8').read(), 'sidecar.py', 'exec')",
        ])
        .arg(&file)
        .output();
    let _ = std::fs::remove_dir_all(&dir);
    if let Ok(o) = out {
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    }
}
