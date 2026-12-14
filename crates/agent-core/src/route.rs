//! Lane routing (design 4.8): the decision order that picks a role, the class a role asks for, and the first eligible
//! lane of that class, with the reason each earlier candidate was skipped.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::catalog::Catalog;
use crate::effort::Stakes;
use crate::task::{DataClass, ModelClass, Role};

const BUILTIN: &str = include_str!("../assets/classes.toml");

/// What is true of a piece of work.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Signals {
    /// Bulk or mechanical.
    pub bulk: bool,
    pub read_many: bool,
    pub parallel: bool,
    pub current_data: bool,
    pub review: bool,
    /// The review is to attack the work.
    pub attack: bool,
    pub findings: bool,
    pub done_check: bool,
    /// Ambiguous, or the cause is unknown.
    pub unclear: bool,
}

/// The decision order: the first that holds wins, and anything else is building.
pub fn decide(signals: Signals) -> Role {
    let s = signals;
    let review = if s.attack { Role::AttackReview } else { Role::Review };
    [
        (s.bulk, Role::Bulk),
        (s.read_many, Role::Read),
        (s.parallel, Role::FanOut),
        (s.current_data, Role::Research),
        (s.review || s.attack, review),
        (s.findings, Role::VerifyFinding),
        (s.done_check, Role::VerifyDone),
        (s.unclear, Role::Plan),
    ]
    .into_iter()
    .find_map(|(holds, role)| holds.then_some(role))
    .unwrap_or(Role::Build)
}

