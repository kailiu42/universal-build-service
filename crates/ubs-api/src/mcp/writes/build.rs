use axum::{
    Json,
    body::Body,
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::{Value, json};
use ubs_backend::{BackendErrorKind, BuildControlAction, ItemOutcome, PlannedItem, PlannedTarget};
use uuid::Uuid;

use crate::{
    build::control::{ControlPreview, commands},
    error::ApiError,
    routes::build::command,
    ui::{RebuildRequest, events, prepare_rebuild},
};

use super::{BODY_MAX, Dispatch, Identity, WriteCall, invalid, proxy};

pub(super) async fn execute(
    state: &Dispatch,
    identity: &Identity,
    call: WriteCall<'_>,
    trace_id: Uuid,
) -> Result<Response, ApiError> {
    let uri = call.uri()?;
    if call.op.action == "buildinfo" {
        return proxy(
            state,
            identity,
            Method::POST,
            uri,
            Body::from(call.body.ok_or_else(invalid)?),
            Some("text/plain"),
            None,
            trace_id,
        )
        .await;
    }

    let project = call.param("project")?.parse().map_err(|_| invalid())?;
    let subject = identity.subject.uncached();
    let (action, plan) = if call.op.action == "rebuild_packages" {
        let request: RebuildRequest =
            serde_json::from_str(call.body.as_deref().ok_or_else(invalid)?)
                .map_err(|_| invalid())?;
        let (project_id, query) = prepare_rebuild(&state.app, &subject, project, request).await?;
        let action = BuildControlAction::Rebuild;
        let mut plan = ControlPreview::new(project_id);
        plan.add(commands(&state.app)?, action, &query).await?;
        (action, plan)
    } else {
        let command = command::prepare(&state.app, &subject, project, &uri, uri.query())
            .await?
            .ok_or_else(|| crate::source::invalid("sysrq"))?;
        (command.action(), command.preview(&state.app).await?)
    };

    let targets = receipt_targets(&plan)?;
    let reports = plan.execute(commands(&state.app)?).await;
    if !matches!(action, BuildControlAction::Sysrq(_))
        && reports
            .iter()
            .flatten()
            .any(|outcome| matches!(outcome, ItemOutcome::Applied | ItemOutcome::Accepted))
    {
        events::results_changed(&state.app, call.param("project")?).await;
    }
    let reports: Vec<Vec<_>> = reports
        .into_iter()
        .map(|items| items.into_iter().map(ReportItem::from).collect())
        .collect();
    let status = if call.op.action == "rebuild_packages" {
        StatusCode::ACCEPTED
    } else {
        StatusCode::OK
    };
    Ok((
        status,
        Json(Receipt {
            outcome: "completed",
            targets,
            reports,
            follow_up: matches!(action, BuildControlAction::Restart).then_some(
                "Replacement jobs are scheduled asynchronously. Query ubs_build_read get_project_results for the project and package.",
            ),
        }),
    )
        .into_response())
}

fn receipt_targets(plan: &ControlPreview) -> Result<Value, ApiError> {
    let mut targets = Vec::new();
    let mut item_count = 0;
    for target in plan.plans().iter().flat_map(|plan| plan.targets()) {
        targets.push(match target {
            PlannedTarget::Build { prpa, items, .. } => {
                item_count += items.len();
                let items = items
                    .iter()
                    .map(|item| match item {
                        PlannedItem::Job {
                            package,
                            job_id,
                            attempt,
                            ..
                        } => json!({"package":package,"job_id":job_id,"attempt":attempt}),
                        _ => json!({"package":item.package()}),
                    })
                    .collect::<Vec<_>>();
                json!({
                    "scope":"build", "project":prpa.project(),
                    "repository":prpa.repository(), "arch":prpa.arch(), "items":items,
                })
            }
            PlannedTarget::Publication {
                prp,
                arches,
                packages,
                whole_repository,
                ..
            } => {
                item_count += 1;
                json!({
                    "scope":"publication", "project":prp.project(),
                    "repository":prp.repository(), "arches":arches, "packages":packages,
                    "whole_repository":whole_repository,
                })
            }
            _ => return Err(ApiError::internal("unsupported build target")),
        });
    }
    // Reserve enough space for the longest item outcomes, target grouping, and envelope.
    // Reject oversized selections before execution so the receipt stays bounded.
    let target_bytes = serde_json::to_vec(&targets)
        .map_err(ApiError::internal)?
        .len();
    if target_bytes + 64 * item_count + 3 * targets.len() + 1024 > BODY_MAX {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "build_selection_too_large",
            "Select fewer build targets or packages",
        ));
    }
    Ok(Value::Array(targets))
}

#[derive(Serialize)]
struct Receipt {
    outcome: &'static str,
    targets: Value,
    /// Outcome arrays correspond to targets and their items in order; a publication has one outcome.
    reports: Vec<Vec<ReportItem>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    follow_up: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
enum ReportItem {
    Applied,
    Accepted,
    Stale,
    Failed { code: &'static str },
}

impl From<ItemOutcome> for ReportItem {
    fn from(outcome: ItemOutcome) -> Self {
        match outcome {
            ItemOutcome::Applied => Self::Applied,
            ItemOutcome::Accepted => Self::Accepted,
            ItemOutcome::Stale => Self::Stale,
            ItemOutcome::Failed(kind) => Self::Failed {
                code: match kind {
                    BackendErrorKind::InvalidInput => "invalid_input",
                    BackendErrorKind::NotFound => "not_found",
                    BackendErrorKind::PayloadTooLarge => "request_too_large",
                    BackendErrorKind::PreconditionFailed { .. } => "precondition_failed",
                    BackendErrorKind::RangeNotSatisfiable { .. } => "range_not_satisfiable",
                    BackendErrorKind::Unavailable => "build_service_unavailable",
                    _ => "internal_error",
                },
            },
            _ => Self::Failed {
                code: "internal_error",
            },
        }
    }
}
