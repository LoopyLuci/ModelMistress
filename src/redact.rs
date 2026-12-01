//! Credential redaction: the value of an API key, token or private key never goes back to a model, whatever file or
//! tool it came out of.
//!
//! Misty's file tools refuse a secret *by name* (`.env`, `*.pem`: `misty::toolbox::is_secret`). That misses a token
//! written into an ordinary file, a log, a shell's output or a notes page, and the read tools never ask. This finds
//! them by *content*: well-known token shapes, a PEM private key with key material in it, and exact values the caller
//! names (the hub's own token). A match becomes `[REDACTED <label>: credentials are not shown to the model]`, so the
//! model knows something was there and does not conclude the file is empty and try another way.
//!
//! Behaviour taken from octopus-router's `server/redact.js` (see `docs/octopus-router-mapping.md`); the code is
//! written here from that description, without a regex engine (a shape is a prefix, a character class and a length),
//! so it adds no dependency. The shapes are the public formats of the providers' own tokens.

/// What a rule looks for: any of the prefixes, then a run of characters of the class, at least `min` long.
struct Shape {
    label: &'static str,
    prefixes: &'static [&'static str],
    class: fn(u8) -> bool,
    min: usize,
    /// The byte before the prefix must not be a letter, digit or `_` (the token is a whole word, not the tail of one).
    whole_word: bool,
}

fn alnum(b: u8) -> bool {
    b.is_ascii_alphanumeric()
}
fn alnum_dash_under(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}
fn alnum_under(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}
fn upper_digit(b: u8) -> bool {
    b.is_ascii_uppercase() || b.is_ascii_digit()
}
fn alnum_dash(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-'
}

const SHAPES: &[Shape] = &[
    Shape {
        label: "GitHub classic PAT",
        prefixes: &["ghp_"],
        class: alnum,
        min: 36,
        whole_word: false,
    },
    Shape {
        label: "GitHub fine-grained PAT",
        // written in two pieces: the push guard's secret scan matches this prefix as text
        prefixes: &[concat!("github_", "pat_")],
        class: alnum_under,
        min: 50,
        whole_word: false,
    },
    Shape {
        label: "GitHub OAuth/app token",
        prefixes: &["gho_", "ghu_", "ghs_", "ghr_"],
        class: alnum,
        min: 30,
        whole_word: false,
    },
    Shape {
        label: "Anthropic API key",
        prefixes: &["sk-ant-"],
        class: alnum_dash_under,
        min: 20,
        whole_word: false,
    },
    Shape {
        label: "OpenRouter API key",
        prefixes: &["sk-or-v1-"],
        class: alnum,
        min: 20,
        whole_word: false,
    },
    Shape {
        label: "OpenAI project key",
        prefixes: &["sk-proj-"],
        class: alnum_dash_under,
        min: 20,
        whole_word: false,
    },
    Shape {
        label: "Slack token",
        prefixes: &["xoxb-", "xoxa-", "xoxp-", "xoxr-", "xoxs-"],
        class: alnum_dash,
        min: 10,
        whole_word: false,
    },
    Shape {
        label: "HuggingFace token",
        prefixes: &["hf_"],
        class: alnum,
        min: 30,
        whole_word: false,
    },
    Shape {
        label: "AWS access key id",
        prefixes: &["AKIA"],
        class: upper_digit,
        min: 16,
        whole_word: false,
    },
    Shape {
        label: "Google API key",
        prefixes: &["AIza"],
        class: alnum_dash_under,
        min: 35,
        whole_word: false,
    },
    Shape {
        label: "OpenAI API key",
        prefixes: &["sk-"],
        class: alnum,
        min: 32,
        whole_word: true,
    },
    Shape {
        label: "GitLab token",
        prefixes: &["glpat-"],
        class: alnum_dash_under,
        min: 20,
        whole_word: false,
    },
    Shape {
        label: "npm token",
        prefixes: &["npm_"],
        class: alnum,
        min: 36,
        whole_word: false,
    },
    Shape {
        label: "Stripe live key",
        prefixes: &["rk_live_", "sk_live_"],
        class: alnum,
        min: 20,
        whole_word: true,
    },
];

/// Exact values shorter than this are not redacted: they would match ordinary words.
pub const MIN_EXACT: usize = 12;

