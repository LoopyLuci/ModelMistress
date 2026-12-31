//! `/v1/workflows/...` for the studio. Owner only: the hub does not put these paths on the peer list.
//! Static paths (`templates`, `runs`, `approvals`) are registered beside `/:id`, and matchit prefers them.

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast::error::RecvError;

use crate::engine::Fail;
use crate::hub::{ApiError, Hub};

use super::scheduler::new_schedule;
use super::store::RunEvent;
use super::types::{validate, ValidationIssue, WorkflowGraph};
use super::{DriveOpts, WorkflowError};

pub fn routes() -> Router<Hub> {
    Router::new()
        .route("/v1/workflows/templates", get(list_templates))
        .route("/v1/workflows/templates/:name", get(get_template))
        .route("/v1/workflows/validate", post(validate_route))
        .route("/v1/workflows/import", post(import_route))
        .route("/v1/workflows/runs", get(list_runs).post(start_run))
        .route("/v1/workflows/runs/:run_id/pause", post(pause_run))
        .route("/v1/workflows/runs/:run_id/resume", post(resume_run))
        .route("/v1/workflows/runs/:run_id/cancel", post(cancel_run))
        .route("/v1/workflows/runs/:run_id/checkpoints", get(list_checkpoints))
        .route(
            "/v1/workflows/runs/:run_id/checkpoints/:checkpoint_id",
            get(get_checkpoint),
        )
        .route("/v1/workflows/runs/:run_id/fork", post(fork_run))
        .route("/v1/workflows/runs/:run_id/events", get(list_events))
        .route("/v1/workflows/runs/:run_id/plan", get(plan_route))
        .route("/v1/workflows/runs/:run_id/progress", get(progress_route))
        .route("/v1/workflows/runs/:run_id/audit", get(audit_route))
        .route("/v1/workflows/runs/:run_id/stream", get(stream_run))
        .route("/v1/workflows/runs/:run_id", get(get_run))
        .route("/v1/workflows/approvals", get(list_approvals))
        .route("/v1/workflows/approvals/:id", post(decide_route))
        .route("/v1/workflows/schedules", get(list_schedules).post(create_schedule))
        .route("/v1/workflows/schedules/:id", axum::routing::delete(delete_schedule))
        .route("/v1/workflows/hooks/:id", post(webhook))
        .route("/v1/workflows", get(list_workflows).post(create_workflow))
        .route("/v1/workflows/:id/export", get(export_workflow))
        .route(
            "/v1/workflows/:id",
            get(get_workflow).put(put_workflow).delete(delete_workflow),
        )
}

fn api(err: WorkflowError) -> ApiError {
    let fail = match err {
        WorkflowError::Invalid(message) => Fail::invalid(message),
        WorkflowError::NotFound(message) => Fail::not_found(message),
        WorkflowError::Budget(message) => Fail::new(429, "budget_exceeded", message),
        WorkflowError::Policy(message) => Fail::new(403, "policy", message),
        WorkflowError::Cancelled => Fail::new(409, "cancelled", "cancelled"),
        other => Fail::new(500, "workflow", other.to_string()),
    };
    fail.into()
}

fn invalid_issues(issues: Vec<ValidationIssue>) -> ApiError {
    let mut fail = Fail::invalid("the workflow is not valid");
    fail.fields = json!({"issues": issues});
    fail.into()
}

fn tokens_eq(left: &str, right: &str) -> bool {
    let (left, right) = (left.as_bytes(), right.as_bytes());
    let mut diff = (left.len() ^ right.len()) as u8;
    let n = left.len().max(right.len());
    for i in 0..n {
        let a = left.get(i).copied().unwrap_or(0);
        let b = right.get(i).copied().unwrap_or(0);
        diff |= a ^ b;
    }
    diff == 0
}

async fn list_templates() -> Json<Value> {
    let templates: Vec<Value> = super::catalog()
        .iter()
        .map(|info| json!({"name": info.name, "title": info.title, "summary": info.summary}))
        .collect();
    Json(json!({"templates": templates}))
}

async fn get_template(Path(name): Path<String>) -> Result<Json<Value>, ApiError> {
    let graph = super::by_name(&name).ok_or_else(|| Fail::not_found(format!("no template {name}")))?;
    Ok(Json(json!({"template": name, "workflow": graph})))
}

