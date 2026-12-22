//! Run classes (design 4.6): how an attempt ended, and the exit code `mm-agent run` returns for it. What a queue does
//! about each is the queue's table.

use serde::{Deserialize, Serialize};

macro_rules! run_classes {
    ($($(#[$doc:meta])* $variant:ident = $code:literal, $name:literal;)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum RunClass {
            $($(#[$doc])* $variant,)*
        }

        impl RunClass {
            pub const ALL: &'static [RunClass] = &[$(Self::$variant,)*];

            pub fn exit_code(self) -> i32 {
                match self {
                    $(Self::$variant => $code,)*
                }
            }

            pub fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)*
                }
            }
        }
    };
}

run_classes! {
    Ok = 0, "ok";
    Usage = 2, "usage";
    /// No answer, or an unmet expectation.
    Empty = 10, "empty";
    NoOutput = 11, "no_output";
    Timeout = 12, "timeout";
    Unavailable = 13, "unavailable";
    Auth = 14, "auth";
    Quota = 15, "quota";
    /// A bad model or flag, or a prompt too large.
    Rejected = 16, "rejected";
    /// A tool or permission was denied.
    Refused = 17, "refused";
    CutShort = 18, "cut_short";
    PolicyDenied = 19, "policy_denied";
    SandboxUnavailable = 20, "sandbox_unavailable";
    Verify = 24, "verify";
    Interrupted = 130, "interrupted";
}

impl RunClass {
    /// The class an exit code of `mm-agent run` stands for; `None` for a code it never returns.
    pub fn from_exit_code(code: i32) -> Option<Self> {
        // 143 (terminated) is the second code of `interrupted`.
        let code = if code == 143 { 130 } else { code };
        Self::ALL.iter().copied().find(|class| class.exit_code() == code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_match_the_design() {
        let codes: Vec<i32> = RunClass::ALL.iter().map(|c| c.exit_code()).collect();
        assert_eq!(codes, [0, 2, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 24, 130]);
        for &class in RunClass::ALL {
            assert_eq!(RunClass::from_exit_code(class.exit_code()), Some(class));
        }
        assert_eq!(RunClass::from_exit_code(143), Some(RunClass::Interrupted));
        assert_eq!(RunClass::from_exit_code(1), None);
    }

    #[test]
    fn serialized_names_are_the_printed_names() {
        for &class in RunClass::ALL {
            assert_eq!(
                serde_json::to_string(&class).unwrap(),
                format!("\"{}\"", class.as_str())
            );
        }
    }
}
