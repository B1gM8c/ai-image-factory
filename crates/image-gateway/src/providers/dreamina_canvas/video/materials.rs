use super::*;
use tokio::time::Instant;

pub(super) const UPLOAD_LIMIT: Duration = Duration::from_secs(120);
const VERIFY_LIMIT: Duration = Duration::from_secs(15);

pub(super) struct Reference<'a> {
    pub path: &'a Path,
    pub id: Uuid,
    pub kind: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Uploaded {
    resource_id: Uuid,
    source_project_id: Option<Uuid>,
    media_type: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Material {
    resource_id: Uuid,
    source_project_id: Uuid,
    #[serde(rename = "type")]
    media_type: String,
    status: String,
    source: String,
}

fn complete_receipt(receipt: &ProcessCompletion) -> bool {
    !receipt.stdout.is_truncated() && !receipt.stderr.is_truncated()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UploadEnvelope {
    schema_version: String,
    ok: bool,
}

enum UploadObservation {
    Confirmed,
    Ambiguous(&'static str),
    Rejected(&'static str),
}

fn classify_upload(
    result: Result<ProcessCompletion, ProcessError>,
    project: Uuid,
    reference: &Reference<'_>,
) -> UploadObservation {
    use UploadObservation::*;

    let receipt = match result {
        Ok(receipt) => receipt,
        Err(ProcessError::TimedOut {
            cleanup_error: None,
            ..
        }) => return Ambiguous("upload_timeout"),
        Err(
            ProcessError::TimedOut {
                cleanup_error: Some(_),
                ..
            }
            | ProcessError::ResidualProcessGroup { .. },
        ) => return Rejected("upload_cleanup_failed"),
        Err(_) => return Rejected("upload_process_failed"),
    };
    match receipt.status.code() {
        Some(0) => {}
        Some(11) => return Rejected("upload_auth_required"),
        Some(12) => return Rejected("upload_permission_denied"),
        Some(13) => return Rejected("upload_cli_upgrade_required"),
        Some(21) => return Ambiguous("upload_transport_failed"),
        Some(_) => return Rejected("upload_cli_rejected"),
        None => return Ambiguous("upload_process_interrupted"),
    }
    if receipt.stdout.is_truncated() {
        return Ambiguous("upload_receipt_truncated");
    }
    // First parse the envelope, then verify any explicit binding before accepting it.
    // Do not use a lookup to override a successful reply with contradictory fields.
    let Ok(envelope) = serde_json::from_slice::<UploadEnvelope>(receipt.stdout.bytes()) else {
        return Ambiguous("upload_receipt_unreadable");
    };
    if envelope.schema_version != "2" {
        return Ambiguous("upload_receipt_version");
    }
    if !envelope.ok {
        return Rejected("upload_cli_rejected");
    }
    let Some(upload) = response::<Uploaded>(receipt.stdout.bytes()) else {
        return Rejected("upload_receipt_invalid_binding");
    };
    if upload.resource_id != reference.id
        || upload.source_project_id.is_some_and(|p| p != project)
        || !upload.media_type.eq_ignore_ascii_case(reference.kind)
    {
        return Rejected("upload_binding_mismatch");
    }
    if receipt.stderr.is_truncated() {
        return Ambiguous("upload_receipt_truncated");
    }
    Confirmed
}

pub(super) async fn register_material(
    config: &CanvasCliConfig,
    workspace: &WorkingDirectory,
    reference: Reference<'_>,
    deadline: Instant,
    upload_limit: Duration,
) -> Result<(), &'static str> {
    let cleanup = cleanup_reserve(config);
    let remaining = deadline.saturating_duration_since(Instant::now());
    let submit_reserve = command_window(config, remaining) + cleanup + Duration::from_secs(2);
    let upload_window = remaining.saturating_sub(submit_reserve + cleanup);
    let lookup_reserve = (upload_window / 3).min(VERIFY_LIMIT + cleanup);
    let upload_timeout = (upload_window - lookup_reserve).min(upload_limit);
    if upload_timeout.is_zero() {
        return Err("upload_budget_exhausted");
    }

    let project = config.project_id;
    let mut args = config.arguments();
    args.extend([
        "resource".into(),
        "upload".into(),
        format!("--project-id={project}"),
        format!("--resource-id={}", reference.id),
        format!("--type={}", reference.kind),
        format!(
            "--file={}",
            reference.path.to_str().ok_or("upload_path_invalid")?
        ),
    ]);
    let receipt = config
        .execute_cli(workspace.clone(), args, upload_timeout)
        .await;
    let reason = match classify_upload(receipt, project, &reference) {
        UploadObservation::Confirmed => return Ok(()),
        UploadObservation::Rejected(reason) => return Err(reason),
        UploadObservation::Ambiguous(reason) => reason,
    };

    let lookup_timeout = deadline
        .saturating_duration_since(Instant::now())
        .saturating_sub(submit_reserve + cleanup)
        .min(VERIFY_LIMIT);
    if lookup_timeout.is_zero() {
        return Err(reason);
    }
    tracing::info!(
        stage = "reference_upload",
        reason,
        "Checking original Canvas video material"
    );

    let mut args = config.arguments();
    args.extend([
        "resource".into(),
        "get".into(),
        format!("--project-id={project}"),
        format!("--resource-id={}", reference.id),
    ]);
    let receipt = config
        .execute_cli(workspace.clone(), args, lookup_timeout)
        .await
        .map_err(|_| "resource_lookup_process_failed")?;
    if !receipt.status.success() || !complete_receipt(&receipt) {
        return Err("resource_lookup_receipt_failed");
    }
    let material = response::<Material>(receipt.stdout.bytes()).ok_or("resource_lookup_unbound")?;
    if material.resource_id != reference.id
        || material.source_project_id != project
        || !material.media_type.eq_ignore_ascii_case(reference.kind)
    {
        return Err("resource_lookup_binding_mismatch");
    }
    if material.source != "uploaded" {
        return Err("resource_lookup_not_uploaded");
    }
    if material.status != "success" {
        return Err("resource_lookup_not_ready");
    }
    tracing::info!(
        stage = "reference_upload",
        reason,
        "Verified original Canvas video material"
    );
    Ok(())
}

// A CLI wall timeout can default to the entire provider budget. Reserve only
// a slice for auth or submit so a registration can still make progress.
pub(super) fn command_window(config: &CanvasCliConfig, remaining: Duration) -> Duration {
    (remaining / 3)
        .min(config.wall_timeout)
        .min(Duration::from_secs(60))
}

pub(super) fn cleanup_reserve(config: &CanvasCliConfig) -> Duration {
    // Runtime may wait twice for termination and once to reap after KILL.
    config.termination_grace * 2 + Duration::from_secs(1)
}

pub(super) fn registration_failure(
    reason: &'static str,
    reference_index: Option<usize>,
) -> ProviderFailure {
    tracing::warn!(
        stage = "reference_upload",
        reason,
        reference_index,
        "Canvas video input registration failed"
    );
    rejected("canvas_material_upload_failed")
}

#[cfg(test)]
mod tests;
