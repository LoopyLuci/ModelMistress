//! Interval, cron-like, and one-shot schedules. Webhooks are stored here and fired by the HTTP hook.
//!
//! The cron subset is five fields: minute, hour, day of month, month, day of week. A field may be
//! `*`, `n`, `a-b`, `a,b`, or `*/n`. The next fire is at most 366 days ahead.

use std::time::Duration;

use chrono::{Datelike, TimeZone, Timelike, Utc};
use serde_json::Value;

use super::store::Schedule;
use super::{now_ms, WorkflowError, WorkflowService};

pub async fn schedule_loop(svc: WorkflowService) {
    let mut tick = tokio::time::interval(Duration::from_millis(500));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        if svc.inner.stop.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        let _ = tick_once(&svc);
    }
}

pub fn tick_once(svc: &WorkflowService) -> Result<usize, WorkflowError> {
    let due = svc.inner.db.due_schedules(now_ms())?;
    let count = due.len();
    for schedule in due {
        fire(svc, &schedule);
    }
    Ok(count)
}

fn fire(svc: &WorkflowService, schedule: &Schedule) {
    let started = (|| {
        let graph = svc
            .inner
            .db
            .get_workflow(&schedule.workflow_id)?
            .ok_or_else(|| WorkflowError::not_found("the scheduled workflow is gone"))?;
        let run = svc.create_run(&graph, schedule.input.clone())?;
        svc.start_spawned(&run.id);
        Ok::<(), WorkflowError>(())
    })();
    if let Err(err) = started {
        tracing::warn!("workflow schedule {} did not start: {err}", schedule.id);
    }
    let (next, enabled) = next_after(schedule, now_ms());
    let _ = svc.inner.db.mark_schedule_fired(&schedule.id, next, enabled);
}

/// Fill `next_fire_ms` for a schedule that was just saved.
pub fn initial_fire(kind: &str, spec: &Value, now: i64) -> Result<(i64, bool), WorkflowError> {
    match kind {
        "interval" => Ok((now.saturating_add(every_ms(spec)?), true)),
        "cron" => {
            let expr = cron_expr(spec)?;
            let next = next_cron(&expr, now)
                .ok_or_else(|| WorkflowError::invalid("that cron expression has no fire in the next 366 days"))?;
            Ok((next, true))
        }
        "once" => {
            let at = spec
                .get("at_ms")
                .and_then(Value::as_i64)
                .ok_or_else(|| WorkflowError::invalid("once needs at_ms"))?;
            Ok((at.max(now), true))
        }
        "webhook" => Ok((0, true)),
        other => Err(WorkflowError::invalid(format!("unknown schedule kind `{other}`"))),
    }
}

fn next_after(schedule: &Schedule, now: i64) -> (i64, bool) {
    match schedule.kind.as_str() {
        "interval" => (now.saturating_add(every_ms(&schedule.spec).unwrap_or(60_000)), true),
        "cron" => {
            let expr = cron_expr(&schedule.spec).unwrap_or_default();
            (next_cron(&expr, now).unwrap_or(0), true)
        }
        _ => (0, false),
    }
}

fn every_ms(spec: &Value) -> Result<i64, WorkflowError> {
    let n = spec
        .get("every_ms")
        .and_then(Value::as_i64)
        .ok_or_else(|| WorkflowError::invalid("interval needs every_ms"))?;
    if n <= 0 {
        return Err(WorkflowError::invalid("every_ms must be positive"));
    }
    Ok(n)
}

fn cron_expr(spec: &Value) -> Result<String, WorkflowError> {
    if let Some(text) = spec.as_str() {
        return Ok(text.to_string());
    }
    spec.get("expr")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| WorkflowError::invalid("cron needs expr"))
}

pub fn cron_matches(expr: &str, ts_ms: i64) -> bool {
    let Some(when) = Utc.timestamp_millis_opt(ts_ms).single() else {
        return false;
    };
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return false;
    }
    let minute = when.minute();
    let hour = when.hour();
    let day = when.day();
    let month = when.month();
    let dow = when.weekday().num_days_from_sunday();
    if !field_matches(fields[0], minute) || !field_matches(fields[1], hour) || !field_matches(fields[3], month) {
        return false;
    }
    let dom_star = fields[2] == "*";
    let dow_star = fields[4] == "*";
    let dom_ok = field_matches(fields[2], day);
    let dow_ok = field_matches(fields[4], dow) || (dow == 0 && field_matches(fields[4], 7));
    if dom_star && dow_star {
        true
    } else if dom_star {
        dow_ok
    } else if dow_star {
        dom_ok
    } else {
        dom_ok || dow_ok
    }
}

fn next_cron(expr: &str, after_ms: i64) -> Option<i64> {
    let start = Utc.timestamp_millis_opt(after_ms).single()?;
    let mut when = start + chrono::Duration::minutes(1);
    when = when.with_second(0)?.with_nanosecond(0)?;
    let limit = 366 * 24 * 60;
    for _ in 0..limit {
        if cron_matches(expr, when.timestamp_millis()) {
            return Some(when.timestamp_millis());
        }
        when += chrono::Duration::minutes(1);
    }
    None
}

fn field_matches(field: &str, value: u32) -> bool {
    if field == "*" {
        return true;
    }
    for part in field.split(',') {
        let part = part.trim();
        if let Some(step) = part.strip_prefix("*/") {
            if let Ok(step) = step.parse::<u32>() {
                if step > 0 && value.is_multiple_of(step) {
                    return true;
                }
            }
            continue;
        }
        if let Some((start, end)) = part.split_once('-') {
            if let (Ok(start), Ok(end)) = (start.parse::<u32>(), end.parse::<u32>()) {
                if value >= start && value <= end {
                    return true;
                }
            }
            continue;
        }
        if part.parse::<u32>().ok() == Some(value) {
            return true;
        }
    }
    false
}

/// A schedule row ready to store. The token is only set for a webhook, and only returned to the caller once.
pub fn new_schedule(
    workflow_id: &str,
    kind: &str,
    spec: Value,
    input: Value,
    token: String,
) -> Result<Schedule, WorkflowError> {
    let now = now_ms();
    let (next, enabled) = initial_fire(kind, &spec, now)?;
    let token = if kind == "webhook" && token.is_empty() {
        uuid::Uuid::new_v4().simple().to_string()
    } else {
        token
    };
    Ok(Schedule {
        id: uuid::Uuid::new_v4().to_string(),
        workflow_id: workflow_id.to_string(),
        kind: kind.to_string(),
        spec,
        enabled,
        next_fire_ms: next,
        last_fire_ms: 0,
        input,
        token,
        created_ms: now,
    })
}