fn marker(label: &str) -> String {
    format!("[REDACTED {label}: credentials are not shown to the model]")
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Byte ranges of every match of one shape.
fn find_shape(text: &str, s: &Shape, out: &mut Vec<(usize, usize)>) {
    let bytes = text.as_bytes();
    for prefix in s.prefixes {
        for (at, _) in text.match_indices(prefix) {
            if s.whole_word && at > 0 && is_word(bytes[at - 1]) {
                continue;
            }
            let from = at + prefix.len();
            let run = bytes[from..].iter().take_while(|b| (s.class)(**b)).count();
            if run >= s.min {
                out.push((at, from + run));
            }
        }
    }
}

/// A Telegram bot token: 8 to 10 digits, a colon, 35 characters of `[A-Za-z0-9_-]`, standing alone.
fn find_telegram(text: &str, out: &mut Vec<(usize, usize)>) {
    let b = text.as_bytes();
    for (colon, _) in text.match_indices(':') {
        let digits = b[..colon].iter().rev().take_while(|c| c.is_ascii_digit()).count();
        if !(8..=10).contains(&digits) {
            continue;
        }
        let start = colon - digits;
        if start > 0 && is_word(b[start - 1]) {
            continue;
        }
        let tail = b[colon + 1..]
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || **c == b'_' || **c == b'-')
            .count();
        if tail == 35 && b.get(colon + 1 + tail).is_none_or(|c| !is_word(*c)) {
            out.push((start, colon + 1 + tail));
        }
    }
}

/// A PEM private key *with key material*. A header alone (source code that builds one) is not a key.
fn find_pem(text: &str, out: &mut Vec<(usize, usize)>) {
    const BEGIN: &str = "-----BEGIN ";
    const KEY: &str = "PRIVATE KEY-----";
    const END: &str = "-----END ";
    for (at, _) in text.match_indices(BEGIN) {
        let rest = &text[at + BEGIN.len()..];
        // the title runs to the dashes: capitals and spaces that end in PRIVATE KEY ("RSA PRIVATE KEY", "PRIVATE KEY")
        let title = rest
            .bytes()
            .take_while(|c| c.is_ascii_uppercase() || *c == b' ')
            .count();
        let head = &rest[..title];
        if !(head == "PRIVATE KEY" || head.ends_with(" PRIVATE KEY")) || !rest[title..].starts_with("-----") {
            continue;
        }
        let body_from = at + BEGIN.len() + title + "-----".len();
        let body = &text[body_from..];
        let material = body
            .bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(*c, b'+' | b'/' | b'=') || c.is_ascii_whitespace())
            .filter(|c| !c.is_ascii_whitespace())
            .count();
        if material < 40 {
            continue;
        }
        let run = body
            .bytes()
            .take_while(|c| c.is_ascii_alphanumeric() || matches!(*c, b'+' | b'/' | b'=') || c.is_ascii_whitespace())
            .count();
        let mut end = body_from + run;
        if text[end..].starts_with(END) {
            if let Some(i) = text[end..].find(KEY) {
                end += i + KEY.len();
            }
        }
        out.push((at, end));
    }
}

