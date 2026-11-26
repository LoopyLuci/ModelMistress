//! Votes: the `VOTE:` line an agent ends with, and the four rules that turn votes into an outcome.

use super::model::{Choice, VoteRule};

/// The last `VOTE: approve|reject|abstain - reason` line of a text: the choice and the reason. `None` when there is no
/// such line, or it says something else.
pub fn parse_vote(text: &str) -> Option<(Choice, String)> {
    for line in text.lines().rev() {
        let l = line
            .trim()
            .trim_start_matches(['*', '_', '`', '>', '-', ' '])
            .trim_end_matches(['*', '_', '`']);
        let Some(head) = l.get(..5) else { continue };
        if !head.eq_ignore_ascii_case("vote:") {
            continue;
        }
        let rest = l[5..].trim().trim_start_matches(['*', '_', '`', '[', ' ']);
        let word: String = rest.chars().take_while(|c| c.is_alphabetic()).collect();
        let choice = match word.to_lowercase().as_str() {
            "approve" | "approved" | "yes" | "accept" | "agree" | "for" | "aye" => Choice::Approve,
            "reject" | "rejected" | "no" | "deny" | "against" | "oppose" | "nay" => Choice::Reject,
            "abstain" | "abstained" | "pass" | "neutral" => Choice::Abstain,
            _ => return None,
        };
        let reason = rest[word.len()..]
            .trim_start_matches(['*', '_', '`', ']', ' ', '-', ':', ',', '.', '\u{2013}', '\u{2014}'])
            .trim()
            .to_string();
        return Some((choice, reason));
    }
    None
}

/// What the votes add up to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tally {
    pub approve: f64,
    pub reject: f64,
    pub abstain: f64,
    /// approve / (approve + reject); 0 when nobody voted either way.
    pub share: f64,
    /// `None` for `human_final`: the owner decides.
    pub passed: Option<bool>,
}

/// Counts `(weight, choice)` votes under a rule. `majority` and `unanimous` count every vote as 1.
pub fn tally(rule: VoteRule, votes: &[(f64, Choice)]) -> Tally {
    let (mut approve, mut reject, mut abstain) = (0.0, 0.0, 0.0);
    for (w, c) in votes {
        let w = if rule == VoteRule::Weighted { *w } else { 1.0 };
        match c {
            Choice::Approve => approve += w,
            Choice::Reject => reject += w,
            Choice::Abstain => abstain += w,
        }
    }
    let cast = approve + reject;
    let share = if cast > 0.0 { approve / cast } else { 0.0 };
    let passed = match rule {
        VoteRule::Majority | VoteRule::Weighted => Some(approve > reject),
        VoteRule::Unanimous => Some(reject == 0.0 && approve > 0.0),
        VoteRule::HumanFinal => None,
    };
    Tally {
        approve,
        reject,
        abstain,
        share,
        passed,
    }
}

#[cfg(test)]
mod tests {
    use super::Choice::*;
    use super::*;

    #[test]
    fn a_vote_line_is_found_in_the_ways_models_write_it() {
        let p = |t: &str| parse_vote(t);
        assert_eq!(
            p("VOTE: approve - the plan is sound"),
            Some((Approve, "the plan is sound".into()))
        );
        assert_eq!(
            p("Thinking it over...\n\nvote: Reject: too risky"),
            Some((Reject, "too risky".into()))
        );
        assert_eq!(
            p("**VOTE: abstain** because I lack data"),
            Some((Abstain, "because I lack data".into()))
        );
        assert_eq!(p("> VOTE: yes"), Some((Approve, String::new())));
        assert_eq!(p("- `VOTE: against` \u{2014} cost"), Some((Reject, "cost".into())));
        assert_eq!(p("VOTE: Approved."), Some((Approve, String::new())));
        assert_eq!(p("VOTE: [approve] fine"), Some((Approve, "fine".into())));
    }

    #[test]
    fn the_last_vote_line_counts_and_anything_else_is_no_vote() {
        assert_eq!(
            parse_vote("VOTE: approve\nOn reflection:\nVOTE: reject - no"),
            Some((Reject, "no".into()))
        );
        assert_eq!(parse_vote("I approve of this."), None);
        assert_eq!(parse_vote("VOTE: maybe"), None);
        assert_eq!(parse_vote("VOTE:"), None);
        assert_eq!(parse_vote(""), None);
        assert_eq!(parse_vote("voted yes"), None);
        assert_eq!(
            parse_vote("\u{00e9}\u{00e9}\u{00e9}\u{00e9}\nVOTE: no"),
            Some((Reject, String::new())),
            "multibyte lines do not break the slicing"
        );
    }

    #[test]
    fn majority_counts_approvals_against_rejections_and_ignores_abstentions() {
        let t = tally(
            VoteRule::Majority,
            &[(1.0, Approve), (1.0, Approve), (1.0, Reject), (1.0, Abstain)],
        );
        assert_eq!((t.approve, t.reject, t.abstain, t.passed), (2.0, 1.0, 1.0, Some(true)));
        assert!((t.share - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(
            tally(VoteRule::Majority, &[(1.0, Approve), (1.0, Reject)]).passed,
            Some(false),
            "a tie fails"
        );
        assert_eq!(
            tally(VoteRule::Majority, &[(1.0, Abstain), (1.0, Abstain)]).passed,
            Some(false),
            "no vote cast fails"
        );
        assert_eq!(tally(VoteRule::Majority, &[]).share, 0.0);
        // the weights do not count under majority
        assert_eq!(
            tally(VoteRule::Majority, &[(9.0, Reject), (1.0, Approve), (1.0, Approve)]).passed,
            Some(true)
        );
    }

    #[test]
    fn unanimous_needs_an_approval_and_no_rejection() {
        assert_eq!(
            tally(VoteRule::Unanimous, &[(1.0, Approve), (1.0, Abstain)]).passed,
            Some(true)
        );
        assert_eq!(
            tally(VoteRule::Unanimous, &[(1.0, Approve), (1.0, Approve), (1.0, Reject)]).passed,
            Some(false)
        );
        assert_eq!(tally(VoteRule::Unanimous, &[(1.0, Abstain)]).passed, Some(false));
    }

    #[test]
    fn weighted_counts_each_vote_by_its_weight() {
        let t = tally(VoteRule::Weighted, &[(3.0, Reject), (1.0, Approve), (1.0, Approve)]);
        assert_eq!((t.approve, t.reject, t.passed), (2.0, 3.0, Some(false)));
        let t = tally(VoteRule::Weighted, &[(3.0, Approve), (1.0, Reject), (1.0, Reject)]);
        assert_eq!(t.passed, Some(true));
        assert!((t.share - 0.6).abs() < 1e-9);
    }

    #[test]
    fn human_final_leaves_the_outcome_to_the_owner_but_still_counts() {
        let t = tally(VoteRule::HumanFinal, &[(1.0, Approve), (1.0, Reject), (1.0, Approve)]);
        assert_eq!(t.passed, None);
        assert_eq!((t.approve, t.reject), (2.0, 1.0));
    }
}
