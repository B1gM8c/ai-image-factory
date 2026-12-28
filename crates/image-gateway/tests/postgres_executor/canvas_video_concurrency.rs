use super::*;

use gpt_image_2_gateway::{
    dreamina_canvas::{
        CANVAS_ADAPTER_REVISION, CANVAS_IMAGE_MODEL, CANVAS_PROVIDER_ID,
        CANVAS_SUBMIT_COMMAND_SCHEMA, CanvasImagePlan,
    },
    executor::{
        ExecutionProfileProvisioning, ProvisionedExecutionProfile,
        provision_dreamina_canvas_execution_profile,
        provision_dreamina_canvas_video_execution_profile,
    },
    provider_tasks::ProviderRuntimeProfileStore,
};
use image_provider_dreamina_cli::{
    DreaminaSubmitRequestV1, MultimodalToVideoRequestV1, StagedImageV1, VideoModelVersion,
    VideoRatio, VideoResolution, encode_submit_command,
};

const FLASH_MODEL: &str = "seedance2.6flash";
const LEASE_MS: i64 = 300_000;

#[tokio::test]
async fn canvas_video_concurrency_upgrades_held_capacity_and_isolates_shared_image_and_other_account()
-> TestResult {
    let Some(database) = TestDatabase::new_through(1, 170).await? else {
        return Ok(());
    };
    let result = verify_capacity(&database.pool).await;
    combine(result, database.cleanup().await)
}

