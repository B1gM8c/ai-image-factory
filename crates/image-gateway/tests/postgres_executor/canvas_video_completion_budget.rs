use super::accepted_completion_budget::{
    AcceptedVideo, advance_clock, controlled_clock, immutable_submit_fingerprint,
};
use super::*;
use gpt_image_2_gateway::{
    dreamina_canvas::{CANVAS_ADAPTER_REVISION, CANVAS_PROVIDER_ID},
    executor::{ExecutionProfileProvisioning, provision_dreamina_canvas_video_execution_profile},
    provider_tasks::{
        ProviderArtifactAuthority, ProviderTaskDeadlineStore, ProviderTaskLease,
        ProviderTaskObservation, ProviderTaskObservationOutcome, ProviderTaskObservationSource,
    },
};
use image_provider_dreamina_cli::{encode_submit_command, parse_submit_command};
use image_provider_sdk::{CanonicalCommandPayload, ProviderTaskProgress};

const SUBMIT_TIMEOUT_MS: i64 = 600_000;
const COMPLETION_WINDOW_MS: i64 = 86_400_000;
const MODEL: &str = "seedance2.6flash";
const REFERENCE_SHA256: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

// Use the same canonical bytes and adapter identity as the Canvas codec. The
// executable and OAuth session are unnecessary for exercising the stores.
struct CanvasVideoCommand {
    source_hash: String,
    canonical: Vec<u8>,
}

impl CanonicalCommandPayload for CanvasVideoCommand {
    const SCHEMA_ID: &'static str = DREAMINA_SUBMIT_COMMAND_SCHEMA;
    const ADAPTER_REVISION: &'static str = CANVAS_ADAPTER_REVISION;

    fn source_command_sha256(&self) -> &str {
        &self.source_hash
    }

    fn into_canonical_bytes(self, _output: OutputSlot) -> Vec<u8> {
        self.canonical
    }
}

