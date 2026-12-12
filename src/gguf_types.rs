//! Tensor types in a GGUF file, and what to say when a server cannot read one.
//!
//! llama.cpp and Rigel know ggml tensor types 0 to 43. Some quantizers (for example Synchopate's MaxQ, built with
//! their llama-modchip fork) add their own numbers above that. A stock server then stops while reading the file with
//! "invalid ggml type N", which says nothing about what to do. This module reads the tensor table of the file, names
//! the types it knows, and turns that log line into advice. It never blocks a load: a server the owner built for these
//! types may read the file fine, so the explanation is added only after a server has failed.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// The first type number that llama.cpp and Rigel do not know.
pub const STOCK_TYPE_COUNT: u32 = 44;

/// What the file's tensors are stored as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scan {
    pub architecture: Option<String>,
    /// Type number to the count of tensors stored that way.
    pub types: BTreeMap<u32, u32>,
}

impl Scan {
    /// The numbers a stock server cannot read.
    pub fn custom(&self) -> Vec<u32> {
        self.types.keys().copied().filter(|t| *t >= STOCK_TYPE_COUNT).collect()
    }
}

/// A name for a custom type number, where a published quantizer uses it.
pub fn custom_name(ty: u32) -> Option<&'static str> {
    match ty {
        44 => Some("Fractal-64 (3.75 bits per weight)"),
        45 => Some("LUT-VQ3-64 (3 bits per weight, a codebook format)"),
        _ => None,
    }
}

/// The type's name as a server that reads it stores it (`type_traits[...].type_name`), so a binary can be asked
/// whether it knows the type (see [`crate::rigel_arch::supports`]).
pub fn type_marker(ty: u32) -> Option<&'static str> {
    match ty {
        44 => Some("fractal_64"),
        45 => Some("vq3_64"),
        _ => None,
    }
}

const MAX_COUNT: u64 = 1 << 22;
const MAX_STRING: u64 = 1 << 26;

fn u32_of(r: &mut impl Read) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn u64_of(r: &mut impl Read) -> std::io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn bad(why: &str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, why.to_string())
}

fn string_of(r: &mut (impl Read + Seek), keep: bool) -> std::io::Result<Option<String>> {
    let n = u64_of(r)?;
    if n > MAX_STRING {
        return Err(bad("a string in the file is too long"));
    }
    if keep {
        let mut v = vec![0u8; n as usize];
        r.read_exact(&mut v)?;
        Ok(Some(String::from_utf8_lossy(&v).into_owned()))
    } else {
        r.seek(SeekFrom::Current(n as i64))?;
        Ok(None)
    }
}

/// Skip one metadata value of type `t`; return it when it is a string and `keep` is set.
fn value_of(r: &mut (impl Read + Seek), t: u32, keep: bool) -> std::io::Result<Option<String>> {
    let fixed = |t: u32| -> Option<i64> {
        match t {
            0 | 1 | 7 => Some(1),
            2 | 3 => Some(2),
            4..=6 => Some(4),
            10..=12 => Some(8),
            _ => None,
        }
    };
    if t == 8 {
        return string_of(r, keep);
    }
    if t == 9 {
        let et = u32_of(r)?;
        let n = u64_of(r)?;
        if n > (1 << 32) {
            return Err(bad("an array in the file is too long"));
        }
        if let Some(sz) = fixed(et) {
            r.seek(SeekFrom::Current(sz * n as i64))?;
        } else {
            for _ in 0..n {
                value_of(r, et, false)?;
            }
        }
        return Ok(None);
    }
    let sz = fixed(t).ok_or_else(|| bad("an unknown metadata type"))?;
    r.seek(SeekFrom::Current(sz))?;
    Ok(None)
}

/// Read the tensor table of a GGUF file (version 2 or 3). Reads the header only, never the weights.
pub fn scan(path: &Path) -> std::io::Result<Scan> {
    let mut r = BufReader::new(File::open(path)?);
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    if &magic != b"GGUF" {
        return Err(bad("not a GGUF file"));
    }
    let version = u32_of(&mut r)?;
    if !(2..=3).contains(&version) {
        return Err(bad("an unsupported GGUF version"));
    }
    let tensors = u64_of(&mut r)?;
    let kvs = u64_of(&mut r)?;
    if tensors > MAX_COUNT || kvs > MAX_COUNT {
        return Err(bad("the file claims an absurd number of entries"));
    }
    let mut architecture = None;
    for _ in 0..kvs {
        let key = string_of(&mut r, true)?.unwrap_or_default();
        let t = u32_of(&mut r)?;
        let v = value_of(&mut r, t, key == "general.architecture")?;
        if key == "general.architecture" {
            architecture = v;
        }
    }
    let mut types = BTreeMap::new();
    for _ in 0..tensors {
        string_of(&mut r, false)?;
        let dims = u32_of(&mut r)?;
        if dims > 8 {
            return Err(bad("a tensor with too many dimensions"));
        }
        r.seek(SeekFrom::Current(8 * dims as i64))?;
        let ty = u32_of(&mut r)?;
        u64_of(&mut r)?;
        *types.entry(ty).or_insert(0) += 1;
    }
    Ok(Scan { architecture, types })
}