async fn verify_capacity(pool: &PgPool) -> TestResult {
    let shared_home = tempfile::tempdir().map_err(debug_error)?;
    let other_home = tempfile::tempdir().map_err(debug_error)?;
    for home in [&shared_home, &other_home] {
        fs::set_permissions(home.path(), fs::Permissions::from_mode(0o700)).map_err(debug_error)?;
    }
    let image_config = profile_provisioning("seedream55-test", "canvas-shared-test");
    let video_config = ExecutionProfileProvisioning {
        profile_key: "seedance26-test".into(),
        ..image_config.clone()
    };
    let image =
        provision_dreamina_canvas_execution_profile(pool, &image_config, shared_home.path())
            .await
            .map_err(|error| format!("provision shared Canvas image profile: {error:?}"))?;
    let video =
        provision_dreamina_canvas_video_execution_profile(pool, &video_config, shared_home.path())
            .await
            .map_err(|error| format!("provision shared Canvas video profile: {error:?}"))?;
    let other_config = ExecutionProfileProvisioning {
        credential_auth_sha256: "d".repeat(64),
        ..profile_provisioning("seedance26-other-test", "canvas-other-test")
    };
    let other =
        provision_dreamina_canvas_video_execution_profile(pool, &other_config, other_home.path())
            .await
            .map_err(|error| format!("provision independent Canvas video profile: {error:?}"))?;
    require(
        video.provider_account_id == image.provider_account_id
            && video.resource_policy_id == image.resource_policy_id
            && video.resource_policy_revision == image.resource_policy_revision
            && video.execution_profile_id != image.execution_profile_id
            && video.provider_account_id != other.provider_account_id
            && video.resource_policy_id != other.resource_policy_id,
        "fixture must share one policy across image and video and isolate the second account",
    )?;

    let store = PostgresExecutorSubmissionStore::new(pool.clone());
    let video_scope = scope(&video, DREAMINA_SUBMIT_COMMAND_SCHEMA);
    let image_scope = scope(&image, CANVAS_SUBMIT_COMMAND_SCHEMA);
    let other_scope = scope(&other, DREAMINA_SUBMIT_COMMAND_SCHEMA);
    // Synthetic staged metadata exercises the durable multimodal command boundary.
    // The capacity regression never stages bytes, starts an executor, or calls a provider.
    let command = MultimodalToVideoRequestV1::new(
        vec![StagedImageV1::new("ref.png", "b".repeat(64), 256, 256).map_err(debug_error)?],
        vec![],
        vec![],
        "Animate the reference image",
        VideoModelVersion::Seedance2_6Flash,
        VideoRatio::R16x9,
        5,
        VideoResolution::P1080,
    )
    .map_err(debug_error)?;
    let video_command = serde_json::from_slice(&encode_submit_command(
        DreaminaSubmitRequestV1::from(command),
    ))
    .map_err(debug_error)?;
    let image_command = serde_json::to_value(
        CanvasImagePlan::new("Draw a lighthouse".into(), "1:1").map_err(debug_error)?,
    )
    .map_err(debug_error)?;

    let original = prepare_jobs(pool, &store, &video_scope, &video_command, 1).await?;
    let old_lease = store
        .claim_prepared(&video_scope, "canvas-original-executor", LEASE_MS)
        .await
        .map_err(debug_error)?
        .ok_or("missing the original pre-upgrade video lease")?;
    require(
        original.contains(&(old_lease.job_id, old_lease.submission_id)),
        "original claim was associated with a different request",
    )?;

    run_migrations(pool).await.map_err(debug_error)?;
    let queued_video = prepare_jobs(pool, &store, &video_scope, &video_command, 30).await?;
    let queued_image = prepare_jobs(pool, &store, &image_scope, &image_command, 2).await?;
    let queued_other = prepare_jobs(pool, &store, &other_scope, &video_command, 2).await?;
    verify_profile_capacity(pool, &video, (1, 1, 1, 1)).await?;
    require(
        claim_concurrently(&store, &video_scope, "unconfigured", 2)
            .await?
            .is_empty(),
        "migration automatically raised the existing video limit",
    )?;

    reject_change(
        configure(
            pool,
            &video,
            video.provider_account_id,
            0,
            30,
            "skip-initial",
        )
        .await,
        "invalid Canvas video concurrency change",
    )?;
    reject_change(
        configure(
            pool,
            &video,
            other.provider_account_id,
            0,
            20,
            "wrong-account",
        )
        .await,
        "Canvas video concurrency profile binding mismatch",
    )?;
    reject_change(
        configure(
            pool,
            &image,
            image.provider_account_id,
            0,
            20,
            "image-target",
        )
        .await,
        "Canvas video concurrency profile binding mismatch",
    )?;
    require(
        configure(
            pool,
            &video,
            video.provider_account_id,
            0,
            20,
            "approved-initial-20",
        )
        .await
        .map_err(debug_error)?
            == 1,
        "initial configuration did not return version 1",
    )?;

    let mut video_leases = claim_concurrently(&store, &video_scope, "initial-20", 24).await?;
    require(
        video_leases.len() == 19,
        format!(
            "expected nineteen new video leases beside the original, got {}",
            video_leases.len()
        ),
    )?;
    verify_profile_capacity(pool, &video, (1, 20, 20, 20)).await?;

    let (image_leases, other_leases) = tokio::try_join!(
        claim_concurrently(&store, &image_scope, "shared-image", 3),
        claim_concurrently(&store, &other_scope, "independent-video", 3),
    )?;
    verify_claims(&image_leases, &queued_image, &image_scope, 1)?;
    verify_claims(&other_leases, &queued_other, &other_scope, 1)?;
    verify_profile_capacity(pool, &image, (1, 21, 1, 1)).await?;
    verify_profile_capacity(pool, &other, (1, 1, 1, 1)).await?;

    reject_change(
        configure(
            pool,
            &video,
            video.provider_account_id,
            1,
            31,
            "above-hard-cap",
        )
        .await,
        "invalid Canvas video concurrency change",
    )?;
    require(
        configure(
            pool,
            &video,
            video.provider_account_id,
            1,
            30,
            "approved-raise-30",
        )
        .await
        .map_err(debug_error)?
            == 2,
        "raising the limit did not return version 2",
    )?;
    reject_change(
        configure(
            pool,
            &video,
            video.provider_account_id,
            1,
            21,
            "stale-change",
        )
        .await,
        "Canvas video concurrency profile or version changed",
    )?;

    video_leases.extend(claim_concurrently(&store, &video_scope, "raised-30", 15).await?);
    verify_claims(&video_leases, &queued_video, &video_scope, 29)?;
    verify_profile_capacity(pool, &video, (1, 31, 30, 30)).await?;
    verify_profile_capacity(pool, &image, (1, 31, 1, 1)).await?;
    verify_profile_capacity(pool, &other, (1, 1, 1, 1)).await?;

    let still_held: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM executor_capacity_allocations
         WHERE executor_execution_id = $1 AND submission_id = $2 AND state = 'held')",
    )
    .bind(old_lease.executor_execution_id)
    .bind(old_lease.submission_id)
    .fetch_one(pool)
    .await
    .map_err(debug_error)?;
    require(
        still_held,
        "configuration replaced or released the original allocation",
    )?;

    reject_change(
        sqlx::query(
            "INSERT INTO canvas_video_concurrency_events
               (resource_policy_id, resource_policy_revision, control_version,
                execution_profile_id, provider_account_id, desired_max_concurrency,
                requested_by, operator_reference)
             VALUES ($1, $2, 3, $3, $4, 30, session_user, 'wrong-image-direct-insert')",
        )
        .bind(video.resource_policy_id)
        .bind(video.resource_policy_revision)
        .bind(image.execution_profile_id)
        .bind(video.provider_account_id)
        .execute(pool)
        .await,
        "Canvas video concurrency profile binding mismatch",
    )?;
    let events: Vec<(i64, i32, String, bool)> = sqlx::query_as(
        "SELECT control_version, desired_max_concurrency, operator_reference,
                execution_profile_id = $1 AND provider_account_id = $2 AND requested_by = session_user
         FROM canvas_video_concurrency_events
         WHERE resource_policy_id = $3 AND resource_policy_revision = $4 ORDER BY control_version",
    )
    .bind(video.execution_profile_id)
    .bind(video.provider_account_id)
    .bind(video.resource_policy_id)
    .bind(video.resource_policy_revision)
    .fetch_all(pool)
    .await
    .map_err(debug_error)?;
    require(
        events
            == vec![
                (1, 20, "approved-initial-20".into(), true),
                (2, 30, "approved-raise-30".into(), true),
            ],
        format!("audit must contain only the two authorized changes: {events:?}"),
    )?;

    reject_change(
        sqlx::query("UPDATE canvas_video_concurrency_events SET operator_reference = 'rewritten'")
            .execute(pool)
            .await,
        "executor observations and decisions are append-only",
    )?;

    require(
        configure(
            pool,
            &video,
            video.provider_account_id,
            2,
            1,
            "approved-drain",
        )
        .await
        .map_err(debug_error)?
            == 3,
        "lowering the limit did not return version 3",
    )?;
    require(
        claim_concurrently(&store, &video_scope, "draining", 2)
            .await?
            .is_empty(),
        "lowering the limit allowed another allocation ahead of held originals",
    )?;
    verify_profile_capacity(pool, &video, (1, 31, 1, 30)).await?;
    verify_profile_capacity(pool, &image, (1, 31, 1, 1)).await?;

    let side_effects: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM provider_remote_submit_intents),
                (SELECT count(*) FROM provider_remote_tasks),
                (SELECT count(*) FROM customer_billing_holds)",
    )
    .fetch_one(pool)
    .await
    .map_err(debug_error)?;
    require(
        side_effects == (0, 0, 0),
        "test created remote or billing side effects",
    )
}