async fn started_canvas_video(
    pool: &PgPool,
) -> TestResult<(ExecutorSubmissionLease, ProviderTaskClaimScope)> {
    let account_home = tempfile::tempdir().map_err(debug_error)?;
    fs::set_permissions(account_home.path(), fs::Permissions::from_mode(0o700))
        .map_err(debug_error)?;
    let profile = provision_dreamina_canvas_video_execution_profile(
        pool,
        &ExecutionProfileProvisioning {
            profile_key: "completion-canvas-video".into(),
            credential_pool_key: "completion-canvas-pool".into(),
            provider_account_key: "completion-canvas-account".into(),
            credential_ref: "managed.completion-canvas.1".into(),
            credential_revision: 1,
            credential_auth_sha256: DREAMINA_AUTH_SHA256.into(),
            max_concurrency: 1,
        },
        account_home.path(),
    )
    .await
    .map_err(debug_error)?;
    let job_id = Uuid::new_v4();
    let session_id = Uuid::new_v4();
    let command = json!({
        "schema_version": 1, "operation": "multimodal2video", "model_version": MODEL,
        "images": [{"filename":"image-0.png","sha256":REFERENCE_SHA256,"width":1280,"height":720}],
        "videos": [], "audios": [], "prompt": "offline canvas completion fixture",
        "ratio": "16:9", "duration": 5, "video_resolution": "1080p", "poll": 0,
    });
    let command_bytes = serde_json::to_vec(&command).map_err(debug_error)?;
    let canonical =
        encode_submit_command(parse_submit_command(&command_bytes).map_err(debug_error)?);
    let work = seed_generation_lease(
        pool,
        "canvas-video-work-worker",
        GenerationLeaseSeed {
            job_id,
            admission_session_id: session_id,
            owner_token: Uuid::new_v4(),
            api_profile: DREAMINA_VIDEOS_API_PROFILE.into(),
            provider_id: CANVAS_PROVIDER_ID.into(),
            model: MODEL.into(),
            request_id: format!("request-{}", job_id.simple()),
            request_hash: sha256(&command_bytes),
            command_schema: DREAMINA_SUBMIT_COMMAND_SCHEMA.into(),
            command_json: command,
            operation: VIDEO_GENERATION_OPERATION.into(),
            work_kind: "video_single".into(),
            output_count: 1,
            billable_units: 5,
            output_billable_units: 5,
            billing_metric: "video_second".into(),
            billing_unit: "second".into(),
        },
    )
    .await?;
    let now = database_now(pool).await?;
    sqlx::query(
        "INSERT INTO job_input_manifests (job_id,admission_session_id,manifest_schema,manifest_hash,input_count,created_at_ms) \
         VALUES ($1,$2,'dreamina.workflow.inputs.v1',$3,1,$4)",
    )
    .bind(job_id)
    .bind(session_id)
    .bind(REFERENCE_SHA256)
    .bind(now)
    .execute(pool)
    .await
    .map_err(debug_error)?;
    sqlx::query(
        "INSERT INTO job_input_objects (input_id,job_id,admission_session_id,role,input_index,media_type,storage_backend,object_key,sha256_hex,byte_size,created_at_ms) \
         VALUES ($1,$2,$3,'image',0,'image/png','filesystem-input-v1',$4,$5,100,$6)",
    )
    .bind(Uuid::new_v4())
    .bind(job_id)
    .bind(session_id)
    .bind(format!("offline/{job_id}/image-0"))
    .bind(REFERENCE_SHA256)
    .bind(now)
    .execute(pool)
    .await
    .map_err(debug_error)?;
    seed_v4_customer_quote_with_basis(
        pool,
        &work,
        V4CustomerQuoteIdentity {
            provider_model_id: MODEL,
            public_model_id: MODEL,
            dimensions: json!({
                "duration": "5", "ratio": "16:9", "resolution": "1080p", "processing_mode": "synchronous",
                "workflow": "multimodal2video", "input_image_count": "1", "input_video_count": "0",
                "input_audio_count": "0",
            }),
            ..V4CustomerQuoteIdentity::dreamina_video()
        },
        V4CustomerQuoteBasis {
            metric: "video_requested_second",
            unit: "second",
            unit_size: 1,
            unit_price_micros: 3,
            quantity_source: "request_derived",
            confidence: "exact",
            max_quantity: 5,
            max_amount_micros: 15,
        },
    )
    .await?;
    let executor = PostgresExecutorSubmissionStore::new(pool.clone());
    executor
        .prepare_and_handoff(&work, profile.execution_profile_id)
        .await
        .map_err(debug_error)?;
    seed_terminal_quota(pool, &work).await?;
    let lease = executor
        .claim_prepared(
            &ExecutorClaimScope {
                provider_id: CANVAS_PROVIDER_ID.into(),
                execution_profile_id: profile.execution_profile_id,
                command_schema: DREAMINA_SUBMIT_COMMAND_SCHEMA.into(),
                adapter_revision: CANVAS_ADAPTER_REVISION.into(),
            },
            "canvas-video-executor",
            60_000,
        )
        .await
        .map_err(debug_error)?
        .ok_or("Canvas video executor lease missing")?;
    executor.start(&lease).await.map_err(debug_error)?;
    let command = SingleOutputCommand::new(
        OutputSlot::new(0, 1).map_err(debug_error)?,
        CanvasVideoCommand {
            source_hash: lease.command_hash.clone(),
            canonical,
        },
    )
    .map_err(debug_error)?;
    let tasks = PostgresProviderTaskStore::new(pool.clone());
    let reservation = RemoteTaskSubmitReservation::new(
        &lease,
        format!("canvas-video-completion-{}", lease.submission_id.simple()),
        command.output(),
        command.identity(),
        SUBMIT_TIMEOUT_MS,
    );
    tasks
        .reserve_submit(&reservation)
        .await
        .map_err(debug_error)?;
    tasks
        .start_submit(&reservation)
        .await
        .map_err(debug_error)?;
    Ok((
        lease,
        ProviderTaskClaimScope {
            provider_id: CANVAS_PROVIDER_ID.into(),
            provider_account_id: profile.provider_account_id,
            execution_profile_id: profile.execution_profile_id,
        },
    ))
}