async fn validate_route(Json(graph): Json<WorkflowGraph>) -> Result<Json<Value>, ApiError> {
    let issues = validate(&graph);
    if issues.is_empty() {
        Ok(Json(json!({"ok": true, "issues": []})))
    } else {
        Err(invalid_issues(issues))
    }
}

#[derive(Deserialize)]
struct ImportBody {
    text: String,
    format: Option<String>,
}

async fn import_route(State(hub): State<Hub>, Json(body): Json<ImportBody>) -> Result<Json<Value>, ApiError> {
    let graph = match body.format.as_deref() {
        Some("json") => WorkflowGraph::from_json(&body.text).map_err(api)?,
        Some("yaml" | "yml") => WorkflowGraph::from_yaml(&body.text).map_err(api)?,
        _ => WorkflowGraph::from_any(&body.text).map_err(api)?,
    };
    let issues = validate(&graph);
    if !issues.is_empty() {
        return Err(invalid_issues(issues));
    }
    hub.workflows.upsert_workflow(&graph).map_err(api)?;
    Ok(Json(json!({"workflow": graph})))
}

async fn list_workflows(State(hub): State<Hub>) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({"workflows": hub.workflows.list_workflows().map_err(api)?})))
}

async fn create_workflow(State(hub): State<Hub>, Json(graph): Json<WorkflowGraph>) -> Result<Json<Value>, ApiError> {
    save(&hub, graph).await
}

async fn put_workflow(
    State(hub): State<Hub>,
    Path(id): Path<String>,
    Json(mut graph): Json<WorkflowGraph>,
) -> Result<Json<Value>, ApiError> {
    if graph.id.is_empty() {
        graph.id = id;
    }
    save(&hub, graph).await
}

async fn save(hub: &Hub, graph: WorkflowGraph) -> Result<Json<Value>, ApiError> {
    let issues = validate(&graph);
    if !issues.is_empty() {
        return Err(invalid_issues(issues));
    }
    hub.workflows.upsert_workflow(&graph).map_err(api)?;
    Ok(Json(json!({"workflow": graph})))
}

async fn get_workflow(State(hub): State<Hub>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let graph = hub
        .workflows
        .get_workflow(&id)
        .map_err(api)?
        .ok_or_else(|| Fail::not_found(format!("no workflow {id}")))?;
    Ok(Json(json!({"workflow": graph})))
}

async fn delete_workflow(State(hub): State<Hub>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    let deleted = hub.workflows.delete_workflow(&id).map_err(api)?;
    if !deleted {
        return Err(Fail::not_found(format!("no workflow {id}")).into());
    }
    Ok(Json(json!({"deleted": true})))
}

#[derive(Deserialize)]
struct ExportQuery {
    format: Option<String>,
}

async fn export_workflow(
    State(hub): State<Hub>,
    Path(id): Path<String>,
    Query(q): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    let graph = hub
        .workflows
        .get_workflow(&id)
        .map_err(api)?
        .ok_or_else(|| Fail::not_found(format!("no workflow {id}")))?;
    let yaml = matches!(q.format.as_deref(), Some("yaml" | "yml"));
    let (content_type, body) = if yaml {
        ("application/yaml", graph.to_yaml().map_err(api)?)
    } else {
        ("application/json", graph.to_json().map_err(api)?)
    };
    Ok((StatusCode::OK, [(header::CONTENT_TYPE, content_type)], body).into_response())
}

#[derive(Deserialize)]
struct StartBody {
    workflow_id: Option<String>,
    graph: Option<WorkflowGraph>,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    wait: bool,
}

async fn start_run(State(hub): State<Hub>, Json(body): Json<StartBody>) -> Result<Json<Value>, ApiError> {
    let graph = if let Some(graph) = body.graph {
        graph
    } else {
        let id = body.workflow_id.unwrap_or_default();
        hub.workflows
            .get_workflow(&id)
            .map_err(api)?
            .ok_or_else(|| Fail::not_found(format!("no workflow {id}")))?
    };
    let run = hub.workflows.create_run(&graph, body.input).map_err(api)?;
    if body.wait {
        let done = hub.workflows.drive(&run.id, DriveOpts::default()).await.map_err(api)?;
        return Ok(Json(json!({"run": done})));
    }
    hub.workflows.start_spawned(&run.id);
    Ok(Json(json!({"run": run})))
}

