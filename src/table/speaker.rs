//! The hub's own speaker: what a table's agents say, they say through the hub. A plain turn is an ordinary chat request
//! run through `trace::capture::run_traced`, so it has a trace (tokens, probabilities, reasoning) filed under
//! `job = <table id>`. A turn of an agent with `tools` runs through Misty instead, with read-only tools and no
//! approvals: whatever Misty's policy would ask the owner about is refused.

use futures::future::BoxFuture;
use serde_json::{json, Value};

use super::engine::{Call, Speaker, Spoken};
use crate::engine::Fail;
use crate::hub::Hub;
use crate::misty::agent::{self, Approvals, Ctx, Req};
use crate::misty::roster::Role;
use crate::misty::toolbox::Class;
use crate::misty::Misty;
use crate::trace::capture::{run_traced, split_think};
use crate::trace::Scope;

pub struct HubSpeaker {
    pub hub: Hub,
}

impl Speaker for HubSpeaker {
    fn speak(&self, call: Call) -> BoxFuture<'_, Result<Spoken, Fail>> {
        Box::pin(async move {
            if call.agent.tools {
                tools_turn(&self.hub, call).await
            } else {
                plain_turn(&self.hub, call).await
            }
        })
    }
}

/// The model a call is asked of: the agent's, else the table's, else the one model that is loaded.
fn model_of(hub: &Hub, c: &Call) -> Result<String, Fail> {
    let named = |m: &Option<String>| {
        m.as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(str::to_string)
    };
    if let Some(m) = named(&c.agent.model).or_else(|| named(&c.model)) {
        return Ok(m);
    }
    let loaded = hub.engine.loaded();
    match loaded.as_slice() {
        [one] => Ok(one.model.clone()),
        [] => Err(Fail::invalid(
            "no model: name one for the table (model) or for the agent, or load one",
        )),
        _ => Err(Fail::invalid(
            "several models are loaded: name the table's model (model) so the agents know which to ask",
        )),
    }
}

pub fn request_body(model: &str, c: &Call) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "system", "content": c.system}, {"role": "user", "content": c.user}],
        "max_tokens": c.max_tokens,
        "temperature": c.agent.temperature.unwrap_or(0.7),
    })
}

async fn plain_turn(hub: &Hub, c: Call) -> Result<Spoken, Fail> {
    let model = model_of(hub, &c)?;
    let meta = json!({"source": "table", "table": c.table, "agent": c.agent.name, "role": c.agent.role,
                      "kind": c.kind, "round": c.round});
    let scope = Scope::new(Some(&c.table), None);
    let (trace, v) = run_traced(hub, request_body(&model, &c), None, meta, &scope).await?;
    let msg = &v["choices"][0]["message"];
    let content = msg["content"].as_str().unwrap_or("");
    let (inline, text) = split_think(content);
    let reasoning = msg["reasoning_content"]
        .as_str()
        .filter(|r| !r.is_empty())
        .map(str::to_string)
        .unwrap_or(inline);
    Ok(Spoken {
        text,
        reasoning,
        tokens: v["usage"]["completion_tokens"].as_u64().unwrap_or(0),
        prompt_tokens: v["usage"]["prompt_tokens"].as_u64().unwrap_or(0),
        model: v["model"].as_str().map(str::to_string).or(Some(model)),
        trace: Some(trace),
        run: None,
    })
}

/// What Misty is asked for an agent with tools: its tools are `read` class only, an approval is refused, and `model`
/// names a brain role (`fast`, `main`, `deep`; default `main`).
pub fn tools_request(c: &Call) -> Result<Req, Fail> {
    let role = match c.agent.model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        None => Role::Main,
        Some(r) => Role::parse(r).filter(|x| x.is_brain()).ok_or_else(|| {
            Fail::invalid(format!(
                "agent {}: with tools, model is fast, main or deep, not {r:?}",
                c.agent.name
            ))
        })?,
    };
    Ok(Req {
        input: c.user.clone(),
        system: Some(c.system.clone()),
        classes: Some(vec![Class::Read]),
        approvals: Approvals::Deny,
        role: Some(role),
        temperature: c.agent.temperature,
        max_tokens: Some(c.max_tokens),
        ..Default::default()
    })
}