pub(super) async fn accepted_canvas_video(
    pool: &PgPool,
) -> TestResult<(AcceptedVideo, ProviderTaskClaimScope)> {
    let (lease, scope) = started_canvas_video(pool).await?;
    let tasks = PostgresProviderTaskStore::new(pool.clone());
    let intent = tasks
        .load_submit_intent(lease.submission_id)
        .await
        .map_err(debug_error)?
        .ok_or("Canvas submit intent missing")?;
    let remote_operation_id = format!("{}:{}", Uuid::new_v4(), lease.submission_id);
    tasks
        .record_submit_receipt(&RemoteTaskSubmitReceipt {
            submission_id: lease.submission_id,
            executor_execution_id: lease.executor_execution_id,
            executor_owner: lease.executor_owner.clone(),
            executor_lease_epoch: lease.executor_lease_epoch,
            remote_operation_id: remote_operation_id.clone(),
            provider_request_id: None,
            event_identity: "canvas-video-completion-receipt".into(),
            execution_binding_sha256: intent.execution_binding_sha256.clone(),
        })
        .await
        .map_err(debug_error)?;
    tasks
        .attach(&RemoteTaskAttach {
            submission_id: lease.submission_id,
            executor_execution_id: lease.executor_execution_id,
            executor_owner: lease.executor_owner,
            executor_lease_epoch: lease.executor_lease_epoch,
            remote_operation_id: remote_operation_id.clone(),
            provider_request_id: None,
            event_identity: "canvas-video-completion-attach".into(),
            execution_binding_sha256: intent.execution_binding_sha256,
            poll_after_ms: 5_000,
            recovery_fence: None,
        })
        .await
        .map_err(debug_error)?;
    let (original_deadline_at_ms, accepted_at_ms) = sqlx::query_as(
        "SELECT provider_deadline_at_ms, created_at_ms FROM provider_remote_tasks WHERE submission_id=$1",
    )
    .bind(lease.submission_id)
    .fetch_one(pool)
    .await
    .map_err(debug_error)?;
    Ok((
        AcceptedVideo {
            job_id: lease.job_id,
            submission_id: lease.submission_id,
            remote_operation_id,
            original_deadline_at_ms,
            accepted_at_ms,
        },
        scope,
    ))
}

#[tokio::test]
async fn canvas_video_upload_failure_proves_only_a_fully_released_original() -> TestResult {
    use gpt_image_2_gateway::{
        ProviderSubmitFailureKind, RemoteTaskSubmitFailure, settlement::VideoResultStatus,
    };
    let Some(database) = TestDatabase::new().await? else {
        return Ok(());
    };
    let result = async {
        let pool = &database.pool;
        let (lease, _) = started_canvas_video(pool).await?;
        let tasks = PostgresProviderTaskStore::new(pool.clone());
        let intent = tasks
            .load_submit_intent(lease.submission_id)
            .await
            .map_err(debug_error)?
            .ok_or("missing Canvas intent")?;
        tasks
            .record_submit_failure(&RemoteTaskSubmitFailure {
                submission_id: lease.submission_id,
                executor_execution_id: lease.executor_execution_id,
                executor_owner: lease.executor_owner,
                executor_lease_epoch: lease.executor_lease_epoch,
                kind: ProviderSubmitFailureKind::Rejected,
                event_identity: "offline-canvas-resource-upload".into(),
                error_code: "canvas_material_upload_failed".into(),
                execution_binding_sha256: intent.execution_binding_sha256,
                recovery_fence: None,
            })
            .await
            .map_err(debug_error)?;
        let read = PostgresExecutionSettlementStore::new(
            pool.clone(),
            Arc::new(InMemoryArtifactBlobStore::default()),
        );
        let tenant = &lease.tenant_id;
        let job = lease.job_id;
        let receipt = || read.project_video_released_settlement(tenant, "project-test", None, job);
        require(
            receipt().await.map_err(debug_error)?.is_none(),
            "rejection alone must not prove release",
        )?;
        let reductions = PostgresExecutorTerminalStore::new(pool.clone());
        let terminal = reductions
            .claim_terminal("canvas-upload-reducer", 60_000)
            .await
            .map_err(debug_error)?
            .ok_or("missing Canvas reduction")?;
        reductions
            .complete_terminal(&terminal, None)
            .await
            .map_err(debug_error)?;
        let proof = receipt()
            .await
            .map_err(debug_error)?
            .ok_or("missing Canvas release")?;
        require(
            proof.basis.as_deref() == Some("dreamina_material_upload_rejection_v1")
                && proof.job_id == job.to_string()
                && proof.held_micros == "15"
                && proof.released_micros == "15"
                && proof.captured_micros == "0"
                && proof.state == "released"
                && receipt().await.map_err(debug_error)? == Some(proof),
            "wrong or unstable Canvas release",
        )?;
        let status = read
            .project_video_status(tenant, "project-test", None, job)
            .await
            .map_err(debug_error)?;
        require(
            matches!(status, Some(VideoResultStatus::Failed { error_code: Some(ref code), .. })
                if code == "dreamina_material_upload_failed"),
            "material rejection must use the Dreamina API error code",
        )?;
        for (project, actor) in [
            ("other-project", None),
            ("project-test", Some(Uuid::new_v4())),
        ] {
            require(
                read.project_video_released_settlement(tenant, project, actor, job)
                    .await
                    .map_err(debug_error)?
                    .is_none(),
                "Canvas release crossed its original scope",
            )?;
        }
        Ok(())
    }
    .await;
    combine(result, database.cleanup().await)
}

