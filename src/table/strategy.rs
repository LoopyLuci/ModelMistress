//! Who speaks next. A strategy is a pure function of the table: from its transcript it names the next turn (or, for
//! `free_for_all`, the next batch), or says the talk is over. So a table that was stopped, or cut off by the hub
//! stopping, picks up exactly where it was.

use std::collections::HashSet;

use super::model::{Agent, Stance, Strategy, Table};

/// One turn to take: who, in which round, and what to ask of them.
#[derive(Debug, Clone, PartialEq)]
pub struct Turn {
    pub agent: String,
    pub round: u32,
    pub cue: String,
}

/// The next turns. Empty: the talk is over. `parallel`: they answer at the same time from the same transcript.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    pub turns: Vec<Turn>,
    pub parallel: bool,
}

pub fn plan(t: &Table) -> Plan {
    match t.strategy {
        Strategy::RoundRobin => cycle(t, t.agents.iter().collect(), t.max_rounds),
        Strategy::Debate => cycle(t, interleaved(t), t.max_rounds),
        Strategy::Pipeline => cycle(t, t.agents.iter().collect(), 1),
        Strategy::FreeForAll => free_for_all(t),
        Strategy::Moderator => moderated(t),
    }
}

/// The side an agent argues in a debate: the one it was given, else alternating from `for`.
pub fn side(t: &Table, a: &Agent) -> Stance {
    a.stance.unwrap_or_else(|| {
        let i = t.agents.iter().position(|x| x.name == a.name).unwrap_or(0);
        if i % 2 == 0 {
            Stance::For
        } else {
            Stance::Against
        }
    })
}

/// For, against, for, against... (whichever side is longer finishes the list).
fn interleaved(t: &Table) -> Vec<&Agent> {
    let (f, a): (Vec<&Agent>, Vec<&Agent>) = t.agents.iter().partition(|x| side(t, x) == Stance::For);
    let mut out = Vec::with_capacity(f.len() + a.len());
    let (mut fi, mut ai) = (f.into_iter(), a.into_iter());
    loop {
        match (fi.next(), ai.next()) {
            (None, None) => break,
            (x, y) => out.extend(x.into_iter().chain(y)),
        }
    }
    out
}

fn one(agent: &Agent, round: u32, cue: String) -> Plan {
    Plan {
        turns: vec![Turn {
            agent: agent.name.clone(),
            round,
            cue,
        }],
        parallel: false,
    }
}

/// `order` takes its turns in turn, `rounds` times.
fn cycle(t: &Table, order: Vec<&Agent>, rounds: u32) -> Plan {
    let n = order.len() as u32;
    let done = t.turns().count() as u32;
    if n == 0 || done >= rounds * n {
        return Plan::default();
    }
    let (a, round, pos) = (order[(done % n) as usize], done / n + 1, done % n);
    let cue = match t.strategy {
        Strategy::Debate => {
            let s = if side(t, a) == Stance::For { "for" } else { "against" };
            if round == 1 {
                format!("Open the debate: argue {s} the goal as strongly and as honestly as you can.")
            } else {
                format!(
                    "Rebut the strongest point the other side has made so far, and strengthen your case {s} the goal."
                )
            }
        }
        Strategy::Pipeline => {
            if pos == 0 {
                "You go first: start the work on the goal.".to_string()
            } else if pos + 1 == n {
                "You go last: finish and tidy what the others built, and deliver the result.".to_string()
            } else {
                "Build on the contribution just before yours: correct it, extend it, do not repeat it.".to_string()
            }
        }
        _ => {
            if round == 1 {
                "Give your view on the goal.".to_string()
            } else {
                "Respond to what was said, and add what is new; do not repeat yourself.".to_string()
            }
        }
    };
    one(a, round, cue)
}