/// Guesses the signals from the words of a request.
pub fn signals_from_text(text: &str) -> Signals {
    let spaced: String = text
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    let padded = format!(" {} ", spaced.split_whitespace().collect::<Vec<_>>().join(" "));
    let has = |keys: &[&str]| keys.iter().any(|key| padded.contains(&format!(" {key} ")));
    Signals {
        bulk: has(&["bulk", "mechanical", "rename", "reformat", "boilerplate"]),
        read_many: has(&["read all", "summarize", "summarise", "search the", "scan", "inventory"]),
        parallel: has(&["parallel", "fan out", "for each"]),
        current_data: has(&["latest", "current", "today", "research", "look up"]),
        review: has(&["review", "audit"]),
        attack: has(&["attack", "red team", "break it"]),
        findings: has(&["finding", "findings"]),
        done_check: has(&["is it done", "verify done", "done check", "acceptance"]),
        unclear: has(&[
            "unclear",
            "ambiguous",
            "unknown cause",
            "why",
            "investigate",
            "plan",
            "design",
        ]),
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Eligibility {
    pub public: BTreeSet<String>,
    /// Who may see data above `public`.
    pub private: BTreeSet<String>,
    pub write: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Candidates {
    pub frontier: Vec<String>,
    pub fast: Vec<String>,
    pub swarm: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Classes {
    pub classes: Candidates,
    pub eligibility: Eligibility,
    pub roles: BTreeMap<String, ModelClass>,
}

/// The snake case name of a role, as files and reports write it.
pub(crate) fn role_name(role: Role) -> String {
    match serde_json::to_value(role) {
        Ok(serde_json::Value::String(name)) => name,
        _ => format!("{role:?}"),
    }
}

impl Classes {
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        Ok(toml::from_str(text)?)
    }

    pub fn builtin() -> Self {
        Self::parse(BUILTIN).expect("the built-in classes are checked by tests")
    }

    pub fn candidates(&self, class: ModelClass) -> &[String] {
        match class {
            ModelClass::Frontier => &self.classes.frontier,
            ModelClass::Fast => &self.classes.fast,
            ModelClass::Swarm => &self.classes.swarm,
        }
    }

    /// High stakes always ask for frontier; so does a role the file does not list.
    pub fn class_for(&self, role: Role, stakes: Stakes) -> ModelClass {
        if stakes == Stakes::High {
            return ModelClass::Frontier;
        }
        self.roles
            .get(&role_name(role))
            .copied()
            .unwrap_or(ModelClass::Frontier)
    }
}

/// What this machine and project permit. Empty sets permit nothing.
#[derive(Debug, Clone)]
pub struct RouteContext {
    pub installed: BTreeSet<String>,
    pub disabled: BTreeSet<String>,
    /// The project's `allowed_lanes`.
    pub allowed: BTreeSet<String>,
    pub data_class: DataClass,
    /// The work changes files.
    pub writes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkipReason {
    UnknownLane,
    Disabled,
    NotInstalled,
    NotAllowedByProject,
    MayNotSeeData,
    MayNotWrite,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skipped {
    pub lane: String,
    pub reason: SkipReason,
}

/// `lane` is `None` when every candidate was skipped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Route {
    pub class: ModelClass,
    pub lane: Option<String>,
    pub skipped: Vec<Skipped>,
}

/// Why this lane may not take the work; `None` when it may.
pub fn skip_reason(catalog: &Catalog, classes: &Classes, context: &RouteContext, lane: &str) -> Option<SkipReason> {
    let Some(entry) = catalog.lane(lane) else {
        return Some(SkipReason::UnknownLane);
    };
    let may_see = if context.data_class == DataClass::Public {
        &classes.eligibility.public
    } else {
        &classes.eligibility.private
    };
    if context.disabled.contains(lane) {
        Some(SkipReason::Disabled)
    } else if !context.installed.contains(lane) {
        Some(SkipReason::NotInstalled)
    } else if !context.allowed.contains(lane) {
        Some(SkipReason::NotAllowedByProject)
    } else if !may_see.contains(lane) {
        Some(SkipReason::MayNotSeeData)
    } else if context.writes && (entry.writes != Some(true) || !classes.eligibility.write.contains(lane)) {
        Some(SkipReason::MayNotWrite)
    } else {
        None
    }
}

/// The first eligible candidate of the class.
pub fn route(catalog: &Catalog, classes: &Classes, context: &RouteContext, class: ModelClass) -> Route {
    let mut skipped = Vec::new();
    let mut chosen = None;
    for lane in classes.candidates(class) {
        match skip_reason(catalog, classes, context, lane) {
            Some(reason) => skipped.push(Skipped {
                lane: lane.clone(),
                reason,
            }),
            None => {
                chosen = Some(lane.clone());
                break;
            }
        }
    }
    Route {
        class,
        lane: chosen,
        skipped,
    }
}

/// A suggestion from the words of a request, ready to print as JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Suggestion {
    pub role: Role,
    pub route: Route,
}

pub fn suggest(catalog: &Catalog, classes: &Classes, context: &RouteContext, text: &str, stakes: Stakes) -> Suggestion {
    let role = decide(signals_from_text(text));
    let route = route(catalog, classes, context, classes.class_for(role, stakes));
    Suggestion { role, route }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| id.to_string()).collect()
    }

    fn everything(data_class: DataClass, writes: bool) -> RouteContext {
        let all: BTreeSet<String> = Catalog::builtin().lanes.into_iter().map(|l| l.id).collect();
        RouteContext {
            installed: all.clone(),
            disabled: BTreeSet::new(),
            allowed: all,
            data_class,
            writes,
        }
    }

    #[test]
    fn every_decision_branch() {
        let none = Signals::default();
        for (signals, want) in [
            (Signals { bulk: true, ..none }, Role::Bulk),
            (
                Signals {
                    read_many: true,
                    ..none
                },
                Role::Read,
            ),
            (Signals { parallel: true, ..none }, Role::FanOut),
            (
                Signals {
                    current_data: true,
                    ..none
                },
                Role::Research,
            ),
            (Signals { review: true, ..none }, Role::Review),
            (Signals { attack: true, ..none }, Role::AttackReview),
            (Signals { findings: true, ..none }, Role::VerifyFinding),
            (
                Signals {
                    done_check: true,
                    ..none
                },
                Role::VerifyDone,
            ),
            (Signals { unclear: true, ..none }, Role::Plan),
            (none, Role::Build),
        ] {
            assert_eq!(decide(signals), want, "{signals:?}");
        }
    }

    #[test]
    fn earlier_decisions_win() {
        let mut signals = Signals {
            bulk: true,
            read_many: true,
            parallel: true,
            current_data: true,
            review: true,
            attack: false,
            findings: true,
            done_check: true,
            unclear: true,
        };
        type Clear = fn(&mut Signals);
        let order: [(Role, Clear); 8] = [
            (Role::Bulk, |s| s.bulk = false),
            (Role::Read, |s| s.read_many = false),
            (Role::FanOut, |s| s.parallel = false),
            (Role::Research, |s| s.current_data = false),
            (Role::Review, |s| s.review = false),
            (Role::VerifyFinding, |s| s.findings = false),
            (Role::VerifyDone, |s| s.done_check = false),
            (Role::Plan, |s| s.unclear = false),
        ];
        for (role, clear) in order {
            assert_eq!(decide(signals), role);
            clear(&mut signals);
        }
        assert_eq!(decide(signals), Role::Build);
    }

    #[test]
    fn route_suggestion_by_keywords() {
        for (text, want) in [
            ("Rename the flag everywhere", Role::Bulk),
            ("Summarize these logs", Role::Read),
            ("Do this for each crate", Role::FanOut),
            ("Look up the latest release", Role::Research),
            ("Please review this diff", Role::Review),
            ("Red-team the parser", Role::AttackReview),
            ("Check each finding", Role::VerifyFinding),
            ("Is it done?", Role::VerifyDone),
            ("Why does it crash", Role::Plan),
            ("Add a button to the planner", Role::Build),
        ] {
            assert_eq!(decide(signals_from_text(text)), want, "{text}");
        }
        let suggestion = suggest(
            &Catalog::builtin(),
            &Classes::builtin(),
            &everything(DataClass::Public, false),
            "rename it",
            Stakes::Normal,
        );
        let json = serde_json::to_value(&suggestion).unwrap();
        assert_eq!(json["role"], "bulk");
        assert_eq!(json["route"]["class"], "swarm");
        assert_eq!(json["route"]["lane"], "qwen");
    }

    #[test]
    fn route_files_name_only_catalog_lanes_and_every_role() {
        let (catalog, classes) = (Catalog::builtin(), Classes::builtin());
        let listed = [ModelClass::Frontier, ModelClass::Fast, ModelClass::Swarm]
            .into_iter()
            .flat_map(|c| classes.candidates(c))
            .chain(&classes.eligibility.public)
            .chain(&classes.eligibility.private)
            .chain(&classes.eligibility.write);
        for lane in listed {
            assert!(catalog.lane(lane).is_some(), "{lane}");
        }
        assert_eq!(classes.roles.len(), crate::roles::ALL_ROLES.len());
        for role in crate::roles::ALL_ROLES {
            assert!(classes.roles.contains_key(&role_name(role)), "{role:?}");
        }
    }

    #[test]
    fn route_class_follows_role_and_stakes() {
        let classes = Classes::builtin();
        assert_eq!(classes.class_for(Role::Plan, Stakes::Normal), ModelClass::Frontier);
        assert_eq!(classes.class_for(Role::Build, Stakes::Low), ModelClass::Fast);
        assert_eq!(classes.class_for(Role::Bulk, Stakes::Normal), ModelClass::Swarm);
        assert_eq!(classes.class_for(Role::Bulk, Stakes::High), ModelClass::Frontier);
    }

    #[test]
    fn route_skip_reasons_and_eligibility() {
        let (catalog, classes) = (Catalog::builtin(), Classes::builtin());
        let base = everything(DataClass::Working, true);
        let mut disabled = base.clone();
        disabled.disabled = set(&["claude"]);
        let mut missing = base.clone();
        missing.installed.remove("claude");
        let mut unlisted = base.clone();
        unlisted.allowed.clear();
        let cases = [
            ("nope", base.clone(), Some(SkipReason::UnknownLane)),
            ("claude", disabled, Some(SkipReason::Disabled)),
            ("claude", missing, Some(SkipReason::NotInstalled)),
            ("claude", unlisted, Some(SkipReason::NotAllowedByProject)),
            ("grok", base.clone(), Some(SkipReason::MayNotSeeData)),
            ("grok", everything(DataClass::Public, true), None),
            ("text", base.clone(), Some(SkipReason::MayNotWrite)),
            ("text", everything(DataClass::Working, false), None),
            ("claude", base, None),
        ];
        for (lane, context, want) in cases {
            assert_eq!(skip_reason(&catalog, &classes, &context, lane), want, "{lane}");
        }
    }

    #[test]
    fn route_takes_the_first_eligible_lane_and_says_why_others_were_skipped() {
        let (catalog, classes) = (Catalog::builtin(), Classes::builtin());
        let mut context = everything(DataClass::Working, true);
        context.installed = set(&["grok", "abp"]);
        let routed = route(&catalog, &classes, &context, ModelClass::Frontier);
        assert_eq!(routed.lane.as_deref(), Some("abp"));
        let reasons: Vec<(&str, SkipReason)> = routed.skipped.iter().map(|s| (s.lane.as_str(), s.reason)).collect();
        assert_eq!(
            reasons,
            [
                ("claude", SkipReason::NotInstalled),
                ("codex", SkipReason::NotInstalled),
                ("grok", SkipReason::MayNotSeeData),
                ("agy", SkipReason::NotInstalled),
            ]
        );
        context.allowed.clear();
        let none = route(&catalog, &classes, &context, ModelClass::Frontier);
        assert_eq!(none.lane, None);
        assert_eq!(none.skipped.len(), classes.candidates(ModelClass::Frontier).len());
    }
}