/// The type number in a server's "invalid ggml type N" line, if its log has one.
pub fn rejected_type(log: &str) -> Option<u32> {
    let at = log.find("invalid ggml type")?;
    log[at + "invalid ggml type".len()..]
        .trim_start()
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// Advice for a load that failed on a tensor type the server does not know. `path` is read to say what else is in
/// the file; a file that cannot be read still gets the general advice.
pub fn explain(ty: u32, path: Option<&Path>) -> String {
    let what = match custom_name(ty) {
        Some(n) => format!("ggml tensor type {ty}, {n}"),
        None => format!("ggml tensor type {ty}"),
    };
    let mut s = format!(
        "This file stores some tensors as {what}. Stock llama.cpp knows types 0 to {} only. Rigel reads types 44 \
         (Fractal-64) and 45 (LUT-VQ3-64) from the build that lists them (CPU only); with such a build, Misty and the hub \
         send these models to Rigel by themselves. Otherwise: set `rigel_server` (or `llama_server`) to a build of an \
         engine that reads the type, or use a variant of the model that keeps standard types (a file whose tensors are \
         all below {STOCK_TYPE_COUNT}).",
        STOCK_TYPE_COUNT - 1
    );
    if let Some(sc) = path.and_then(|p| scan(p).ok()) {
        let custom: Vec<String> = sc
            .types
            .iter()
            .filter(|(t, _)| **t >= STOCK_TYPE_COUNT)
            .map(|(t, n)| format!("type {t}: {n} tensors"))
            .collect();
        if !custom.is_empty() {
            s.push_str(&format!(" In this file: {}.", custom.join(", ")));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(buf: &mut Vec<u8>, t: &str) {
        buf.extend((t.len() as u64).to_le_bytes());
        buf.extend(t.as_bytes());
    }

    /// A GGUF header with an architecture, one array of strings, one number, and tensors of the given types.
    fn gguf(types: &[u32]) -> Vec<u8> {
        let mut b = b"GGUF".to_vec();
        b.extend(3u32.to_le_bytes());
        b.extend((types.len() as u64).to_le_bytes());
        b.extend(3u64.to_le_bytes());
        s(&mut b, "general.architecture");
        b.extend(8u32.to_le_bytes());
        s(&mut b, "qwen4exp");
        s(&mut b, "tokenizer.ggml.tokens");
        b.extend(9u32.to_le_bytes());
        b.extend(8u32.to_le_bytes());
        b.extend(2u64.to_le_bytes());
        s(&mut b, "a");
        s(&mut b, "bb");
        s(&mut b, "x.count");
        b.extend(4u32.to_le_bytes());
        b.extend(7u32.to_le_bytes());
        for (i, t) in types.iter().enumerate() {
            s(&mut b, &format!("blk.{i}.w"));
            b.extend(2u32.to_le_bytes());
            b.extend(64u64.to_le_bytes());
            b.extend(32u64.to_le_bytes());
            b.extend(t.to_le_bytes());
            b.extend(0u64.to_le_bytes());
        }
        b
    }

    fn file(bytes: &[u8]) -> (std::path::PathBuf, crate::testing::TestDir) {
        let dir = crate::testing::temp_home();
        let p = dir.to_path_buf().join("m.gguf");
        std::fs::write(&p, bytes).unwrap();
        (p, dir)
    }

    #[test]
    fn the_tensor_table_is_read_past_arrays_and_numbers() {
        let (p, _d) = file(&gguf(&[0, 12, 12, 45]));
        let sc = scan(&p).unwrap();
        assert_eq!(sc.architecture.as_deref(), Some("qwen4exp"));
        assert_eq!(sc.types.get(&12), Some(&2));
        assert_eq!(sc.custom(), vec![45]);
    }

    #[test]
    fn a_standard_file_has_no_custom_types() {
        let (p, _d) = file(&gguf(&[0, 1, 8, 42, 43]));
        assert!(scan(&p).unwrap().custom().is_empty());
    }

    #[test]
    fn damaged_files_are_errors_not_panics() {
        let (p, _d) = file(b"not a gguf at all");
        assert!(scan(&p).is_err());
        let mut cut = gguf(&[0, 45]);
        cut.truncate(cut.len() - 20);
        let (p, _d2) = file(&cut);
        assert!(scan(&p).is_err());
        let mut huge = gguf(&[0]);
        huge[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
        let (p, _d3) = file(&huge);
        assert!(scan(&p).is_err());
    }

    #[test]
    fn the_servers_line_gives_the_type() {
        let log = "E gguf_init_from_reader: tensor 'blk.1.ffn_gate_exps.weight' has invalid ggml type 45. should be in [0, 44)";
        assert_eq!(rejected_type(log), Some(45));
        assert_eq!(rejected_type("out of memory"), None);
        assert_eq!(rejected_type("invalid ggml type x"), None);
    }

    #[test]
    fn the_advice_names_the_format_and_what_is_in_the_file() {
        let (p, _d) = file(&gguf(&[0, 45, 45]));
        let text = explain(45, Some(&p));
        assert!(
            text.contains("LUT-VQ3-64")
                && text.contains("rigel_server")
                && text.contains("send these models to Rigel")
                && text.contains("type 45: 2 tensors")
        );
        let unknown = explain(60, None);
        assert!(unknown.contains("type 60") && !unknown.contains("In this file"));
    }
}