fn profile_provisioning(profile_key: &str, account_key: &str) -> ExecutionProfileProvisioning {
    ExecutionProfileProvisioning {
        profile_key: profile_key.into(),
        credential_pool_key: "canvas-isolated-pool".into(),
        provider_account_key: account_key.into(),
        credential_ref: format!("test-vault.{account_key}.1"),
        credential_revision: 1,
        credential_auth_sha256: "c".repeat(64),
        max_concurrency: 1,
    }
}

fn scope(profile: &ProvisionedExecutionProfile, schema: &str) -> ExecutorClaimScope {
    ExecutorClaimScope {
        execution_profile_id: profile.execution_profile_id,
        provider_id: CANVAS_PROVIDER_ID.into(),
        command_schema: schema.into(),
        adapter_revision: CANVAS_ADAPTER_REVISION.into(),
    }
}

async fn prepare_jobs(
    pool: &PgPool,
    store: &PostgresExecutorSubmissionStore,
    scope: &ExecutorClaimScope,
    command_json: &serde_json::Value,
    count: usize,
) -> TestResult<HashSet<(Uuid, Uuid)>> {
    let mut submissions = HashSet::with_capacity(count);
    let (api_profile, model, operation, work_kind, billable_units, metric, unit) =
        if scope.command_schema == CANVAS_SUBMIT_COMMAND_SCHEMA {
            (
                DREAMINA_IMAGES_API_PROFILE,
                CANVAS_IMAGE_MODEL,
                "generation",
                "image_batch",
                1,
                "output",
                "output",
            )
        } else {
            (
                DREAMINA_VIDEOS_API_PROFILE,
                FLASH_MODEL,
                VIDEO_GENERATION_OPERATION,
                "video_single",
                5,
                "video_second",
                "second",
            )
        };
    let request_hash = sha256(&serde_json::to_vec(command_json).map_err(debug_error)?);
    for _ in 0..count {
        let job = seed_generation_lease(
            pool,
            "canvas-capacity-test-worker",
            GenerationLeaseSeed {
                job_id: Uuid::new_v4(),
                admission_session_id: Uuid::new_v4(),
                owner_token: Uuid::new_v4(),
                api_profile: api_profile.into(),
                provider_id: CANVAS_PROVIDER_ID.into(),
                model: model.into(),
                request_id: format!("canvas-capacity-{}", Uuid::new_v4().simple()),
                request_hash: request_hash.clone(),
                command_schema: scope.command_schema.clone(),
                command_json: command_json.clone(),
                operation: operation.into(),
                work_kind: work_kind.into(),
                output_count: 1,
                billable_units,
                output_billable_units: billable_units,
                billing_metric: metric.into(),
                billing_unit: unit.into(),
            },
        )
        .await?;
        let prepared = store
            .prepare_and_handoff(&job, scope.execution_profile_id)
            .await
            .map_err(debug_error)?;
        let [submission] = prepared.as_slice() else {
            return Err("expected one submission per Canvas job".into());
        };
        require(
            submission.job_id == job.job_id
                && submissions.insert((submission.job_id, submission.submission_id)),
            "Canvas jobs did not hand off with distinct submission identities",
        )?;
    }
    Ok(submissions)
}