fn free_for_all(t: &Table) -> Plan {
    let mut round = t.turns().map(|e| e.round).max().unwrap_or(1).max(1);
    let spoken: HashSet<&str> = t
        .turns()
        .filter(|e| e.round == round)
        .map(|e| e.agent.as_str())
        .collect();
    let mut turns: Vec<&Agent> = t.agents.iter().filter(|a| !spoken.contains(a.name.as_str())).collect();
    if turns.is_empty() {
        round += 1;
        if round > t.max_rounds {
            return Plan::default();
        }
        turns = t.agents.iter().collect();
    }
    let cue = if round == 1 {
        "Give your answer to the goal."
    } else {
        "Revise your answer in the light of what the others wrote."
    };
    Plan {
        turns: turns
            .into_iter()
            .map(|a| Turn {
                agent: a.name.clone(),
                round,
                cue: cue.to_string(),
            })
            .collect(),
        parallel: true,
    }
}

/// The agent that moderates: the first with the role `moderator`, else the first agent.
pub fn moderator_of(t: &Table) -> &Agent {
    t.agents.iter().find(|a| a.role == "moderator").unwrap_or(&t.agents[0])
}

fn moderated(t: &Table) -> Plan {
    let m = moderator_of(t);
    let others: Vec<&str> = t
        .agents
        .iter()
        .filter(|a| a.name != m.name)
        .map(|a| a.name.as_str())
        .collect();
    let names: Vec<String> = others.iter().map(|s| s.to_string()).collect();
    let open = |round: u32| {
        let mut cue = format!(
            "Open round {round}: say in two or three sentences what the table must settle now. End with a line `NEXT: name, name` naming who speaks (from: {}), or with the single word DONE on its own line if the goal is settled.",
            others.join(", ")
        );
        if round >= t.max_rounds {
            cue.push_str(" This is the last round.");
        }
        cue
    };
    let turns: Vec<_> = t.turns().collect();
    let Some(i) = turns.iter().rposition(|e| e.agent == m.name) else {
        return one(m, 1, open(1));
    };
    let opening = turns[i];
    if says_done(&opening.text) {
        return Plan::default();
    }
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let mut queue = parse_next(&opening.text, &refs);
    if queue.is_empty() {
        queue = names.clone();
    }
    let spoken: HashSet<&str> = turns[i + 1..].iter().map(|e| e.agent.as_str()).collect();
    if let Some(next) = queue.iter().find(|n| !spoken.contains(n.as_str())) {
        if let Some(a) = t.agents.iter().find(|a| &a.name == next) {
            return one(
                a,
                opening.round,
                format!("The moderator opened round {}. Give your contribution.", opening.round),
            );
        }
    }
    if opening.round >= t.max_rounds {
        return Plan::default();
    }
    one(m, opening.round + 1, open(opening.round + 1))
}

/// The agents named in the last `NEXT:` line of a text, as the table spells them, in the order named, once each.
pub fn parse_next(text: &str, names: &[&str]) -> Vec<String> {
    let Some(line) = text.lines().rev().find_map(|l| {
        let l = l.trim().trim_start_matches(['*', '_', '`', '>', '-', ' ']);
        l.get(..5)
            .filter(|h| h.eq_ignore_ascii_case("next:"))
            .map(|_| l[5..].to_string())
    }) else {
        return vec![];
    };
    let mut out: Vec<String> = vec![];
    for tok in line.split(|c: char| c == ',' || c == ';' || c.is_whitespace() || c == '&') {
        let tok = tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '-' && c != '_');
        if tok.is_empty() {
            continue;
        }
        if let Some(n) = names.iter().find(|n| n.eq_ignore_ascii_case(tok)) {
            if !out.iter().any(|o| o == n) {
                out.push(n.to_string());
            }
        }
    }
    out
}