async fn list_runs(State(hub): State<Hub>) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({"runs": hub.workflows.list_runs(200).map_err(api)?})))
}

async fn get_run(State(hub): State<Hub>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    let run = require_run(&hub, &run_id)?;
    Ok(Json(json!({"run": run})))
}

async fn pause_run(State(hub): State<Hub>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({"run": hub.workflows.request_pause(&run_id).map_err(api)?})))
}

async fn resume_run(State(hub): State<Hub>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({"run": hub.workflows.resume(&run_id).await.map_err(api)?})))
}

async fn cancel_run(State(hub): State<Hub>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        json!({"run": hub.workflows.request_cancel(&run_id).map_err(api)?}),
    ))
}

async fn list_checkpoints(State(hub): State<Hub>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    let _ = require_run(&hub, &run_id)?;
    Ok(Json(
        json!({"checkpoints": hub.workflows.list_checkpoints(&run_id).map_err(api)?}),
    ))
}

async fn get_checkpoint(
    State(hub): State<Hub>,
    Path((_, checkpoint_id)): Path<(String, String)>,
) -> Result<Json<Value>, ApiError> {
    let checkpoint = hub
        .workflows
        .get_checkpoint(&checkpoint_id)
        .map_err(api)?
        .ok_or_else(|| Fail::not_found(format!("no checkpoint {checkpoint_id}")))?;
    Ok(Json(json!({"checkpoint": checkpoint})))
}

#[derive(Deserialize)]
struct ForkBody {
    checkpoint_id: String,
    state_override: Option<Value>,
    #[serde(default)]
    wait: bool,
}

async fn fork_run(State(hub): State<Hub>, Json(body): Json<ForkBody>) -> Result<Json<Value>, ApiError> {
    let run = hub
        .workflows
        .fork(&body.checkpoint_id, body.state_override)
        .map_err(api)?;
    if body.wait {
        let done = hub.workflows.drive(&run.id, DriveOpts::default()).await.map_err(api)?;
        return Ok(Json(json!({"run": done})));
    }
    hub.workflows.start_spawned(&run.id);
    Ok(Json(json!({"run": run})))
}

#[derive(Deserialize)]
struct AfterQuery {
    after: Option<i64>,
}

async fn list_events(
    State(hub): State<Hub>,
    Path(run_id): Path<String>,
    Query(q): Query<AfterQuery>,
) -> Result<Json<Value>, ApiError> {
    let _ = require_run(&hub, &run_id)?;
    let events = hub.workflows.events_after(&run_id, q.after.unwrap_or(0)).map_err(api)?;
    Ok(Json(json!({"events": events})))
}

async fn plan_route(State(hub): State<Hub>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    let _ = require_run(&hub, &run_id)?;
    Ok(Json(
        json!({"markdown": hub.workflows.plan_markdown(&run_id).map_err(api)?}),
    ))
}

async fn progress_route(State(hub): State<Hub>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    let _ = require_run(&hub, &run_id)?;
    Ok(Json(
        json!({"markdown": hub.workflows.progress_markdown(&run_id).map_err(api)?}),
    ))
}

async fn audit_route(State(hub): State<Hub>, Path(run_id): Path<String>) -> Result<Json<Value>, ApiError> {
    let _ = require_run(&hub, &run_id)?;
    Ok(Json(json!({"audit": hub.workflows.list_audit(&run_id).map_err(api)?})))
}

async fn stream_run(
    State(hub): State<Hub>,
    Path(run_id): Path<String>,
    Query(q): Query<AfterQuery>,
) -> Result<Sse<impl futures::Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let _ = require_run(&hub, &run_id)?;
    let after = q.after.unwrap_or(0);
    let history = hub.workflows.events_after(&run_id, after).map_err(api)?;
    let mut rx = hub.workflows.subscribe();
    let stream = async_stream::stream! {
        let mut seen = after;
        for event in history {
            seen = event.id;
            yield Ok(sse_event(&event));
        }
        loop {
            match rx.recv().await {
                Ok(event) if event.run_id == run_id && event.id > seen => {
                    seen = event.id;
                    yield Ok(sse_event(&event));
                }
                Ok(_) => {}
                Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => break,
            }
        }
    };
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}

