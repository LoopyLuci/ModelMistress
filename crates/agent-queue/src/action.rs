//! The class-to-action table of design 4.6.

use mm_agent_core::class::RunClass;

/// What the queue does with a task after an attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// The attempt verified: publish it.
    Publish,
    Fail,
    /// Run again, uses an attempt.
    Retry,
    /// Run again after a growing delay, uses an attempt.
    Backoff,
    /// One more attempt, told what verification printed.
    Repair,
    /// Ask for another lane ([`mm_agent_core::fallback`]); uses no attempt.
    Fallback,
    NeedsOwner,
    /// Blocked until a sandbox probe passes; uses no attempt.
    AwaitSandbox,
}

/// How often this task has already ended in the classes that are only retried once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub timeouts: u32,
    pub verify_failures: u32,
}

/// The action for an attempt that ended in `class`. The limit of `max_attempts` applies on top.
pub fn action(class: RunClass, before: Counts) -> Action {
    match class {
        RunClass::Ok => Action::Publish,
        RunClass::Usage | RunClass::Rejected | RunClass::PolicyDenied => Action::Fail,
        RunClass::Empty => Action::Backoff,
        RunClass::NoOutput | RunClass::CutShort | RunClass::Interrupted => Action::Retry,
        RunClass::Timeout if before.timeouts == 0 => Action::Retry,
        RunClass::Verify if before.verify_failures == 0 => Action::Repair,
        RunClass::Timeout | RunClass::Verify | RunClass::Auth | RunClass::Refused => Action::NeedsOwner,
        RunClass::Unavailable | RunClass::Quota => Action::Fallback,
        RunClass::SandboxUnavailable => Action::AwaitSandbox,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_class_has_the_action_of_the_design() {
        use Action as A;
        let first: Vec<Action> = RunClass::ALL.iter().map(|&c| action(c, Counts::default())).collect();
        assert_eq!(
            first,
            [
                A::Publish,      // ok
                A::Fail,         // usage
                A::Backoff,      // empty
                A::Retry,        // no_output
                A::Retry,        // timeout
                A::Fallback,     // unavailable
                A::NeedsOwner,   // auth
                A::Fallback,     // quota
                A::Fail,         // rejected
                A::NeedsOwner,   // refused
                A::Retry,        // cut_short
                A::Fail,         // policy_denied
                A::AwaitSandbox, // sandbox_unavailable
                A::Repair,       // verify
                A::Retry,        // interrupted
            ]
        );
        let again = Counts {
            timeouts: 1,
            verify_failures: 1,
        };
        assert_eq!(action(RunClass::Timeout, again), A::NeedsOwner);
        assert_eq!(action(RunClass::Verify, again), A::NeedsOwner);
    }
}