async fn assert_grant(pool: &PgPool, video: &AcceptedVideo, source: &str) -> TestResult {
    let grant: (i64, i64, i64, String, bool) = sqlx::query_as(
        "SELECT original_submit_deadline_at_ms,accepted_at_ms,completion_deadline_at_ms,grant_source, \
         EXISTS(SELECT 1 FROM accepted_tracking_authorities WHERE submission_id=$1) \
         FROM accepted_completion_budgets WHERE submission_id=$1",
    )
    .bind(video.submission_id)
    .fetch_one(pool)
    .await
    .map_err(debug_error)?;
    require(
        grant
            == (
                video.original_deadline_at_ms,
                video.accepted_at_ms,
                video.accepted_at_ms + COMPLETION_WINDOW_MS,
                source.into(),
                false,
            ),
        format!("incorrect Canvas completion grant: {grant:?}"),
    )
}

fn assert_original_poll(poll: &ProviderTaskLease, video: &AcceptedVideo) -> TestResult {
    require(
        poll.task.submission_id == video.submission_id
            && poll.task.remote_operation_id == video.remote_operation_id
            && poll.context().provider_deadline_at_ms() == video.original_deadline_at_ms
            && poll.completion_deadline_at_ms() == video.accepted_at_ms + COMPLETION_WINDOW_MS,
        "Canvas readback changed the original operation or submit authority",
    )
}