fn sse_event(event: &RunEvent) -> Event {
    Event::default()
        .event(event.kind.clone())
        .json_data(event)
        .unwrap_or_else(|_| Event::default().comment("unreadable event"))
}

#[derive(Deserialize)]
struct ApprovalQuery {
    status: Option<String>,
}

async fn list_approvals(State(hub): State<Hub>, Query(q): Query<ApprovalQuery>) -> Result<Json<Value>, ApiError> {
    let approvals = hub.workflows.list_approvals(q.status.as_deref()).map_err(api)?;
    Ok(Json(json!({"approvals": approvals})))
}

#[derive(Deserialize)]
struct DecisionBody {
    decision: String,
    #[serde(default)]
    note: String,
}

async fn decide_route(
    State(hub): State<Hub>,
    Path(id): Path<String>,
    Json(body): Json<DecisionBody>,
) -> Result<Json<Value>, ApiError> {
    let approve = match body.decision.as_str() {
        "approve" => true,
        "reject" => false,
        _ => return Err(Fail::invalid("decision must be approve or reject").into()),
    };
    let approval = hub.workflows.record_decision(&id, approve, &body.note).map_err(api)?;
    hub.workflows.start_spawned(&approval.run_id);
    Ok(Json(json!({"approval": approval})))
}

#[derive(Deserialize)]
struct ScheduleBody {
    workflow_id: String,
    kind: String,
    spec: Value,
    #[serde(default)]
    input: Value,
    #[serde(default)]
    token: String,
}

async fn list_schedules(State(hub): State<Hub>) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!({"schedules": hub.workflows.list_schedules().map_err(api)?})))
}

async fn create_schedule(State(hub): State<Hub>, Json(body): Json<ScheduleBody>) -> Result<Json<Value>, ApiError> {
    if hub.workflows.get_workflow(&body.workflow_id).map_err(api)?.is_none() {
        return Err(Fail::not_found(format!("no workflow {}", body.workflow_id)).into());
    }
    let schedule = new_schedule(&body.workflow_id, &body.kind, body.spec, body.input, body.token).map_err(api)?;
    hub.workflows.upsert_schedule(&schedule).map_err(api)?;
    Ok(Json(json!({"schedule": schedule})))
}

async fn delete_schedule(State(hub): State<Hub>, Path(id): Path<String>) -> Result<Json<Value>, ApiError> {
    if !hub.workflows.delete_schedule(&id).map_err(api)? {
        return Err(Fail::not_found(format!("no schedule {id}")).into());
    }
    Ok(Json(json!({"deleted": true})))
}

async fn webhook(
    State(hub): State<Hub>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Result<Json<Value>, ApiError> {
    let schedule = hub
        .workflows
        .inner
        .db
        .get_schedule(&id)
        .map_err(api)?
        .ok_or_else(|| Fail::not_found(format!("no schedule {id}")))?;
    if schedule.kind != "webhook" {
        return Err(Fail::invalid("that schedule is not a webhook").into());
    }
    let given = headers
        .get("x-workflow-token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if schedule.token.is_empty() || !tokens_eq(given, &schedule.token) {
        return Err(Fail::new(403, "policy", "the webhook token does not match").into());
    }
    let graph = hub
        .workflows
        .get_workflow(&schedule.workflow_id)
        .map_err(api)?
        .ok_or_else(|| Fail::not_found("the scheduled workflow is gone"))?;
    let input = match body {
        Some(Json(value)) if value.is_object() => value,
        _ => schedule.input.clone(),
    };
    let run = hub.workflows.create_run(&graph, input).map_err(api)?;
    hub.workflows.start_spawned(&run.id);
    Ok(Json(json!({"run": run})))
}

fn require_run(hub: &Hub, id: &str) -> Result<super::StoredRun, ApiError> {
    hub.workflows
        .get_run(id)
        .map_err(api)?
        .ok_or_else(|| Fail::not_found(format!("no run {id}")).into())
}
