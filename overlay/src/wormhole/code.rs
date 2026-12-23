//! Wormhole codes: a nameplate and three PGP words, such as `4217-absurd-aftermath-acme`.
//!
//! The three words spell three random secret bytes. The word at position `i` comes from the even list when `i` is even and
//! the odd list when it is odd, so a dropped or swapped word is noticed. Reading is forgiving about case and separators.

use super::{words, Result, WormholeError};

pub const NAMEPLATE_MAX: u32 = 65535;
pub const WORD_COUNT: usize = 3;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Code {
    pub nameplate: u32,
    pub secret: [u8; WORD_COUNT],
}

fn word_for(position: usize, byte: u8) -> &'static str {
    if position % 2 == 1 {
        words::ODD[byte as usize]
    } else {
        words::EVEN[byte as usize]
    }
}

impl Code {
    pub fn new(nameplate: u32, secret: [u8; WORD_COUNT]) -> Result<Self> {
        if !(1..=NAMEPLATE_MAX).contains(&nameplate) {
            return Err(WormholeError::new(format!(
                "the number must be from 1 to {NAMEPLATE_MAX}"
            )));
        }
        Ok(Self { nameplate, secret })
    }

    pub fn generate(nameplate: u32) -> Result<Self> {
        let mut secret = [0u8; WORD_COUNT];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut secret);
        Self::new(nameplate, secret)
    }

    /// What SPAKE2 is run with: the normalised code. The nameplate is inside it.
    pub fn password(&self) -> Vec<u8> {
        self.to_string().into_bytes()
    }

    /// Read a code back. The reason is named when it does not check out.
    pub fn parse(text: &str) -> Result<Self> {
        let normal = normalise(text);
        let parts: Vec<&str> = normal.split('-').collect();
        if parts.len() != WORD_COUNT + 1 || parts[0].is_empty() {
            return Err(WormholeError::new(format!(
                "a code is a number and {WORD_COUNT} words, such as 4217-absurd-aftermath-acme"
            )));
        }
        if !parts[0].bytes().all(|b| b.is_ascii_digit()) {
            return Err(WormholeError::new("the code starts with a number, the nameplate"));
        }
        let nameplate: u32 = parts[0]
            .parse()
            .map_err(|_| WormholeError::new("the number is too large"))?;
        let mut secret = [0u8; WORD_COUNT];
        for (position, word) in parts[1..].iter().enumerate() {
            let (byte, parity) =
                lookup(word).ok_or_else(|| WormholeError::new(format!("'{word}' is not a word in the code list")))?;
            if parity != position % 2 {
                return Err(WormholeError::new(format!(
                    "word {} is in the wrong place; a word may be missing or out of order",
                    position + 1
                )));
            }
            secret[position] = byte;
        }
        Self::new(nameplate, secret)
    }
}

impl std::fmt::Display for Code {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.nameplate)?;
        for (position, byte) in self.secret.iter().enumerate() {
            write!(f, "-{}", word_for(position, *byte))?;
        }
        Ok(())
    }
}

fn lookup(word: &str) -> Option<(u8, usize)> {
    if let Some(i) = words::EVEN.iter().position(|w| *w == word) {
        return Some((i as u8, 0));
    }
    words::ODD.iter().position(|w| *w == word).map(|i| (i as u8, 1))
}

/// Lower case; runs of spaces, underscores and dashes become one dash.
pub fn normalise(text: &str) -> String {
    let mut out = String::new();
    let mut pending = false;
    for c in text.trim().to_lowercase().chars() {
        if c.is_whitespace() || c == '_' || c == '-' {
            pending = true;
        } else {
            if pending && !out.is_empty() {
                out.push('-');
            }
            pending = false;
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_code_round_trips() {
        let code = Code::new(4217, [1, 2, 3]).unwrap();
        assert_eq!(code.to_string(), "4217-absurd-aftermath-acme");
        assert_eq!(Code::parse("  4217 Absurd_aftermath ACME ").unwrap(), code);
    }

    #[test]
    fn a_swapped_word_is_refused_with_the_place() {
        let error = Code::parse("4217-aftermath-absurd-acme").unwrap_err();
        assert!(error.0.contains("wrong place"), "{error}");
    }

    #[test]
    fn bad_codes_say_why() {
        assert!(Code::parse("hello").unwrap_err().0.contains("a number and 3 words"));
        assert!(Code::parse("0-absurd-aftermath-acme")
            .unwrap_err()
            .0
            .contains("1 to 65535"));
        assert!(Code::parse("12-nonsense-aftermath-acme")
            .unwrap_err()
            .0
            .contains("not a word"));
    }

    #[test]
    fn a_generated_code_parses_back() {
        let code = Code::generate(65535).unwrap();
        assert_eq!(Code::parse(&code.to_string()).unwrap(), code);
    }
}