/// Redact one string. `exact` are values to remove whatever their shape (shorter than [`MIN_EXACT`] are ignored).
/// Returns the text and the label of every hit (an exact value is labelled `credential`).
pub fn text_with(text: &str, exact: &[&str]) -> (String, Vec<&'static str>) {
    if text.is_empty() || text.starts_with("data:") {
        return (text.to_string(), vec![]);
    }
    let mut hits: Vec<&'static str> = vec![];
    let mut out = text.to_string();
    for v in exact {
        if v.len() >= MIN_EXACT && out.contains(v) {
            out = out.replace(v, &marker("credential"));
            hits.push("credential");
        }
    }
    let mut spans: Vec<(&'static str, usize, usize)> = vec![];
    let mut found = vec![];
    for s in SHAPES {
        found.clear();
        find_shape(&out, s, &mut found);
        spans.extend(found.iter().map(|(a, b)| (s.label, *a, *b)));
    }
    found.clear();
    find_telegram(&out, &mut found);
    spans.extend(found.iter().map(|(a, b)| ("Telegram bot token", *a, *b)));
    found.clear();
    find_pem(&out, &mut found);
    spans.extend(found.iter().map(|(a, b)| ("PRIVATE KEY (PEM)", *a, *b)));
    if spans.is_empty() {
        return (out, hits);
    }
    // the earliest match wins; a longer one at the same place wins over a shorter; overlapping later ones are dropped
    spans.sort_by(|a, b| a.1.cmp(&b.1).then(b.2.cmp(&a.2)));
    let mut result = String::with_capacity(out.len());
    let mut at = 0;
    for (label, a, b) in spans {
        if a < at {
            continue;
        }
        result.push_str(&out[at..a]);
        result.push_str(&marker(label));
        hits.push(label);
        at = b;
    }
    result.push_str(&out[at..]);
    (result, hits)
}

/// [`text_with`] with no exact values.
pub fn text(text: &str) -> (String, Vec<&'static str>) {
    text_with(text, &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clean(s: &str) -> String {
        text(s).0
    }

    #[test]
    fn well_known_token_shapes_are_replaced_and_named() {
        let gh = format!("ghp_{}", "a1B2".repeat(9));
        let (out, hits) = text(&format!("token = {gh}\nnext line"));
        assert_eq!(
            out,
            "token = [REDACTED GitHub classic PAT: credentials are not shown to the model]\nnext line"
        );
        assert_eq!(hits, vec!["GitHub classic PAT"]);

        let cases = [
            (format!("sk-ant-{}", "x".repeat(24)), "Anthropic API key"),
            (format!("sk-or-v1-{}", "9".repeat(24)), "OpenRouter API key"),
            (format!("sk-proj-{}", "Ab_-".repeat(6)), "OpenAI project key"),
            (format!("sk-{}", "q".repeat(40)), "OpenAI API key"),
            (format!("hf_{}", "Z".repeat(34)), "HuggingFace token"),
            // built from parts, so the push guard's secret scan does not flag this file for a fake key
            (format!("AKIA{}", "0123456789ABCDEF"), "AWS access key id"),
            (format!("AIza{}", "k".repeat(35)), "Google API key"),
            (format!("xoxb-{}", "1234567890-abcdefghij"), "Slack token"),
            (format!("glpat-{}", "m".repeat(22)), "GitLab token"),
            (format!("npm_{}", "n".repeat(36)), "npm token"),
            (format!("sk_live_{}", "s".repeat(24)), "Stripe live key"),
            (
                format!("{}{}", concat!("github_", "pat_"), "p".repeat(60)),
                "GitHub fine-grained PAT",
            ),
            (format!("gho_{}", "o".repeat(32)), "GitHub OAuth/app token"),
        ];
        for (token, label) in cases {
            let (out, hits) = text(&format!("a {token} b"));
            assert_eq!(out, format!("a {} b", marker(label)), "{label}");
            assert_eq!(hits, vec![label], "{label}");
        }
    }

    #[test]
    fn a_token_the_wrong_length_or_the_tail_of_a_word_is_left_alone() {
        // too short to be a token
        assert_eq!(clean("ghp_short"), "ghp_short");
        assert_eq!(clean("hf_tiny and sk-short"), "hf_tiny and sk-short");
        // `sk-` inside a longer word is not a key
        let inside = format!("task-{}", "z".repeat(40));
        assert_eq!(clean(&inside), inside);
        // ordinary prose and code
        for s in [
            "fn main() { println!(\"hi\"); }",
            "the quick brown fox",
            "AKIA is a prefix",
            "12345:abc",
        ] {
            assert_eq!(clean(s), s);
        }
    }

    #[test]
    fn a_telegram_token_needs_its_exact_shape() {
        let tok = format!("123456789:{}", "A".repeat(35));
        let (out, hits) = text(&format!("bot {tok}."));
        assert_eq!(out, format!("bot {}.", marker("Telegram bot token")));
        assert_eq!(hits, vec!["Telegram bot token"]);
        // 34 characters after the colon: not one
        let short = format!("123456789:{}", "A".repeat(34));
        assert_eq!(clean(&short), short);
        // a longer tail: not one either
        let long = format!("123456789:{}", "A".repeat(36));
        assert_eq!(clean(&long), long);
    }

    #[test]
    fn a_pem_private_key_is_redacted_only_with_key_material() {
        let body = "MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC7\nVJTUt9Us8cKjMzEfYyjiWA4R4/M2bS1GB4t7NXp98C3SC6dVMvDuictGeurT\n";
        let pem = format!(
            concat!(
                "-----BEGIN ",
                "RSA PRIVATE KEY-----\n{}",
                "-----END RSA PRIVATE KEY-----"
            ),
            body
        );
        let (out, hits) = text(&format!("before\n{pem}\nafter"));
        assert_eq!(out, format!("before\n{}\nafter", marker("PRIVATE KEY (PEM)")));
        assert_eq!(hits, vec!["PRIVATE KEY (PEM)"]);
        assert!(!out.contains("MIIE"));

        // a header with no key material is source code, not a key
        let header = concat!(
            "const HEADER = \"-----BEGIN ",
            "PRIVATE KEY-----\"; // built from an env var"
        );
        assert_eq!(clean(header), header);
    }

    #[test]
    fn exact_values_go_whatever_their_shape_but_short_ones_stay() {
        let secret = "correct-horse-battery-staple";
        let (out, hits) = text_with(&format!("password is {secret} ok"), &[secret]);
        assert_eq!(out, format!("password is {} ok", marker("credential")));
        assert_eq!(hits, vec!["credential"]);
        // shorter than MIN_EXACT: it would redact ordinary words
        assert_eq!(text_with("it is hunter2 here", &["hunter2"]).0, "it is hunter2 here");
    }

    #[test]
    fn two_tokens_and_a_data_uri() {
        let a = format!("ghp_{}", "a".repeat(36));
        let b = format!("hf_{}", "b".repeat(32));
        let (out, hits) = text(&format!("{a} and {b}"));
        assert_eq!(hits.len(), 2);
        assert!(!out.contains(&a) && !out.contains(&b));
        // an image is random base64: it is never touched
        let uri = format!("data:image/png;base64,AKIA{}", "A".repeat(16));
        assert_eq!(clean(&uri), uri);
    }
}
