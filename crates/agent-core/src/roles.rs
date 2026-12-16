//! Role assignment (design 4.8): recorded facts first, then billing order, then the user's order. An unknown fact
//! never satisfies a role.

use serde::Serialize;

use crate::catalog::LaneEntry;
use crate::route::role_name;
use crate::task::Role;

pub const ALL_ROLES: [Role; 12] = [
    Role::Plan,
    Role::Build,
    Role::Review,
    Role::AttackReview,
    Role::VerifyFinding,
    Role::VerifyDone,
    Role::Research,
    Role::Bulk,
    Role::Read,
    Role::Private,
    Role::FanOut,
    Role::LongContext,
];

fn has_facts_for(lane: &LaneEntry, role: Role) -> bool {
    let fact = match role {
        Role::Build => lane.writes,
        Role::Research => lane.web,
        Role::Private => lane.local,
        Role::FanOut => lane.parallel,
        Role::LongContext => lane.long_context,
        _ => Some(true),
    };
    // A lane nothing can drive (no broker protocol and no sign-in) takes no role.
    fact == Some(true) && (lane.own_login || !lane.broker.is_empty())
}

/// The preferred lane for a role among `lanes`, which are the usable ones in the user's order.
fn pick(lanes: &[LaneEntry], role: Role, fits: impl Fn(&LaneEntry) -> bool) -> Option<&LaneEntry> {
    lanes
        .iter()
        .filter(|lane| has_facts_for(lane, role) && fits(lane))
        // Unknown billing comes last; `min_by_key` keeps the user's order between equals.
        .min_by_key(|lane| (lane.billing.is_none(), lane.billing))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Assigned {
    pub role: Role,
    pub lane: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Stack {
    pub roles: Vec<Assigned>,
    /// One line for each role nobody can take.
    pub gaps: Vec<String>,
}

impl Stack {
    pub fn lane(&self, role: Role) -> Option<&str> {
        self.roles.iter().find(|a| a.role == role)?.lane.as_deref()
    }
}

/// Assigns every role. The two reviewers need a model family known to differ from the builder's.
pub fn assign(lanes: &[LaneEntry]) -> Stack {
    let builder_family = pick(lanes, Role::Build, |_| true).and_then(|lane| lane.family.as_deref());
    let mut roles = Vec::new();
    let mut gaps = Vec::new();
    for role in ALL_ROLES {
        let review = matches!(role, Role::Review | Role::AttackReview);
        let lane = pick(lanes, role, |lane| {
            let family = lane.family.as_deref();
            !review || (family.is_some() && builder_family.is_some() && family != builder_family)
        });
        if lane.is_none() {
            let why = if review {
                "audit pending, no lane of a different model family from the builder"
            } else {
                "no lane is known to be able to"
            };
            gaps.push(format!("{}: {why}", role_name(role)));
        }
        roles.push(Assigned {
            role,
            lane: lane.map(|l| l.id.clone()),
        });
    }
    Stack { roles, gaps }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{Billing, Catalog};

    fn lane(id: &str, family: Option<&str>, billing: Option<Billing>) -> LaneEntry {
        LaneEntry {
            id: id.into(),
            own_login: true,
            family: family.map(Into::into),
            billing,
            writes: Some(true),
            ..LaneEntry::default()
        }
    }

    #[test]
    fn roles_follow_billing_then_the_users_order() {
        let lanes = [
            lane("unknown", None, None),
            lane("paid", None, Some(Billing::PerToken)),
            lane("sub_a", None, Some(Billing::Subscription)),
            lane("sub_b", None, Some(Billing::Subscription)),
        ];
        assert_eq!(assign(&lanes).lane(Role::Plan), Some("sub_a"));
        assert_eq!(assign(&lanes[..2]).lane(Role::Plan), Some("paid"));
        assert_eq!(assign(&lanes[..1]).lane(Role::Plan), Some("unknown"));
    }

    #[test]
    fn roles_need_known_facts() {
        type Set = fn(&mut LaneEntry, Option<bool>);
        let needs: [(Role, Set); 5] = [
            (Role::Build, |l, v| l.writes = v),
            (Role::Research, |l, v| l.web = v),
            (Role::Private, |l, v| l.local = v),
            (Role::FanOut, |l, v| l.parallel = v),
            (Role::LongContext, |l, v| l.long_context = v),
        ];
        for (role, set) in needs {
            let mut one = [lane("a", None, None)];
            for (value, want) in [(None, None), (Some(false), None), (Some(true), Some("a"))] {
                set(&mut one[0], value);
                assert_eq!(assign(&one).lane(role), want, "{role:?} {value:?}");
            }
        }
        let undriven = [LaneEntry {
            own_login: false,
            ..lane("chat", None, None)
        }];
        assert_eq!(assign(&undriven).gaps.len(), ALL_ROLES.len());
    }

    #[test]
    fn roles_reviewer_is_from_another_family_or_the_audit_is_pending() {
        let same = [
            lane("a", Some("x"), None),
            lane("b", Some("x"), None),
            lane("c", None, None),
        ];
        let stack = assign(&same);
        assert_eq!(stack.lane(Role::Review), None);
        assert_eq!(stack.lane(Role::AttackReview), None);
        assert!(stack.gaps.iter().any(|g| g.starts_with("review: audit pending")));

        let two = [lane("a", Some("x"), None), lane("d", Some("y"), None)];
        assert_eq!(assign(&two).lane(Role::Review), Some("d"));

        let unknown_builder = [lane("c", None, None), lane("d", Some("y"), None)];
        assert_eq!(assign(&unknown_builder).lane(Role::Review), None);
    }

    #[test]
    fn roles_of_the_builtin_catalog_state_their_gaps() {
        let stack = assign(&Catalog::builtin().lanes);
        assert_eq!(stack.roles.len(), ALL_ROLES.len());
        assert_eq!(stack.lane(Role::Private), None);
        assert!(stack.gaps.iter().any(|g| g.starts_with("private:")));
        assert!(stack.lane(Role::Review).is_some());
        assert_ne!(stack.lane(Role::Review), stack.lane(Role::Build));
    }
}
