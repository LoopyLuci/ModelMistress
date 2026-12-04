//! What a round table is: its agents, its transcript, its votes and the states it moves through.

use serde::{Deserialize, Serialize};

use crate::engine::Fail;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Strategy {
    /// A moderator opens each round, names who speaks next (`NEXT: a, b`) and may end the talk (`DONE`).
    #[default]
    Moderator,
    /// Every agent speaks in turn, for `max_rounds` rounds.
    RoundRobin,
    /// Two sides take turns: opening positions, then rebuttals.
    Debate,
    /// Each agent builds on the one before, once.
    Pipeline,
    /// Every agent answers at the same time from the same transcript, for `max_rounds` rounds.
    FreeForAll,
}

impl Strategy {
    pub const ALL: [Strategy; 5] = [
        Strategy::Moderator,
        Strategy::RoundRobin,
        Strategy::Debate,
        Strategy::Pipeline,
        Strategy::FreeForAll,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Strategy::Moderator => "moderator",
            Strategy::RoundRobin => "round_robin",
            Strategy::Debate => "debate",
            Strategy::Pipeline => "pipeline",
            Strategy::FreeForAll => "free_for_all",
        }
    }

    pub fn parse(s: &str) -> Option<Strategy> {
        let s = s.trim().to_lowercase().replace('-', "_");
        Strategy::ALL.into_iter().find(|x| x.name() == s)
    }

    /// Rounds when the owner names none.
    pub fn default_rounds(self) -> u32 {
        match self {
            Strategy::Moderator => 3,
            Strategy::RoundRobin | Strategy::Debate | Strategy::FreeForAll => 2,
            Strategy::Pipeline => 1,
        }
    }

    pub fn describe(self) -> &'static str {
        match self {
            Strategy::Moderator => "a moderator opens each round, names who speaks and may end the talk",
            Strategy::RoundRobin => "each agent speaks in turn, round after round",
            Strategy::Debate => "two sides: opening positions, then rebuttals",
            Strategy::Pipeline => "each agent builds on the one before, once",
            Strategy::FreeForAll => "every agent answers at once from the same transcript",
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum VoteRule {
    /// More than half of the approve and reject votes approve (an abstention counts for neither).
    #[default]
    Majority,
    /// Nobody rejects and somebody approves.
    Unanimous,
    /// Like majority, with each agent's weight.
    Weighted,
    /// The agents vote (advice), the owner decides with `table.decide`.
    HumanFinal,
}

impl VoteRule {
    pub const ALL: [VoteRule; 4] = [
        VoteRule::Majority,
        VoteRule::Unanimous,
        VoteRule::Weighted,
        VoteRule::HumanFinal,
    ];

    pub fn name(self) -> &'static str {
        match self {
            VoteRule::Majority => "majority",
            VoteRule::Unanimous => "unanimous",
            VoteRule::Weighted => "weighted",
            VoteRule::HumanFinal => "human_final",
        }
    }

    pub fn parse(s: &str) -> Option<VoteRule> {
        let s = s.trim().to_lowercase().replace('-', "_");
        VoteRule::ALL.into_iter().find(|x| x.name() == s)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Choice {
    Approve,
    Reject,
    Abstain,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stance {
    For,
    Against,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Agent {
    /// How the others and the transcript call it: letters, digits, `-` and `_`.
    pub name: String,
    /// A preset's name (`critic`) or a free label; the moderator strategy looks for `moderator`.
    pub role: String,
    /// The agent's standing instructions.
    #[serde(default)]
    pub persona: String,
    /// The model to ask. For an agent with `tools`, a Misty role (`fast`, `main`, `deep`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Its weight in a `weighted` vote.
    #[serde(default = "one")]
    pub weight: f64,
    /// Run its turns through Misty with read-only tools and no approvals.
    #[serde(default)]
    pub tools: bool,
    /// Its side in a debate (default: alternate, starting with `for`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stance: Option<Stance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
}

fn one() -> f64 {
    1.0
}

#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub n: u32,
    /// `turn`, `human`, `proposal` or `vote`.
    pub kind: String,
    pub agent: String,
    #[serde(default)]
    pub role: String,
    pub round: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reasoning: String,
    pub ts_ms: i64,
    /// Tokens the model generated for it.
    #[serde(default)]
    pub tokens: u64,
    #[serde(default)]
    pub prompt_tokens: u64,
    /// The hub trace of the model call (`trace.get`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace: Option<String>,
    /// The Misty run, for a turn of an agent with tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vote: Option<Choice>,
    /// `injection` (the text tried to give orders), `empty`, `unparsed` (a vote with no `VOTE:` line).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub flags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Verdict {
    /// `approved` or `rejected`.
    pub outcome: String,
    pub rule: VoteRule,
    pub approve: f64,
    pub reject: f64,
    pub abstain: f64,
    /// approve / (approve + reject), 0 when nobody voted either way.
    pub approve_share: f64,
    /// `vote` or `human`.
    pub decided_by: String,
    /// The judge's proposal.
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub ts_ms: i64,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Created,
    Running,
    Voting,
    Concluded,
    Paused,
    Aborted,
    Failed,
    Interrupted,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Created => "created",
            State::Running => "running",
            State::Voting => "voting",
            State::Concluded => "concluded",
            State::Paused => "paused",
            State::Aborted => "aborted",
            State::Failed => "failed",
            State::Interrupted => "interrupted",
        }
    }

    pub fn parse(s: &str) -> Option<State> {
        [
            State::Created,
            State::Running,
            State::Voting,
            State::Concluded,
            State::Paused,
            State::Aborted,
            State::Failed,
            State::Interrupted,
        ]
        .into_iter()
        .find(|x| x.name() == s)
    }

    /// May a table in this state move to `to`?
    pub fn can_move(self, to: State) -> bool {
        use State::*;
        matches!(
            (self, to),
            (Created, Running | Aborted)
                | (Running, Voting | Paused | Aborted | Failed | Interrupted)
                | (Voting, Concluded | Paused | Aborted | Failed | Interrupted)
                | (Paused, Running | Aborted)
                | (Interrupted, Running | Aborted)
                | (Failed, Running | Aborted)
        )
    }

    /// Nothing more happens to it.
    pub fn is_final(self) -> bool {
        matches!(self, State::Concluded | State::Aborted)
    }

    /// `table.run` may start it.
    pub fn runnable(self) -> bool {
        matches!(
            self,
            State::Created | State::Paused | State::Interrupted | State::Failed
        )
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Table {
    pub id: String,
    pub title: String,
    pub goal: String,
    pub strategy: Strategy,
    pub vote_rule: VoteRule,
    pub max_rounds: u32,
    /// Generated tokens after which the talk ends and the judge writes up what there is (0: no limit).
    pub token_budget: u64,
    /// The most one turn may generate.
    pub max_tokens: u32,
    /// The model of every agent that names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub agents: Vec<Agent>,
    pub judge: Agent,
    pub state: State,
    pub round: u32,
    /// Tokens generated so far, and tokens read so far.
    pub tokens: u64,
    pub prompt_tokens: u64,
    pub created_ms: i64,
    pub updated_ms: i64,
    #[serde(default)]
    pub concluded_ms: i64,
    pub entries: Vec<Entry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verdict: Option<Verdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// `decision`: the agents have voted and the table waits for `table.decide`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub awaiting: Option<String>,
    /// Why the talk ended (`rounds`, `moderator`, `budget`, `pipeline`), once it has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playbook: Option<String>,
}

/// A name another agent can be called by in a `NEXT:` line.
pub fn valid_name(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

pub const MAX_AGENTS: usize = 12;
pub const MAX_GOAL: usize = 4000;

impl Table {
    pub fn agent(&self, name: &str) -> Option<&Agent> {
        self.agents
            .iter()
            .find(|a| a.name == name)
            .or_else(|| (self.judge.name == name).then_some(&self.judge))
    }

    /// Checks what `table.create` was given.
    pub fn validate(&self) -> Result<(), Fail> {
        let bad = |m: String| Err(Fail::invalid(m));
        if self.goal.trim().is_empty() {
            return bad("goal is required: what the table should settle".into());
        }
        if self.goal.chars().count() > MAX_GOAL {
            return bad(format!("goal is longer than {MAX_GOAL} characters"));
        }
        if self.agents.len() < 2 || self.agents.len() > MAX_AGENTS {
            return bad(format!(
                "a table needs 2 to {MAX_AGENTS} agents, not {}",
                self.agents.len()
            ));
        }
        let mut seen = std::collections::HashSet::new();
        for a in self.agents.iter().chain(std::iter::once(&self.judge)) {
            if !valid_name(&a.name) {
                return bad(format!("agent name {:?}: use 1 to 32 letters, digits, - or _", a.name));
            }
            if !seen.insert(a.name.to_lowercase()) {
                return bad(format!("two agents are called {}", a.name));
            }
            if !(a.weight.is_finite() && a.weight > 0.0 && a.weight <= 1000.0) {
                return bad(format!("agent {}: weight must be above 0", a.name));
            }
            if a.persona.chars().count() > 8000 {
                return bad(format!("agent {}: persona is longer than 8000 characters", a.name));
            }
        }
        if !(1..=20).contains(&self.max_rounds) {
            return bad("max_rounds is 1 to 20".into());
        }
        if !(16..=8192).contains(&self.max_tokens) {
            return bad("max_tokens is 16 to 8192".into());
        }
        Ok(())
    }

    /// Records a state change. An error says what the table is and where it cannot go.
    pub fn move_to(&mut self, to: State) -> Result<(), Fail> {
        if self.state == to {
            return Ok(());
        }
        if !self.state.can_move(to) {
            return Err(Fail::new(
                409,
                "state",
                format!("a {} table cannot become {}", self.state.name(), to.name()),
            ));
        }
        self.state = to;
        self.updated_ms = crate::sentinel::activity::now_ms();
        Ok(())
    }

    /// Adds an entry, numbering and dating it. Returns its number.
    pub fn push(&mut self, mut e: Entry) -> u32 {
        e.n = self.entries.len() as u32;
        e.ts_ms = crate::sentinel::activity::now_ms();
        self.tokens += e.tokens;
        self.prompt_tokens += e.prompt_tokens;
        self.updated_ms = e.ts_ms;
        if e.round > self.round {
            self.round = e.round;
        }
        let n = e.n;
        self.entries.push(e);
        n
    }

    /// The entries that count as talk (agent turns), not votes or the owner's notes.
    pub fn turns(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| e.kind == "turn")
    }

    pub fn proposal(&self) -> Option<&Entry> {
        self.entries.iter().rev().find(|e| e.kind == "proposal")
    }

    /// A short form for lists.
    pub fn summary(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id, "title": self.title, "goal": self.goal, "state": self.state, "strategy": self.strategy,
            "vote_rule": self.vote_rule, "round": self.round, "max_rounds": self.max_rounds,
            "agents": self.agents.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(),
            "entries": self.entries.len(), "tokens": self.tokens, "created_ms": self.created_ms,
            "updated_ms": self.updated_ms, "outcome": self.verdict.as_ref().map(|v| v.outcome.as_str()),
            "awaiting": self.awaiting, "error": self.error, "playbook": self.playbook,
        })
    }
}

/// Small tables for the tests of this module and of the ones that build on it.
#[cfg(test)]
pub mod fixtures {
    use super::*;

    pub fn agent(name: &str, role: &str) -> Agent {
        Agent {
            name: name.into(),
            role: role.into(),
            persona: String::new(),
            model: None,
            weight: 1.0,
            tools: false,
            stance: None,
            temperature: None,
        }
    }

    pub fn table(strategy: Strategy, names: &[&str]) -> Table {
        Table {
            id: "t1".into(),
            title: "t".into(),
            goal: "decide".into(),
            strategy,
            vote_rule: VoteRule::Majority,
            max_rounds: strategy.default_rounds(),
            token_budget: 0,
            max_tokens: 200,
            model: Some("m".into()),
            agents: names.iter().map(|n| agent(n, n)).collect(),
            judge: agent("judge", "judge"),
            state: State::Created,
            round: 0,
            tokens: 0,
            prompt_tokens: 0,
            created_ms: 0,
            updated_ms: 0,
            concluded_ms: 0,
            entries: vec![],
            verdict: None,
            error: None,
            awaiting: None,
            ended_by: None,
            playbook: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::table;
    use super::*;

    #[test]
    fn the_state_machine_allows_only_the_moves_that_make_sense() {
        use State::*;
        let all = [
            Created,
            Running,
            Voting,
            Concluded,
            Paused,
            Aborted,
            Failed,
            Interrupted,
        ];
        for s in all {
            assert_eq!(State::parse(s.name()), Some(s));
        }
        assert!(Created.can_move(Running) && Running.can_move(Voting) && Voting.can_move(Concluded));
        assert!(Running.can_move(Paused) && Paused.can_move(Running) && Interrupted.can_move(Running));
        assert!(Failed.can_move(Running), "a failed table can be tried again");
        for from in [Concluded, Aborted] {
            assert!(from.is_final());
            assert!(all.iter().all(|to| !from.can_move(*to)), "{from:?} is final");
        }
        assert!(!Created.can_move(Concluded) && !Created.can_move(Voting));
        assert!(!Running.can_move(Created) && !Paused.can_move(Voting));
        assert!(Created.runnable() && Paused.runnable() && Interrupted.runnable() && Failed.runnable());
        assert!(!Running.runnable() && !Voting.runnable() && !Concluded.runnable());
    }

    #[test]
    fn a_table_refuses_a_bad_move_and_says_why() {
        let mut t = table(Strategy::RoundRobin, &["a", "b"]);
        let e = t.move_to(State::Concluded).unwrap_err();
        assert_eq!((e.status, e.code), (409, "state"));
        assert!(e.message.contains("created") && e.message.contains("concluded"));
        t.move_to(State::Running).unwrap();
        t.move_to(State::Running).unwrap();
        assert_eq!(t.state, State::Running);
    }

    #[test]
    fn create_arguments_are_checked() {
        let mut t = table(Strategy::Moderator, &["a", "b"]);
        assert!(t.validate().is_ok());
        t.agents.truncate(1);
        assert!(t.validate().unwrap_err().message.contains("2 to 12"));
        let mut t = table(Strategy::Moderator, &["a", "A"]);
        assert!(
            t.validate().unwrap_err().message.contains("two agents"),
            "names are compared without case"
        );
        t.agents[1].name = "has space".into();
        assert!(t.validate().unwrap_err().message.contains("letters"));
        let mut t = table(Strategy::Moderator, &["a", "b"]);
        t.agents[0].weight = 0.0;
        assert!(t.validate().unwrap_err().message.contains("weight"));
        let mut t = table(Strategy::Moderator, &["a", "b"]);
        t.goal = "  ".into();
        assert!(t.validate().is_err());
        t.goal = "x".repeat(MAX_GOAL + 1);
        assert!(t.validate().unwrap_err().message.contains("longer"));
        let mut t = table(Strategy::Moderator, &["a", "b"]);
        t.judge.name = "a".into();
        assert!(t.validate().is_err(), "the judge's name is taken too");
        t.judge.name = "j".into();
        t.max_rounds = 0;
        assert!(t.validate().is_err());
    }

    #[test]
    fn entries_are_numbered_and_counted() {
        let mut t = table(Strategy::RoundRobin, &["a", "b"]);
        let mk = |k: &str, tokens| Entry {
            kind: k.into(),
            agent: "a".into(),
            round: 2,
            text: "x".into(),
            tokens,
            prompt_tokens: 10,
            ..Default::default()
        };
        assert_eq!(t.push(mk("turn", 5)), 0);
        assert_eq!(t.push(mk("human", 0)), 1);
        assert_eq!((t.tokens, t.prompt_tokens, t.round), (5, 20, 2));
        assert_eq!(t.turns().count(), 1);
        assert!(t.proposal().is_none());
        t.push(mk("proposal", 3));
        assert_eq!(t.proposal().unwrap().n, 2);
    }

    #[test]
    fn names_of_strategies_and_rules_parse_both_ways() {
        for s in Strategy::ALL {
            assert_eq!(Strategy::parse(s.name()), Some(s));
            assert_eq!(serde_json::to_value(s).unwrap(), s.name());
        }
        assert_eq!(Strategy::parse("Round-Robin"), Some(Strategy::RoundRobin));
        assert_eq!(VoteRule::parse("human-final"), Some(VoteRule::HumanFinal));
        for r in VoteRule::ALL {
            assert_eq!(serde_json::to_value(r).unwrap(), r.name());
        }
        assert_eq!(Strategy::parse("nope"), None);
    }
}