#[tokio::test]
async fn canvas_video_completion_budget_polls_and_releases_capacity_after_submit_deadline()
-> TestResult {
    let Some(mut database) = TestDatabase::new().await? else {
        return Ok(());
    };
    let result = async {
        controlled_clock(&mut database).await?;
        let pool = &database.pool;
        let (video, scope) = accepted_canvas_video(pool).await?;
        assert_grant(pool, &video, "accepted_attach").await?;
        let frozen = immutable_submit_fingerprint(pool, video.submission_id).await?;
        let tasks = PostgresProviderTaskStore::new(pool.clone());
        advance_clock(pool, SUBMIT_TIMEOUT_MS + 1_000).await?;
        require(database_now(pool).await? > video.original_deadline_at_ms, "original ten-minute deadline did not elapse")?;
        require(tasks.resolve_due_remote_task_deadline(&scope).await.map_err(debug_error)?.is_none(),
            "Canvas original submit deadline quarantined an accepted operation")?;
        let poll = tasks.claim_due(&scope, "canvas-video-poller", 60_000).await.map_err(debug_error)?
            .ok_or("Canvas original operation was not pollable after ten minutes")?;
        assert_original_poll(&poll, &video)?;
        let poll = tasks.heartbeat(&poll, 60_000).await.map_err(debug_error)?;
        tasks.record_observation(&poll, &ProviderTaskObservation {
            source: ProviderTaskObservationSource::Poll,
            event_identity: "canvas-video-late-queued".into(),
            outcome: ProviderTaskObservationOutcome::Waiting { poll_after_ms: 0 },
            progress: Some(ProviderTaskProgress {
                provider_status: "queued".into(), queue_position: Some(1), queue_total: None,
                estimated_remaining_seconds: None,
            }),
        }).await.map_err(debug_error)?;
        let poll = tasks.claim_due(&scope, "canvas-video-poller", 60_000).await.map_err(debug_error)?
            .ok_or("Canvas original operation was not pollable after late queue observation")?;
        let execution = poll.task.executor_execution_id.simple().to_string();
        let authority = ProviderArtifactAuthority::new(
            "filesystem-v1".into(), "filesystem-v1:canvas-completion".into(),
            format!("executor-objects/{}/{}", &execution[..2], execution),
            "b".repeat(64), 128, "video/mp4".into(),
        ).ok_or("Canvas video artifact authority rejected")?;
        let publication = tasks.publish_artifact_authority(&poll, &authority).await.map_err(debug_error)?;
        let artifact_ref = format!("manifest:{}", publication.manifest().manifest_id().simple());
        let ready = tasks.record_observation(&poll, &ProviderTaskObservation {
            source: ProviderTaskObservationSource::Poll,
            event_identity: "canvas-video-late-artifact-ready".into(),
            outcome: ProviderTaskObservationOutcome::ArtifactReady {
                artifact_ref, publication,
            },
            progress: None,
        }).await.map_err(debug_error)?;
        require(ready.state == ProviderTaskState::ArtifactReady, "late Canvas video did not reach canonical success")?;
        let reducers = PostgresExecutorTerminalStore::new(pool.clone());
        let terminal = reducers.claim_terminal("canvas-video-completion-reducer", 60_000).await.map_err(debug_error)?
            .ok_or("late Canvas video did not reach the terminal reducer")?;
        require(terminal.submission_id == video.submission_id && matches!(terminal.outcome,
            CanonicalExecutorOutcome::Succeeded(artifact) if artifact.media_type == "video/mp4"),
            "terminal reduction lost original Canvas video artifact authority")?;
        let state: (String, i64, i64, i64) = sqlx::query_as(
            "SELECT allocation.state, recovery.invocation_attempt::BIGINT, \
                (SELECT count(*) FROM provider_submissions WHERE job_id=$2), \
                (SELECT count(*) FROM provider_remote_task_quarantines WHERE submission_id=$1) \
             FROM executor_capacity_allocations allocation JOIN provider_submit_recoveries recovery USING(submission_id) \
             WHERE allocation.submission_id=$1"
        ).bind(video.submission_id).bind(video.job_id).fetch_one(pool).await.map_err(debug_error)?;
        require(state == ("released".into(), 1, 1, 0), format!("Canvas completion leaked capacity or resubmitted: {state:?}"))?;
        require(immutable_submit_fingerprint(pool, video.submission_id).await? == frozen,
            "Canvas polling rewrote immutable submit evidence")
    }.await;
    combine(result, database.cleanup().await)
}

