//! The agent presets and the playbooks (a ready-made table: who sits at it, how they talk, how they vote).

use serde_json::{json, Value};

use super::model::{Agent, Stance, Strategy, VoteRule};

/// A preset's role, what it does, and its standing instructions.
const PRESETS: &[(&str, &str, &str)] = &[
    (
        "moderator",
        "keeps the table on the goal and decides who speaks",
        "You moderate. Keep the table on the goal, name the next speakers, cut repetition and say when the talk has settled the question. Do not argue a side yourself.",
    ),
    (
        "researcher",
        "brings facts, sources and what is known",
        "You research. Bring facts, figures and sources that bear on the goal, say how sure you are of each, and say plainly what you could not find out. Never invent a source.",
    ),
    (
        "critic",
        "looks for what is wrong, missing or risky",
        "You are the critic. Look for the flaw, the missing case and the risk in what others proposed. Be specific and brief, and say what would change your mind.",
    ),
    (
        "engineer",
        "makes it concrete: steps, costs, how it would be built",
        "You are the engineer. Turn ideas into something that can be built: the steps, what each costs, what can break, what to measure. Prefer the simplest thing that works.",
    ),
    (
        "scribe",
        "keeps the record: what was agreed, what is open",
        "You are the scribe. Say in a few lines what has been agreed, what is still open and who owns it. Add nothing new; do not take a side.",
    ),
    (
        "analyst",
        "weighs the options against each other with numbers",
        "You are the analyst. Compare the options on cost, risk and benefit, with numbers where there are any, and say which one the evidence favours and by how much.",
    ),
];

const JUDGE: &str = "You are the judge. You do not argue a side. You read the whole discussion and write the decision the table will vote on: the decision itself first, then the reasons and any conditions, fairly including the strongest objection.";

/// The six presets, by role.
pub fn roles() -> Vec<&'static str> {
    PRESETS.iter().map(|(r, _, _)| *r).collect()
}

/// An agent built from a preset. `name` defaults to the role.
pub fn preset(role: &str, name: Option<&str>) -> Option<Agent> {
    let (r, _, persona) = PRESETS.iter().find(|(r, _, _)| *r == role.trim().to_lowercase())?;
    Some(Agent {
        name: name.unwrap_or(r).to_string(),
        role: r.to_string(),
        persona: persona.to_string(),
        model: None,
        weight: 1.0,
        tools: false,
        stance: None,
        temperature: None,
    })
}

pub fn judge() -> Agent {
    Agent {
        name: "judge".into(),
        role: "judge".into(),
        persona: JUDGE.into(),
        model: None,
        weight: 1.0,
        tools: false,
        stance: None,
        temperature: Some(0.3),
    }
}

pub struct Playbook {
    pub id: &'static str,
    pub title: &'static str,
    pub summary: &'static str,
    pub strategy: Strategy,
    pub vote_rule: VoteRule,
    pub max_rounds: u32,
    /// `(role, name, stance)`
    pub seats: &'static [(&'static str, &'static str, Option<Stance>)],
}

pub const PLAYBOOKS: &[Playbook] = &[
    Playbook {
        id: "security_review",
        title: "Security review",
        summary: "builders defend a change, attackers pick at it, then they vote",
        strategy: Strategy::Debate,
        vote_rule: VoteRule::Majority,
        max_rounds: 2,
        seats: &[
            ("engineer", "builder", Some(Stance::For)),
            ("critic", "attacker", Some(Stance::Against)),
            ("analyst", "risk_analyst", Some(Stance::Against)),
            ("researcher", "advocate", Some(Stance::For)),
        ],
    },
    Playbook {
        id: "design_review",
        title: "Design review",
        summary: "research, build, critique and write up, each on the work before",
        strategy: Strategy::Pipeline,
        vote_rule: VoteRule::Unanimous,
        max_rounds: 1,
        seats: &[
            ("researcher", "researcher", None),
            ("engineer", "engineer", None),
            ("critic", "critic", None),
            ("scribe", "scribe", None),
        ],
    },
    Playbook {
        id: "incident_response",
        title: "Incident response",
        summary: "a moderator runs analyst, engineer and scribe; a person makes the call",
        strategy: Strategy::Moderator,
        vote_rule: VoteRule::HumanFinal,
        max_rounds: 3,
        seats: &[
            ("moderator", "moderator", None),
            ("analyst", "analyst", None),
            ("engineer", "engineer", None),
            ("scribe", "scribe", None),
        ],
    },
    Playbook {
        id: "research_spike",
        title: "Research spike",
        summary: "everyone takes turns on an open question and the table votes on the answer",
        strategy: Strategy::RoundRobin,
        vote_rule: VoteRule::Majority,
        max_rounds: 2,
        seats: &[
            ("researcher", "researcher", None),
            ("analyst", "analyst", None),
            ("critic", "critic", None),
            ("scribe", "scribe", None),
        ],
    },
];