async fn claim_concurrently(
    store: &PostgresExecutorSubmissionStore,
    scope: &ExecutorClaimScope,
    phase: &str,
    attempts: usize,
) -> TestResult<Vec<ExecutorSubmissionLease>> {
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..attempts {
        let store = store.clone();
        let scope = scope.clone();
        let owner = format!("canvas-{phase}-{index}");
        tasks.spawn(async move { store.claim_prepared(&scope, &owner, LEASE_MS).await });
    }
    let mut leases = Vec::new();
    while let Some(result) = tasks.join_next().await {
        if let Some(lease) = result.map_err(debug_error)?.map_err(debug_error)? {
            leases.push(lease);
        }
    }
    Ok(leases)
}

fn verify_claims(
    leases: &[ExecutorSubmissionLease],
    prepared: &HashSet<(Uuid, Uuid)>,
    scope: &ExecutorClaimScope,
    count: usize,
) -> TestResult {
    let mut job_ids = HashSet::new();
    let mut submission_ids = HashSet::new();
    require(
        leases.len() == count
            && leases.iter().all(|lease| {
                lease.execution_profile_id == scope.execution_profile_id
                    && prepared.contains(&(lease.job_id, lease.submission_id))
                    && job_ids.insert(lease.job_id)
                    && submission_ids.insert(lease.submission_id)
            }),
        format!(
            "expected {count} unique scoped claims, got {}",
            leases.len()
        ),
    )
}

async fn configure(
    pool: &PgPool,
    profile: &ProvisionedExecutionProfile,
    account: Uuid,
    version: i64,
    limit: i32,
    reference: &str,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT configure_canvas_video_concurrency($1, $2, $3, $4, $5, $6, $7)")
        .bind(profile.execution_profile_id)
        .bind(account)
        .bind(profile.resource_policy_id)
        .bind(profile.resource_policy_revision)
        .bind(version)
        .bind(limit)
        .bind(reference)
        .fetch_one(pool)
        .await
}

fn reject_change<T: std::fmt::Debug>(result: Result<T, sqlx::Error>, expected: &str) -> TestResult {
    let error = result
        .as_ref()
        .err()
        .and_then(sqlx::Error::as_database_error);
    require(
        error.is_some_and(|error| error.message() == expected),
        format!("expected database rejection {expected:?}, got {result:?}"),
    )
}

async fn verify_profile_capacity(
    pool: &PgPool,
    profile: &ProvisionedExecutionProfile,
    expected: (i32, i32, i32, i32),
) -> TestResult {
    let (profile_key, base_limit, raw_held, profile_limit, profile_held): (
        String,
        i32,
        i32,
        i32,
        i32,
    ) = sqlx::query_as(
        "SELECT profile.profile_key, policy.max_concurrency, policy.allocated_count,
                executor_profile_max_concurrency($1, control.desired_max_concurrency),
                executor_profile_allocated_count($1, policy.resource_policy_id, policy.revision)
         FROM executor_resource_policies policy
         JOIN provider_account_execution_controls control USING (provider_account_id)
         JOIN provider_execution_profiles profile ON profile.execution_profile_id = $1
         WHERE policy.resource_policy_id = $2 AND policy.revision = $3",
    )
    .bind(profile.execution_profile_id)
    .bind(profile.resource_policy_id)
    .bind(profile.resource_policy_revision)
    .fetch_one(pool)
    .await
    .map_err(debug_error)?;
    let observed = (base_limit, raw_held, profile_limit, profile_held);
    require(
        observed == expected,
        format!(
            "expected base limit, total held, profile limit and profile held {expected:?}, got {observed:?}"
        ),
    )?;
    let runtime = PostgresProviderTaskStore::new(pool.clone())
        .load_active_runtime_profile(&profile_key)
        .await
        .map_err(debug_error)?;
    require(
        runtime.execution_profile_id() == profile.execution_profile_id
            && runtime.max_in_flight() == profile_limit as usize,
        "runtime did not load the selected profile's concurrency",
    )
}