async fn tools_turn(hub: &Hub, c: Call) -> Result<Spoken, Fail> {
    let req = tools_request(&c)?;
    let misty = Misty::get(hub)?;
    misty.warm().await;
    crate::sentinel::attach(&hub.engine.home, &misty);
    let ctx = Ctx {
        hub: hub.clone(),
        misty: misty.clone(),
        llm: misty.llm(hub),
    };
    let run = misty.runs.create();
    // a turn that is dropped (the table was stopped) must not leave its run going
    struct Cancel(std::sync::Arc<crate::misty::runs::Run>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            if !self.0.is_done() {
                self.0.cancel();
                self.0.finish();
            }
        }
    }
    let _guard = Cancel(run.clone());
    let out = agent::run(&ctx, req, run).await;
    if out.status != "done" {
        return Err(Fail::unavailable(format!(
            "{}'s turn ended {}: {}",
            c.agent.name,
            out.status,
            out.error.unwrap_or_default()
        )));
    }
    Ok(Spoken {
        text: out.text,
        reasoning: out.reasoning,
        tokens: out.usage["completion_tokens"].as_u64().unwrap_or(0),
        prompt_tokens: out.usage["prompt_tokens"].as_u64().unwrap_or(0),
        model: out.role.map(|r| r.name().to_string()),
        trace: None,
        run: Some(out.run),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::model::fixtures::agent;

    fn call(a: crate::table::model::Agent, model: Option<&str>) -> Call {
        Call {
            table: "t1".into(),
            agent: a,
            kind: "turn",
            round: 1,
            system: "SYS".into(),
            user: "USER".into(),
            max_tokens: 123,
            model: model.map(str::to_string),
        }
    }

    #[test]
    fn the_request_carries_the_prompt_the_limit_and_the_agents_temperature() {
        let mut a = agent("a", "critic");
        let b = request_body("m", &call(a.clone(), None));
        assert_eq!(b["model"], "m");
        assert_eq!(b["messages"][0], json!({"role": "system", "content": "SYS"}));
        assert_eq!(b["messages"][1], json!({"role": "user", "content": "USER"}));
        assert_eq!(
            (b["max_tokens"].as_u64(), b["temperature"].as_f64()),
            (Some(123), Some(0.7))
        );
        a.temperature = Some(0.2);
        assert_eq!(request_body("m", &call(a, None))["temperature"].as_f64(), Some(0.2));
    }

    #[test]
    fn an_agent_with_tools_gets_read_only_tools_no_approvals_and_a_brain_role() {
        let mut a = agent("r", "researcher");
        a.tools = true;
        let r = tools_request(&call(a.clone(), None)).unwrap();
        assert_eq!(r.classes.as_deref(), Some(&[Class::Read][..]));
        assert_eq!(r.approvals, Approvals::Deny);
        assert_eq!(r.role, Some(Role::Main));
        assert_eq!(
            (r.input.as_str(), r.system.as_deref(), r.max_tokens),
            ("USER", Some("SYS"), Some(123))
        );
        a.model = Some("deep".into());
        assert_eq!(tools_request(&call(a.clone(), None)).unwrap().role, Some(Role::Deep));
        a.model = Some("llama-3".into());
        let e = tools_request(&call(a.clone(), None)).err().unwrap();
        assert!(e.message.contains("fast, main or deep"), "{}", e.message);
        a.model = Some("embed".into());
        assert!(
            tools_request(&call(a, None)).is_err(),
            "only the language-model roles can talk"
        );
    }

    #[tokio::test]
    async fn the_model_is_the_agents_then_the_tables_then_the_one_that_is_loaded() {
        let home = crate::testing::TestDir::new("table-speaker");
        let hub = crate::testing::hub(&home, &["m1", "m2"]);
        let mut a = agent("a", "critic");
        assert!(model_of(&hub, &call(a.clone(), None))
            .unwrap_err()
            .message
            .contains("no model"));
        assert_eq!(model_of(&hub, &call(a.clone(), Some("tm"))).unwrap(), "tm");
        a.model = Some("am".into());
        assert_eq!(model_of(&hub, &call(a.clone(), Some("tm"))).unwrap(), "am");
        a.model = Some("  ".into());
        assert_eq!(
            model_of(&hub, &call(a.clone(), Some("tm"))).unwrap(),
            "tm",
            "a blank name is no name"
        );
        // with no name anywhere, the one model that is loaded; two are one too many to guess between
        a.model = None;
        let first = crate::testing::stand_in("one", 0).await;
        hub.engine.adopt("m1", first.port, "k", Some(first.on_stop()));
        assert_eq!(model_of(&hub, &call(a.clone(), None)).unwrap(), "m1");
        let second = crate::testing::stand_in("two", 0).await;
        hub.engine.adopt("m2", second.port, "k", Some(second.on_stop()));
        assert!(model_of(&hub, &call(a, None))
            .unwrap_err()
            .message
            .contains("several models"));
        hub.engine.unload_all();
        crate::trace::forget_tracer(&home);
    }
}