/// Is there a line that is only the word DONE?
pub fn says_done(text: &str) -> bool {
    text.lines().any(|l| {
        l.trim()
            .trim_matches(|c: char| matches!(c, '*' | '_' | '`' | '.' | '!' | ' '))
            .eq_ignore_ascii_case("done")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::model::fixtures::table;
    use crate::table::model::Entry;

    fn say(t: &mut Table, agent: &str, round: u32, text: &str) {
        t.push(Entry {
            kind: "turn".into(),
            agent: agent.into(),
            round,
            text: text.into(),
            ..Default::default()
        });
    }

    /// Plays the table out, answering every turn with `text(agent)`, and returns who spoke in what order.
    fn play(t: &mut Table, text: impl Fn(&str, u32) -> String) -> Vec<(String, u32)> {
        let mut spoken = vec![];
        for _ in 0..200 {
            let p = plan(t);
            if p.turns.is_empty() {
                return spoken;
            }
            for turn in p.turns {
                let s = text(&turn.agent, turn.round);
                say(t, &turn.agent, turn.round, &s);
                spoken.push((turn.agent, turn.round));
            }
        }
        panic!("the talk never ended");
    }

    fn who(v: &[(String, u32)]) -> String {
        v.iter().map(|(a, r)| format!("{a}{r}")).collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn round_robin_goes_round_for_the_set_number_of_rounds() {
        let mut t = table(Strategy::RoundRobin, &["a", "b", "c"]);
        t.max_rounds = 2;
        assert_eq!(who(&play(&mut t, |_, _| "x".into())), "a1 b1 c1 a2 b2 c2");
        let first = {
            let t = table(Strategy::RoundRobin, &["a", "b"]);
            plan(&t).turns[0].cue.clone()
        };
        assert!(first.contains("Give your view"));
    }

    #[test]
    fn the_owners_notes_and_votes_do_not_use_up_a_turn() {
        let mut t = table(Strategy::RoundRobin, &["a", "b"]);
        t.max_rounds = 1;
        say(&mut t, "a", 1, "x");
        t.push(Entry {
            kind: "human".into(),
            agent: "owner".into(),
            text: "hi".into(),
            ..Default::default()
        });
        assert_eq!(plan(&t).turns[0].agent, "b");
    }

    #[test]
    fn a_pipeline_runs_each_agent_once_and_the_cues_say_where_they_stand() {
        let mut t = table(Strategy::Pipeline, &["a", "b", "c"]);
        t.max_rounds = 5;
        let first = plan(&t).turns[0].cue.clone();
        assert!(first.contains("go first"));
        say(&mut t, "a", 1, "x");
        assert!(plan(&t).turns[0].cue.contains("Build on"));
        say(&mut t, "b", 1, "x");
        assert!(plan(&t).turns[0].cue.contains("go last"));
        say(&mut t, "c", 1, "x");
        assert!(plan(&t).turns.is_empty(), "once, whatever max_rounds says");
    }

    #[test]
    fn a_debate_alternates_the_sides_and_turns_from_opening_to_rebuttal() {
        let mut t = table(Strategy::Debate, &["p1", "p2", "p3", "p4"]);
        // default sides alternate by seat: p1 and p3 for, p2 and p4 against
        t.max_rounds = 2;
        let spoken = play(&mut t, |_, _| "x".into());
        assert_eq!(who(&spoken), "p11 p21 p31 p41 p12 p22 p32 p42");
        let mut t = table(Strategy::Debate, &["p1", "p2", "p3"]);
        t.agents[2].stance = Some(Stance::Against);
        t.max_rounds = 1;
        let order = play(&mut t, |_, _| "x".into());
        assert_eq!(who(&order), "p11 p21 p31", "the longer side finishes the list");
        let t = table(Strategy::Debate, &["p1", "p2"]);
        assert!(plan(&t).turns[0].cue.contains("for the goal"));
        let mut t2 = table(Strategy::Debate, &["p1", "p2"]);
        t2.max_rounds = 2;
        say(&mut t2, "p1", 1, "x");
        say(&mut t2, "p2", 1, "x");
        let c = plan(&t2).turns[0].cue.clone();
        assert!(c.contains("Rebut") && c.contains("for the goal"), "{c}");
    }

    #[test]
    fn free_for_all_asks_everyone_at_once_and_resumes_a_round_that_was_cut_short() {
        let mut t = table(Strategy::FreeForAll, &["a", "b", "c"]);
        t.max_rounds = 2;
        let p = plan(&t);
        assert!(p.parallel);
        assert_eq!(
            p.turns.iter().map(|x| x.agent.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        // only a and b got their answer in before the table stopped: c is still to come, in the same round
        say(&mut t, "a", 1, "x");
        say(&mut t, "b", 1, "x");
        let p = plan(&t);
        assert_eq!(
            (p.turns.len(), p.turns[0].agent.as_str(), p.turns[0].round),
            (1, "c", 1)
        );
        say(&mut t, "c", 1, "x");
        let p = plan(&t);
        assert_eq!((p.turns.len(), p.turns[0].round), (3, 2));
        assert!(p.turns[0].cue.contains("Revise"));
        for x in ["a", "b", "c"] {
            say(&mut t, x, 2, "x");
        }
        assert!(plan(&t).turns.is_empty());
    }

    #[test]
    fn a_moderator_opens_each_round_and_everyone_speaks_when_it_names_nobody() {
        let mut t = table(Strategy::Moderator, &["boss", "a", "b"]);
        t.agents[0].role = "moderator".into();
        t.max_rounds = 2;
        let spoken = play(&mut t, |agent, r| {
            if agent == "boss" {
                format!("round {r}")
            } else {
                "x".into()
            }
        });
        assert_eq!(who(&spoken), "boss1 a1 b1 boss2 a2 b2");
        let t = table(Strategy::Moderator, &["boss", "a", "b"]);
        let c = plan(&t).turns[0].cue.clone();
        assert!(c.contains("NEXT:") && c.contains("a, b") && c.contains("DONE"), "{c}");
        assert!(!c.contains("last round"));
    }

    #[test]
    fn the_moderators_next_line_chooses_the_speakers_and_done_ends_the_talk() {
        let mut t = table(Strategy::Moderator, &["boss", "a", "b", "c"]);
        t.agents[0].role = "moderator".into();
        t.max_rounds = 3;
        let spoken = play(&mut t, |agent, r| match (agent, r) {
            ("boss", 1) => "Open.\nNEXT: C, a".into(),
            ("boss", 2) => "Enough.\nDONE".into(),
            _ => "x".into(),
        });
        assert_eq!(
            who(&spoken),
            "boss1 c1 a1 boss2",
            "named speakers in the order named; nobody after DONE"
        );
        // the moderator that names nobody who sits there gets everybody
        let mut t = table(Strategy::Moderator, &["boss", "a", "b"]);
        t.agents[0].role = "moderator".into();
        t.max_rounds = 1;
        let spoken = play(&mut t, |agent, _| {
            if agent == "boss" {
                "NEXT: nobody, boss".into()
            } else {
                "x".into()
            }
        });
        assert_eq!(who(&spoken), "boss1 a1 b1");
    }

    #[test]
    fn the_moderator_is_the_first_agent_when_nobody_has_the_role_and_the_last_round_is_announced() {
        let mut t = table(Strategy::Moderator, &["x", "y"]);
        t.max_rounds = 1;
        assert_eq!(moderator_of(&t).name, "x");
        assert!(plan(&t).turns[0].cue.contains("last round"));
        t.agents[1].role = "moderator".into();
        assert_eq!(moderator_of(&t).name, "y");
    }

    #[test]
    fn next_and_done_lines_are_read_the_way_models_write_them() {
        let names = ["alice", "bob", "carol"];
        assert_eq!(parse_next("text\nNEXT: Bob, alice", &names), ["bob", "alice"]);
        assert_eq!(parse_next("**NEXT:** @carol and bob.", &names), ["carol", "bob"]);
        assert_eq!(parse_next("NEXT: bob, bob; BOB", &names), ["bob"]);
        assert!(parse_next("next steps: bob", &names).is_empty());
        assert!(parse_next("no such line", &names).is_empty());
        assert_eq!(
            parse_next("NEXT: alice\nlater\nNEXT: carol", &names),
            ["carol"],
            "the last line counts"
        );
        assert!(says_done("fine.\nDONE") && says_done("**Done.**") && says_done("  done  "));
        assert!(!says_done("we are done here") && !says_done("undone") && !says_done(""));
    }
}