#[tokio::test]
async fn migration_171_backfills_waiting_canvas_video_without_reopening_quarantine() -> TestResult {
    for quarantined in [false, true] {
        let Some(mut database) = TestDatabase::new_through(1000, 170).await? else {
            return Ok(());
        };
        let result = async {
            controlled_clock(&mut database).await?;
            let pool = &database.pool;
            let (video, scope) = accepted_canvas_video(pool).await?;
            let tasks = PostgresProviderTaskStore::new(pool.clone());
            if !quarantined {
                advance_clock(pool, 5_000).await?;
                let held = tasks.claim_due(&scope, "canvas-upgrade-lease", 60_000).await
                    .map_err(debug_error)?.ok_or("pre-upgrade Canvas lease missing")?;
                let mut migration = pool.begin().await.map_err(debug_error)?;
                let error = sqlx::raw_sql(include_str!("../../migrations/0171_canvas_video_accepted_completion_budget.sql"))
                    .execute(&mut *migration).await.expect_err("0171 accepted a held Canvas poll lease");
                require(error.to_string().contains("requires drained poll leases"),
                    format!("0171 failed for a different reason: {error}"))?;
                migration.rollback().await.map_err(debug_error)?;
                tasks.record_observation(&held, &ProviderTaskObservation {
                    source: ProviderTaskObservationSource::Poll,
                    event_identity: "canvas-upgrade-release-lease".into(),
                    outcome: ProviderTaskObservationOutcome::Waiting { poll_after_ms: 0 },
                    progress: None,
                }).await.map_err(debug_error)?;
            }
            advance_clock(pool, SUBMIT_TIMEOUT_MS + 1_000).await?;
            require(tasks.claim_due(&scope, "canvas-before-migration", 60_000).await.map_err(debug_error)?.is_none(),
                "0170 Canvas already polled past the original submit deadline")?;
            if quarantined {
                let task = tasks.resolve_due_remote_task_deadline(&scope).await.map_err(debug_error)?
                    .ok_or("pre-upgrade deadline did not quarantine Canvas fixture")?;
                require(task.state == ProviderTaskState::Uncertain, "pre-upgrade deadline produced wrong state")?;
            }
            let frozen = immutable_submit_fingerprint(pool, video.submission_id).await?;
            let before: (i64, i64, i64) = sqlx::query_as(
                "SELECT (SELECT count(*) FROM accepted_completion_budgets), \
                 (SELECT count(*) FROM provider_task_observations), \
                 (SELECT count(*) FROM provider_remote_task_quarantines)"
            ).fetch_one(pool).await.map_err(debug_error)?;
            require(before.0 == 0 && before.2 == i64::from(quarantined), "0170 Canvas fixture has the wrong budget/quarantine state")?;
            sqlx::migrate!("./migrations").run(pool).await.map_err(debug_error)?;
            let after: (bool, i64, i64, i64) = sqlx::query_as(
                "SELECT EXISTS(SELECT 1 FROM _sqlx_migrations WHERE version=171 AND success), \
                 (SELECT count(*) FROM provider_task_observations), \
                 (SELECT count(*) FROM provider_remote_task_quarantines), \
                 (SELECT count(*) FROM ledger_transactions WHERE source_job_id=$1)"
            ).bind(video.job_id).fetch_one(pool).await.map_err(debug_error)?;
            require(after == (true, before.1, before.2, 0), format!("0171 changed observation, quarantine, or billing history: {after:?}"))?;
            let poll = tasks.claim_due(&scope, "canvas-after-migration", 60_000).await.map_err(debug_error)?;
            if quarantined {
                let state: (String, String, bool) = sqlx::query_as(
                    "SELECT task.state,task.error_code,EXISTS(SELECT 1 FROM accepted_completion_budgets WHERE submission_id=$1) \
                     FROM provider_remote_tasks task WHERE task.submission_id=$1"
                ).bind(video.submission_id).fetch_one(pool).await.map_err(debug_error)?;
                require(poll.is_none() && state == ("uncertain".into(), "provider_remote_task_deadline".into(), false),
                    format!("0171 reopened a previously quarantined Canvas operation: {state:?}"))?;
            } else {
                assert_grant(pool, &video, "migration_0171").await?;
                assert_original_poll(&poll.ok_or("0171 did not resume original Canvas readback")?, &video)?;
                advance_clock(pool, COMPLETION_WINDOW_MS + 1_000).await?;
                let expired = tasks.resolve_due_remote_task_deadline(&scope).await.map_err(debug_error)?
                    .ok_or("upgraded Canvas budget became indefinite")?;
                require(expired.submission_id == video.submission_id && expired.state == ProviderTaskState::Uncertain,
                    "24-hour expiry did not quarantine the original Canvas operation")?;
            }
            require(immutable_submit_fingerprint(pool, video.submission_id).await? == frozen,
                "0171 rewrote immutable Canvas submit evidence")
        }.await;
        combine(result, database.cleanup().await)?;
    }
    Ok(())
}