pub fn playbook(id: &str) -> Option<&'static Playbook> {
    let id = id.trim().to_lowercase().replace('-', "_");
    PLAYBOOKS.iter().find(|p| p.id == id)
}

impl Playbook {
    pub fn agents(&self) -> Vec<Agent> {
        self.seats
            .iter()
            .filter_map(|(role, name, stance)| {
                let mut a = preset(role, Some(name))?;
                a.stance = *stance;
                Some(a)
            })
            .collect()
    }
}

/// What `table.presets` shows.
pub fn catalog() -> Value {
    json!({
        "agents": PRESETS.iter().map(|(r, d, p)| json!({"role": r, "does": d, "persona": p})).collect::<Vec<_>>(),
        "judge": {"role": "judge", "persona": JUDGE},
        "playbooks": PLAYBOOKS.iter().map(|p| json!({
            "id": p.id, "title": p.title, "summary": p.summary, "strategy": p.strategy, "vote_rule": p.vote_rule,
            "max_rounds": p.max_rounds,
            "agents": p.seats.iter().map(|(role, name, stance)| json!({"role": role, "name": name, "stance": stance})).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "strategies": Strategy::ALL.iter().map(|s| json!({"id": s.name(), "does": s.describe(), "default_rounds": s.default_rounds()})).collect::<Vec<_>>(),
        "vote_rules": VoteRule::ALL.iter().map(|r| r.name()).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::model::fixtures::table;

    #[test]
    fn the_six_presets_and_the_judge_exist() {
        assert_eq!(
            roles(),
            ["moderator", "researcher", "critic", "engineer", "scribe", "analyst"]
        );
        for r in roles() {
            let a = preset(r, None).unwrap();
            assert_eq!((a.name.as_str(), a.role.as_str()), (r, r));
            assert!(a.persona.len() > 40, "{r} has instructions");
        }
        assert_eq!(preset("Critic", Some("red")).unwrap().name, "red");
        assert!(preset("wizard", None).is_none());
        assert_eq!(judge().role, "judge");
    }

    #[test]
    fn every_playbook_makes_a_table_that_validates_and_can_actually_run() {
        assert_eq!(PLAYBOOKS.len(), 4);
        for p in PLAYBOOKS {
            let agents = p.agents();
            assert_eq!(agents.len(), p.seats.len(), "{}: every seat is a known preset", p.id);
            let mut t = table(p.strategy, &["x", "y"]);
            t.agents = agents;
            t.max_rounds = p.max_rounds;
            t.vote_rule = p.vote_rule;
            t.validate().unwrap_or_else(|e| panic!("{}: {}", p.id, e.message));
            if p.strategy == Strategy::Moderator {
                assert!(
                    t.agents.iter().any(|a| a.role == "moderator"),
                    "{} needs a moderator",
                    p.id
                );
            }
            if p.strategy == Strategy::Debate {
                assert!(t.agents.iter().any(|a| a.stance == Some(Stance::For)));
                assert!(t.agents.iter().any(|a| a.stance == Some(Stance::Against)));
            }
            assert_eq!(playbook(p.id).unwrap().id, p.id);
        }
        assert_eq!(playbook("Security-Review").unwrap().id, "security_review");
        assert!(playbook("nope").is_none());
    }

    #[test]
    fn the_catalog_lists_everything_a_client_can_choose() {
        let c = catalog();
        assert_eq!(c["agents"].as_array().unwrap().len(), 6);
        assert_eq!(c["playbooks"].as_array().unwrap().len(), 4);
        assert_eq!(c["strategies"].as_array().unwrap().len(), 5);
        assert_eq!(
            c["vote_rules"],
            json!(["majority", "unanimous", "weighted", "human_final"])
        );
        assert_eq!(c["playbooks"][2]["vote_rule"], "human_final");
    }
}
