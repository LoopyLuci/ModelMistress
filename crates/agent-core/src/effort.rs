//! Effort selection (design 4.8): effort follows complexity; the model and reviewer follow stakes.

use serde::{Deserialize, Serialize};

use crate::task::Effort;

/// From this many prompt characters on, `auto` means high.
pub const LONG_PROMPT_CHARS: usize = 4000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Complexity {
    Simple,
    Normal,
    Complex,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stakes {
    Low,
    #[default]
    Normal,
    High,
}

impl Stakes {
    pub fn needs_review(self) -> bool {
        self > Self::Low
    }
}

/// Why an effort was chosen, for the run log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffortSource {
    Explicit,
    Audit,
    Complexity,
    PromptLength,
}

/// Never returns `Auto`, and returns `Xhigh` only when it was asked for.
pub fn resolve(
    requested: Effort,
    complexity: Option<Complexity>,
    audit: bool,
    prompt_chars: usize,
) -> (Effort, EffortSource) {
    if requested != Effort::Auto {
        return (requested, EffortSource::Explicit);
    }
    if audit {
        return (Effort::High, EffortSource::Audit);
    }
    if let Some(complexity) = complexity {
        let effort = match complexity {
            Complexity::Simple => Effort::Low,
            Complexity::Normal => Effort::Medium,
            Complexity::Complex => Effort::High,
        };
        return (effort, EffortSource::Complexity);
    }
    let effort = if prompt_chars < LONG_PROMPT_CHARS {
        Effort::Medium
    } else {
        Effort::High
    };
    (effort, EffortSource::PromptLength)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effort_table() {
        use Complexity::*;
        use EffortSource as S;
        let auto = Effort::Auto;
        for (requested, complexity, audit, chars, want) in [
            (Effort::Xhigh, Some(Simple), true, 1, (Effort::Xhigh, S::Explicit)),
            (Effort::Low, None, false, 100_000, (Effort::Low, S::Explicit)),
            (auto, Some(Simple), true, 1, (Effort::High, S::Audit)),
            (auto, Some(Simple), false, 100_000, (Effort::Low, S::Complexity)),
            (auto, Some(Normal), false, 1, (Effort::Medium, S::Complexity)),
            (auto, Some(Complex), false, 1, (Effort::High, S::Complexity)),
            (auto, None, false, 3999, (Effort::Medium, S::PromptLength)),
            (auto, None, false, 4000, (Effort::High, S::PromptLength)),
            (auto, None, false, usize::MAX, (Effort::High, S::PromptLength)),
        ] {
            assert_eq!(
                resolve(requested, complexity, audit, chars),
                want,
                "{complexity:?} {chars}"
            );
        }
    }

    #[test]
    fn effort_stakes_decide_the_review() {
        assert!(!Stakes::Low.needs_review());
        assert!(Stakes::Normal.needs_review() && Stakes::High.needs_review());
    }
}
