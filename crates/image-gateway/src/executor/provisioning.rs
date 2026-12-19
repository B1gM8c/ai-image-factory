use image_cli_runtime::WorkingDirectory;
use image_provider_contracts::{OperationDescriptor, openai_codex};
use image_provider_dreamina_cli::{
    ADAPTER_REVISION as DREAMINA_ADAPTER_REVISION, DREAMINA_IMAGE_GENERATION_OPERATION_V1,
    DREAMINA_SUBMIT_COMMAND_SCHEMA, DREAMINA_VIDEO_GENERATION_OPERATION_V1,
    PROVIDER_ID as DREAMINA_PROVIDER_ID,
};
use image_provider_grok_cli::{
    ADAPTER_REVISION as GROK_ADAPTER_REVISION, GROK_IMAGE_EDIT_COMMAND_SCHEMA,
    GROK_IMAGE_EDIT_OPERATION_V1, GROK_IMAGE_GENERATION_COMMAND_SCHEMA,
    GROK_IMAGE_GENERATION_OPERATION_V1, GROK_VIDEO_GENERATION_COMMAND_SCHEMA,
    GROK_VIDEO_GENERATION_COMMAND_SCHEMA_V2, GROK_VIDEO_GENERATION_OPERATION_V1,
    GROK_VIDEO_GENERATION_OPERATION_V2, PROVIDER_ID as GROK_PROVIDER_ID,
    VIDEO_ADAPTER_REVISION as GROK_VIDEO_ADAPTER_REVISION,
    VIDEO_ADAPTER_REVISION_V2 as GROK_VIDEO_ADAPTER_REVISION_V2,
};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::{
    admission::{EDIT_COMMAND_SCHEMA, GENERATION_COMMAND_SCHEMA},
    providers::dreamina_canvas::{
        CANVAS_ADAPTER_REVISION, CANVAS_IMAGE_GENERATION_OPERATION, CANVAS_IMAGE_MODEL,
        CANVAS_PROVIDER_ID, CANVAS_VIDEO_GENERATION_OPERATION, CANVAS_VIDEO_MODELS,
    },
};

use super::CODEX_GENERATION_ADAPTER_REVISION;

const EXECUTION_CLASS: &str = "agentic-cli";
const MAX_KEY_BYTES: usize = 128;
const MAX_CREDENTIAL_REF_BYTES: usize = 1_024;
const MAX_CONCURRENCY: i32 = 1_000_000;
pub const CODEX_EDIT_INLINE_ADAPTER_REVISION: &str = "openai-codex-edit-inline-v1";
pub const CODEX_EDIT_CLI_ADAPTER_REVISION: &str = "openai-codex-edit-cli-v1";

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExecutionProfileProvisioning {
    pub profile_key: String,
    pub credential_pool_key: String,
    pub provider_account_key: String,
    pub credential_ref: String,
    pub credential_revision: i64,
    pub credential_auth_sha256: String,
    pub max_concurrency: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProvisionedExecutionProfile {
    pub execution_profile_id: Uuid,
    pub credential_pool_id: Uuid,
    pub provider_account_id: Uuid,
    pub resource_policy_id: Uuid,
    pub resource_policy_revision: i64,
}

pub type CodexExecutionProfileProvisioning = ExecutionProfileProvisioning;
pub type DreaminaExecutionProfileProvisioning = ExecutionProfileProvisioning;
pub type GrokExecutionProfileProvisioning = ExecutionProfileProvisioning;
pub type ProvisionedCodexExecutionProfile = ProvisionedExecutionProfile;
pub type ProvisionedDreaminaExecutionProfile = ProvisionedExecutionProfile;
pub type ProvisionedGrokExecutionProfile = ProvisionedExecutionProfile;

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ExecutionProfileProvisioningError {
    #[error("execution profile provisioning input is invalid")]
    InvalidInput,
    #[error("execution profile provisioning conflicts with durable identity")]
    Conflict,
    #[error("execution profile provisioning storage is unavailable")]
    Unavailable,
}

pub type CodexProfileProvisioningError = ExecutionProfileProvisioningError;
pub type DreaminaProfileProvisioningError = ExecutionProfileProvisioningError;
pub type GrokProfileProvisioningError = ExecutionProfileProvisioningError;

#[derive(sqlx::FromRow)]
struct CredentialPoolRow {
    credential_pool_id: Uuid,
    provider_id: String,
    state: String,
}

#[derive(sqlx::FromRow)]
struct ProviderAccountRow {
    provider_account_id: Uuid,
    provider_id: String,
    credential_ref: String,
    credential_revision: i64,
    credential_auth_sha256: String,
    state: String,
}

#[derive(sqlx::FromRow)]
struct ResourcePolicyRow {
    resource_policy_id: Uuid,
    revision: i64,
    credential_pool_id: Uuid,
    provider_id: String,
    execution_class: String,
    max_concurrency: i32,
    state: String,
}

#[derive(sqlx::FromRow)]
struct ExecutionProfileRow {
    execution_profile_id: Uuid,
    provider_id: String,
    command_schema: String,
    operation_id: String,
    operation_descriptor_revision: String,
    operation_descriptor_sha256_v1: String,
    completion_mode: String,
    idempotency_mode: String,
    adapter_revision: String,
    credential_pool_id: Uuid,
    provider_account_id: Uuid,
    credential_ref: String,
    credential_revision: i64,
    resource_policy_id: Uuid,
    resource_policy_revision: i64,
    state: String,
}

#[derive(Clone, Copy)]
struct ProvisioningBinding {
    provider_id: &'static str,
    command_schema: &'static str,
    operation: &'static OperationDescriptor,
    adapter_revision: &'static str,
    advisory_lock_key: &'static str,
}

pub async fn provision_codex_execution_profile(
    pool: &PgPool,
    provisioning: &CodexExecutionProfileProvisioning,
) -> Result<ProvisionedCodexExecutionProfile, CodexProfileProvisioningError> {
    provision_execution_profile(pool, provisioning, codex_provisioning_binding()?).await
}

pub async fn provision_codex_execution_profile_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &CodexExecutionProfileProvisioning,
) -> Result<ProvisionedCodexExecutionProfile, CodexProfileProvisioningError> {
    provision_execution_profile_in_transaction(tx, provisioning, codex_provisioning_binding()?)
        .await
}

pub async fn provision_codex_edit_execution_profile_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &CodexExecutionProfileProvisioning,
) -> Result<ProvisionedCodexExecutionProfile, CodexProfileProvisioningError> {
    provision_execution_profile_in_transaction(tx, provisioning, codex_edit_provisioning_binding()?)
        .await
}

/// Explicit opt-in; existing edit profiles retain their direct HTTP adapter.
pub async fn provision_codex_cli_edit_execution_profile(
    pool: &PgPool,
    provisioning: &CodexExecutionProfileProvisioning,
) -> Result<ProvisionedCodexExecutionProfile, CodexProfileProvisioningError> {
    provision_execution_profile(
        pool,
        provisioning,
        ProvisioningBinding {
            adapter_revision: CODEX_EDIT_CLI_ADAPTER_REVISION,
            ..codex_edit_provisioning_binding()?
        },
    )
    .await
}

pub async fn provision_grok_execution_profile(
    pool: &PgPool,
    provisioning: &GrokExecutionProfileProvisioning,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    provision_execution_profile(
        pool,
        provisioning,
        ProvisioningBinding {
            provider_id: GROK_PROVIDER_ID,
            command_schema: GROK_IMAGE_GENERATION_COMMAND_SCHEMA,
            operation: &GROK_IMAGE_GENERATION_OPERATION_V1,
            adapter_revision: GROK_ADAPTER_REVISION,
            advisory_lock_key: "factoryctl.provision-grok-profile",
        },
    )
    .await
}

pub async fn provision_grok_execution_profile_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &GrokExecutionProfileProvisioning,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    provision_execution_profile_in_transaction(
        tx,
        provisioning,
        ProvisioningBinding {
            provider_id: GROK_PROVIDER_ID,
            command_schema: GROK_IMAGE_GENERATION_COMMAND_SCHEMA,
            operation: &GROK_IMAGE_GENERATION_OPERATION_V1,
            adapter_revision: GROK_ADAPTER_REVISION,
            advisory_lock_key: "factoryctl.provision-grok-profile",
        },
    )
    .await
}

pub async fn provision_grok_edit_execution_profile(
    pool: &PgPool,
    provisioning: &GrokExecutionProfileProvisioning,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    provision_execution_profile(
        pool,
        provisioning,
        ProvisioningBinding {
            provider_id: GROK_PROVIDER_ID,
            command_schema: GROK_IMAGE_EDIT_COMMAND_SCHEMA,
            operation: &GROK_IMAGE_EDIT_OPERATION_V1,
            adapter_revision: GROK_ADAPTER_REVISION,
            advisory_lock_key: "factoryctl.provision-grok-edit-profile",
        },
    )
    .await
}

pub async fn provision_grok_edit_execution_profile_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &GrokExecutionProfileProvisioning,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    provision_execution_profile_in_transaction(
        tx,
        provisioning,
        ProvisioningBinding {
            provider_id: GROK_PROVIDER_ID,
            command_schema: GROK_IMAGE_EDIT_COMMAND_SCHEMA,
            operation: &GROK_IMAGE_EDIT_OPERATION_V1,
            adapter_revision: GROK_ADAPTER_REVISION,
            advisory_lock_key: "factoryctl.provision-grok-edit-profile",
        },
    )
    .await
}

pub async fn provision_grok_video_execution_profile(
    pool: &PgPool,
    provisioning: &GrokExecutionProfileProvisioning,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    provision_execution_profile(pool, provisioning, grok_video_v1_provisioning_binding()).await
}

pub async fn provision_grok_video_execution_profile_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &GrokExecutionProfileProvisioning,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    provision_execution_profile_in_transaction(
        tx,
        provisioning,
        grok_video_v1_provisioning_binding(),
    )
    .await
}

/// Explicit opt-in provisioning for the isolated Grok video V2 runtime.
///
/// Unlike the shared V1 kernel this entry point may enable only the exact V2
/// profile. Existing account capability rows are preserved; a new account
/// capability created by the profile trigger is removed before commit.
pub async fn provision_grok_video_v2_execution_profile(
    pool: &PgPool,
    provisioning: &GrokExecutionProfileProvisioning,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    let mut tx = pool.begin().await.map_err(map_sql_error)?;
    let binding = grok_video_v2_provisioning_binding();
    validate(provisioning)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(binding.advisory_lock_key)
        .execute(&mut *tx)
        .await
        .map_err(map_sql_error)?;
    let now = database_now(&mut tx).await?;
    let credential_pool_id = ensure_pool(&mut tx, provisioning, binding, now).await?;
    let provider_account_id =
        ensure_account(&mut tx, provisioning, binding, credential_pool_id, now).await?;
    let (resource_policy_id, resource_policy_revision) = ensure_policy(
        &mut tx,
        provisioning,
        binding,
        credential_pool_id,
        provider_account_id,
        now,
    )
    .await?;
    let had_account_operation: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM provider_account_operations WHERE provider_account_id = $1 AND operation_id = $2)",
    )
    .bind(provider_account_id)
    .bind(binding.operation.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(map_sql_error)?;
    let execution_profile_id = ensure_profile(
        &mut tx,
        provisioning,
        binding,
        credential_pool_id,
        provider_account_id,
        resource_policy_id,
        resource_policy_revision,
        now,
        true,
    )
    .await?;
    if !had_account_operation {
        sqlx::query(
            "DELETE FROM provider_account_operations WHERE provider_account_id = $1 AND operation_id = $2",
        )
        .bind(provider_account_id)
        .bind(binding.operation.id)
        .execute(&mut *tx)
        .await
        .map_err(map_sql_error)?;
    }
    tx.commit().await.map_err(map_sql_error)?;
    Ok(ProvisionedGrokExecutionProfile {
        execution_profile_id,
        credential_pool_id,
        provider_account_id,
        resource_policy_id,
        resource_policy_revision,
    })
}

pub async fn provision_grok_video_execution_profile_replacement(
    pool: &PgPool,
    source_profile_key: &str,
    replacement_profile_key: &str,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    provision_grok_execution_profile_replacement_with_binding(
        pool,
        source_profile_key,
        replacement_profile_key,
        ProvisioningBinding {
            provider_id: GROK_PROVIDER_ID,
            command_schema: GROK_VIDEO_GENERATION_COMMAND_SCHEMA,
            operation: &GROK_VIDEO_GENERATION_OPERATION_V1,
            adapter_revision: GROK_VIDEO_ADAPTER_REVISION,
            advisory_lock_key: "factoryctl.provision-grok-video-profile-replacement",
        },
    )
    .await
}

pub async fn provision_grok_image_execution_profile_replacement(
    pool: &PgPool,
    source_profile_key: &str,
    replacement_profile_key: &str,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    provision_grok_execution_profile_replacement_with_binding(
        pool,
        source_profile_key,
        replacement_profile_key,
        ProvisioningBinding {
            provider_id: GROK_PROVIDER_ID,
            command_schema: GROK_IMAGE_GENERATION_COMMAND_SCHEMA,
            operation: &GROK_IMAGE_GENERATION_OPERATION_V1,
            adapter_revision: GROK_ADAPTER_REVISION,
            advisory_lock_key: "factoryctl.provision-grok-image-profile-replacement",
        },
    )
    .await
}

pub async fn provision_grok_edit_execution_profile_replacement(
    pool: &PgPool,
    source_profile_key: &str,
    replacement_profile_key: &str,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    provision_grok_execution_profile_replacement_with_binding(
        pool,
        source_profile_key,
        replacement_profile_key,
        ProvisioningBinding {
            provider_id: GROK_PROVIDER_ID,
            command_schema: GROK_IMAGE_EDIT_COMMAND_SCHEMA,
            operation: &GROK_IMAGE_EDIT_OPERATION_V1,
            adapter_revision: GROK_ADAPTER_REVISION,
            advisory_lock_key: "factoryctl.provision-grok-edit-profile-replacement",
        },
    )
    .await
}

async fn provision_grok_execution_profile_replacement_with_binding(
    pool: &PgPool,
    source_profile_key: &str,
    replacement_profile_key: &str,
    binding: ProvisioningBinding,
) -> Result<ProvisionedGrokExecutionProfile, GrokProfileProvisioningError> {
    if !valid_key(source_profile_key)
        || !valid_key(replacement_profile_key)
        || source_profile_key == replacement_profile_key
    {
        return Err(GrokProfileProvisioningError::InvalidInput);
    }

    let mut tx = pool.begin().await.map_err(map_sql_error)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(binding.advisory_lock_key)
        .execute(&mut *tx)
        .await
        .map_err(map_sql_error)?;

    let source: Option<ExecutionProfileRow> = sqlx::query_as(
        r#"
        SELECT profile.execution_profile_id, profile.provider_id,
               profile.command_schema, profile.operation_id,
               profile.operation_descriptor_revision,
               profile.operation_descriptor_sha256_v1,
               profile.completion_mode, profile.idempotency_mode,
               profile.adapter_revision, profile.credential_pool_id,
               profile.provider_account_id, profile.credential_ref,
               profile.credential_revision, profile.resource_policy_id,
               profile.resource_policy_revision, profile.state
        FROM provider_execution_profiles profile
        JOIN provider_credential_pools pool
          ON pool.credential_pool_id = profile.credential_pool_id
         AND pool.state = 'enabled'
        JOIN provider_accounts account
          ON account.provider_account_id = profile.provider_account_id
         AND account.credential_pool_id = profile.credential_pool_id
         AND account.provider_id = profile.provider_id
         AND account.state = 'enabled'
        JOIN executor_resource_policies policy
          ON policy.resource_policy_id = profile.resource_policy_id
         AND policy.revision = profile.resource_policy_revision
         AND policy.credential_pool_id = profile.credential_pool_id
         AND policy.provider_account_id = profile.provider_account_id
         AND policy.provider_id = profile.provider_id
         AND policy.state = 'enabled'
        WHERE profile.profile_key = $1
        FOR UPDATE OF profile, pool, account, policy
        "#,
    )
    .bind(source_profile_key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sql_error)?;
    let source = source.ok_or(GrokProfileProvisioningError::Conflict)?;
    let operation = binding.operation;
    let operation_descriptor_sha256_v1 = operation.canonical_sha256_v1_hex();
    if source.provider_id != binding.provider_id
        || source.command_schema != binding.command_schema
        || source.operation_id != operation.id
        || source.state != "enabled"
        || (source.operation_descriptor_revision == operation.descriptor_revision
            && source.operation_descriptor_sha256_v1 == operation_descriptor_sha256_v1
            && source.completion_mode == operation.completion.as_str()
            && source.idempotency_mode == operation.idempotency.as_str()
            && source.adapter_revision == binding.adapter_revision)
    {
        return Err(GrokProfileProvisioningError::Conflict);
    }

    let existing: Option<ExecutionProfileRow> = sqlx::query_as(
        r#"
        SELECT execution_profile_id, provider_id, command_schema, operation_id,
               operation_descriptor_revision, operation_descriptor_sha256_v1,
               completion_mode, idempotency_mode, adapter_revision,
               credential_pool_id, provider_account_id, credential_ref,
               credential_revision, resource_policy_id,
               resource_policy_revision, state
        FROM provider_execution_profiles
        WHERE profile_key = $1
        FOR UPDATE
        "#,
    )
    .bind(replacement_profile_key)
    .fetch_optional(&mut *tx)
    .await
    .map_err(map_sql_error)?;
    let execution_profile_id = if let Some(existing) = existing {
        if existing.provider_id != binding.provider_id
            || existing.command_schema != binding.command_schema
            || existing.operation_id != operation.id
            || existing.operation_descriptor_revision != operation.descriptor_revision
            || existing.operation_descriptor_sha256_v1 != operation_descriptor_sha256_v1
            || existing.completion_mode != operation.completion.as_str()
            || existing.idempotency_mode != operation.idempotency.as_str()
            || existing.adapter_revision != binding.adapter_revision
            || existing.credential_pool_id != source.credential_pool_id
            || existing.provider_account_id != source.provider_account_id
            || existing.credential_ref != source.credential_ref
            || existing.credential_revision != source.credential_revision
            || existing.resource_policy_id != source.resource_policy_id
            || existing.resource_policy_revision != source.resource_policy_revision
            || existing.state != "enabled"
        {
            return Err(GrokProfileProvisioningError::Conflict);
        }
        existing.execution_profile_id
    } else {
        let execution_profile_id = Uuid::new_v4();
        let now = database_now(&mut tx).await?;
        sqlx::query(
            r#"
            INSERT INTO provider_execution_profiles
              (execution_profile_id, profile_key, provider_id, command_schema,
               operation_id, operation_descriptor_revision,
               operation_descriptor_sha256_v1, completion_mode, idempotency_mode,
               adapter_revision, credential_pool_id, provider_account_id,
               credential_ref, credential_revision, resource_policy_id,
               resource_policy_revision, state, created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                    $13, $14, $15, $16, 'enabled', $17, $17)
            "#,
        )
        .bind(execution_profile_id)
        .bind(replacement_profile_key)
        .bind(binding.provider_id)
        .bind(binding.command_schema)
        .bind(operation.id)
        .bind(operation.descriptor_revision)
        .bind(&operation_descriptor_sha256_v1)
        .bind(operation.completion.as_str())
        .bind(operation.idempotency.as_str())
        .bind(binding.adapter_revision)
        .bind(source.credential_pool_id)
        .bind(source.provider_account_id)
        .bind(&source.credential_ref)
        .bind(source.credential_revision)
        .bind(source.resource_policy_id)
        .bind(source.resource_policy_revision)
        .bind(now)
        .execute(&mut *tx)
        .await
        .map_err(map_sql_error)?;
        execution_profile_id
    };

    tx.commit().await.map_err(map_sql_error)?;
    Ok(ProvisionedGrokExecutionProfile {
        execution_profile_id,
        credential_pool_id: source.credential_pool_id,
        provider_account_id: source.provider_account_id,
        resource_policy_id: source.resource_policy_id,
        resource_policy_revision: source.resource_policy_revision,
    })
}

pub async fn provision_dreamina_execution_profile(
    pool: &PgPool,
    provisioning: &DreaminaExecutionProfileProvisioning,
) -> Result<ProvisionedDreaminaExecutionProfile, DreaminaProfileProvisioningError> {
    provision_execution_profile(pool, provisioning, dreamina_provisioning_binding()).await
}

/// Register a dedicated, pre-authorized Canvas OAuth home. Enabling a user
/// route and published price remains an explicit control-plane operation.
pub async fn provision_dreamina_canvas_execution_profile(
    pool: &PgPool,
    provisioning: &ExecutionProfileProvisioning,
    account_home: &std::path::Path,
) -> Result<ProvisionedExecutionProfile, ExecutionProfileProvisioningError> {
    provision_canvas_profile(
        pool,
        provisioning,
        account_home,
        &CANVAS_IMAGE_GENERATION_OPERATION,
    )
    .await
}

pub async fn provision_dreamina_canvas_video_execution_profile(
    pool: &PgPool,
    provisioning: &ExecutionProfileProvisioning,
    account_home: &std::path::Path,
) -> Result<ProvisionedExecutionProfile, ExecutionProfileProvisioningError> {
    provision_canvas_profile(
        pool,
        provisioning,
        account_home,
        &CANVAS_VIDEO_GENERATION_OPERATION,
    )
    .await
}

async fn provision_canvas_profile(
    pool: &PgPool,
    provisioning: &ExecutionProfileProvisioning,
    account_home: &std::path::Path,
    operation: &'static OperationDescriptor,
) -> Result<ProvisionedExecutionProfile, ExecutionProfileProvisioningError> {
    use ExecutionProfileProvisioningError::{Conflict, InvalidInput};

    if provisioning.credential_revision != 1 || provisioning.max_concurrency != 1 {
        return Err(InvalidInput);
    }
    let account_home = WorkingDirectory::new_private(account_home).map_err(|_| InvalidInput)?;
    let home = account_home
        .path()
        .to_str()
        .filter(|home| home.len() <= 2048)
        .ok_or(InvalidInput)?;
    let mut tx = pool.begin().await.map_err(map_sql_error)?;
    let provisioned = provision_execution_profile_in_transaction(
        &mut tx,
        provisioning,
        ProvisioningBinding {
            provider_id: CANVAS_PROVIDER_ID,
            command_schema: operation.command_schema,
            operation,
            adapter_revision: CANVAS_ADAPTER_REVISION,
            advisory_lock_key: "factoryctl.provision-dreamina-canvas-profile",
        },
    )
    .await?;
    let now = database_now(&mut tx).await?;
    let environment = sqlx::query(
        r#"
        INSERT INTO provider_account_environments (
          provider_account_id, provider_id, environment_kind, environment_ref,
          upstream_identity_sha256, display_name, state, created_at_ms, updated_at_ms
        )
        VALUES ($1, $2, 'dreamina_canvas_home_v1', $3, $4, $5, 'active', $6, $6)
        ON CONFLICT (provider_account_id) DO UPDATE SET updated_at_ms = EXCLUDED.updated_at_ms
        WHERE provider_account_environments.provider_id = EXCLUDED.provider_id
          AND provider_account_environments.environment_kind = EXCLUDED.environment_kind
          AND provider_account_environments.environment_ref = EXCLUDED.environment_ref
          AND provider_account_environments.upstream_identity_sha256 = EXCLUDED.upstream_identity_sha256
          AND provider_account_environments.state = 'active'
        "#,
    )
    .bind(provisioned.provider_account_id)
    .bind(CANVAS_PROVIDER_ID)
    .bind(home)
    .bind(&provisioning.credential_auth_sha256)
    .bind(&provisioning.provider_account_key)
    .bind(now)
    .execute(&mut *tx).await.map_err(map_sql_error)?;
    if environment.rows_affected() != 1 {
        return Err(Conflict);
    }
    let video = operation.id == CANVAS_VIDEO_GENERATION_OPERATION.id;
    let media = if video { "video" } else { "image" };
    for model in if video { CANVAS_VIDEO_MODELS } else { &["5.5"] } {
        let (execution, name) = match *model {
            "5.5" => (CANVAS_IMAGE_MODEL, "Seedream 5.5"),
            "seedance2.6" => (*model, "Seedance 2.6"),
            "seedance2.6flash" => (*model, "Seedance 2.6 Flash"),
            "seedance2.5flash" => (*model, "Seedance 2.5 Flash"),
            _ => return Err(InvalidInput),
        };
        sqlx::query(
            r#"
            INSERT INTO provider_models (
              provider_id, model_id, execution_model_id, media_kind, display_name,
              adapter_state, lifecycle_state, operation_ids, source_kind,
              first_seen_at_ms, last_seen_at_ms
            )
            VALUES ($1, $2, $3, $4, $5, 'supported', 'enabled', ARRAY[$6]::TEXT[], 'adapter_contract', $7, $7)
            ON CONFLICT (provider_id, model_id, media_kind) DO NOTHING
            "#,
        )
        .bind(CANVAS_PROVIDER_ID).bind(model).bind(execution).bind(media).bind(name).bind(operation.id).bind(now)
        .execute(&mut *tx).await.map_err(map_sql_error)?;
        let model_matches: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS (
              SELECT 1 FROM provider_models
              WHERE provider_id = $1 AND model_id = $2 AND execution_model_id = $3
                AND media_kind = $4 AND adapter_state = 'supported'
                AND operation_ids = ARRAY[$5]::TEXT[]
            )
            "#,
        )
        .bind(CANVAS_PROVIDER_ID)
        .bind(model)
        .bind(execution)
        .bind(media)
        .bind(operation.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_sql_error)?;
        if !model_matches {
            return Err(Conflict);
        }
    }
    tx.commit().await.map_err(map_sql_error)?;
    Ok(provisioned)
}

pub async fn validate_dreamina_canvas_home(
    pool: &PgPool,
    provider_account_id: Uuid,
    account_home: &std::path::Path,
    fingerprint: &str,
) -> Result<(), ExecutionProfileProvisioningError> {
    use ExecutionProfileProvisioningError::{Conflict, InvalidInput};

    let account_home = WorkingDirectory::new_private(account_home).map_err(|_| InvalidInput)?;
    let home = account_home.path().to_str().ok_or(InvalidInput)?;
    let matched = sqlx::query_scalar::<_, bool>(
        r#"
        SELECT EXISTS (
          SELECT 1 FROM provider_account_environments
          WHERE provider_account_id = $1
            AND provider_id = $2 AND environment_kind = 'dreamina_canvas_home_v1'
            AND environment_ref = $3 AND upstream_identity_sha256 = $4
            AND state = 'active'
        )
        "#,
    )
    .bind(provider_account_id)
    .bind(CANVAS_PROVIDER_ID)
    .bind(home)
    .bind(fingerprint)
    .fetch_one(pool)
    .await
    .map_err(map_sql_error)?;
    if !matched {
        return Err(Conflict);
    }
    Ok(())
}

pub async fn provision_dreamina_execution_profile_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &DreaminaExecutionProfileProvisioning,
) -> Result<ProvisionedDreaminaExecutionProfile, DreaminaProfileProvisioningError> {
    provision_execution_profile_in_transaction(tx, provisioning, dreamina_provisioning_binding())
        .await
}

pub async fn provision_dreamina_video_execution_profile(
    pool: &PgPool,
    provisioning: &DreaminaExecutionProfileProvisioning,
) -> Result<ProvisionedDreaminaExecutionProfile, DreaminaProfileProvisioningError> {
    provision_execution_profile(pool, provisioning, dreamina_video_provisioning_binding()).await
}

pub async fn provision_dreamina_video_execution_profile_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &DreaminaExecutionProfileProvisioning,
) -> Result<ProvisionedDreaminaExecutionProfile, DreaminaProfileProvisioningError> {
    provision_execution_profile_in_transaction(
        tx,
        provisioning,
        dreamina_video_provisioning_binding(),
    )
    .await
}

fn dreamina_provisioning_binding() -> ProvisioningBinding {
    ProvisioningBinding {
        provider_id: DREAMINA_PROVIDER_ID,
        command_schema: DREAMINA_SUBMIT_COMMAND_SCHEMA,
        operation: &DREAMINA_IMAGE_GENERATION_OPERATION_V1,
        adapter_revision: DREAMINA_ADAPTER_REVISION,
        advisory_lock_key: "factoryctl.provision-dreamina-profile",
    }
}

fn dreamina_video_provisioning_binding() -> ProvisioningBinding {
    ProvisioningBinding {
        provider_id: DREAMINA_PROVIDER_ID,
        command_schema: DREAMINA_SUBMIT_COMMAND_SCHEMA,
        operation: &DREAMINA_VIDEO_GENERATION_OPERATION_V1,
        adapter_revision: DREAMINA_ADAPTER_REVISION,
        advisory_lock_key: "factoryctl.provision-dreamina-video-profile",
    }
}

fn grok_video_v2_provisioning_binding() -> ProvisioningBinding {
    ProvisioningBinding {
        provider_id: GROK_PROVIDER_ID,
        command_schema: GROK_VIDEO_GENERATION_COMMAND_SCHEMA_V2,
        operation: &GROK_VIDEO_GENERATION_OPERATION_V2,
        adapter_revision: GROK_VIDEO_ADAPTER_REVISION_V2,
        advisory_lock_key: "factoryctl.provision-grok-video-v2-profile",
    }
}

fn grok_video_v1_provisioning_binding() -> ProvisioningBinding {
    ProvisioningBinding {
        provider_id: GROK_PROVIDER_ID,
        command_schema: GROK_VIDEO_GENERATION_COMMAND_SCHEMA,
        operation: &GROK_VIDEO_GENERATION_OPERATION_V1,
        adapter_revision: GROK_VIDEO_ADAPTER_REVISION,
        advisory_lock_key: "factoryctl.provision-grok-video-profile",
    }
}

async fn provision_execution_profile(
    pool: &PgPool,
    provisioning: &CodexExecutionProfileProvisioning,
    binding: ProvisioningBinding,
) -> Result<ProvisionedCodexExecutionProfile, CodexProfileProvisioningError> {
    let mut tx = pool.begin().await.map_err(map_sql_error)?;
    let provisioned =
        provision_execution_profile_in_transaction(&mut tx, provisioning, binding).await?;
    tx.commit().await.map_err(map_sql_error)?;
    Ok(provisioned)
}

async fn provision_execution_profile_in_transaction(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &CodexExecutionProfileProvisioning,
    binding: ProvisioningBinding,
) -> Result<ProvisionedCodexExecutionProfile, CodexProfileProvisioningError> {
    validate(provisioning)?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(binding.advisory_lock_key)
        .execute(&mut **tx)
        .await
        .map_err(map_sql_error)?;
    let now = database_now(tx).await?;
    let credential_pool_id = ensure_pool(tx, provisioning, binding, now).await?;
    let provider_account_id =
        ensure_account(tx, provisioning, binding, credential_pool_id, now).await?;
    let (resource_policy_id, resource_policy_revision) = ensure_policy(
        tx,
        provisioning,
        binding,
        credential_pool_id,
        provider_account_id,
        now,
    )
    .await?;
    let execution_profile_id = ensure_profile(
        tx,
        provisioning,
        binding,
        credential_pool_id,
        provider_account_id,
        resource_policy_id,
        resource_policy_revision,
        now,
        false,
    )
    .await?;
    ensure_account_operation(tx, provider_account_id, binding, now).await?;
    Ok(ProvisionedCodexExecutionProfile {
        execution_profile_id,
        credential_pool_id,
        provider_account_id,
        resource_policy_id,
        resource_policy_revision,
    })
}

async fn ensure_account_operation(
    tx: &mut Transaction<'_, Postgres>,
    provider_account_id: Uuid,
    binding: ProvisioningBinding,
    now: i64,
) -> Result<(), CodexProfileProvisioningError> {
    let result = sqlx::query(
        r#"
        INSERT INTO provider_account_operations
          (provider_account_id, provider_id, operation_id, state, created_at_ms, updated_at_ms)
        VALUES ($1, $2, $3, 'enabled', $4, $4)
        ON CONFLICT (provider_account_id, operation_id) DO UPDATE
        SET state = 'enabled', updated_at_ms = EXCLUDED.updated_at_ms
        WHERE NOT $5::BOOLEAN OR provider_account_operations.state = 'enabled'
        "#,
    )
    .bind(provider_account_id)
    .bind(binding.provider_id)
    .bind(binding.operation.id)
    .bind(now)
    .bind(binding.adapter_revision == CODEX_EDIT_CLI_ADAPTER_REVISION)
    .execute(&mut **tx)
    .await
    .map_err(map_sql_error)?;
    if result.rows_affected() != 1 {
        return Err(CodexProfileProvisioningError::Conflict);
    }
    Ok(())
}

fn codex_provisioning_binding() -> Result<ProvisioningBinding, CodexProfileProvisioningError> {
    let operation = openai_codex::operation("images.generations")
        .ok_or(CodexProfileProvisioningError::Conflict)?;
    Ok(ProvisioningBinding {
        provider_id: openai_codex::PROVIDER_ID,
        command_schema: GENERATION_COMMAND_SCHEMA,
        operation,
        adapter_revision: CODEX_GENERATION_ADAPTER_REVISION,
        advisory_lock_key: "factoryctl.provision-codex-profile",
    })
}

fn codex_edit_provisioning_binding() -> Result<ProvisioningBinding, CodexProfileProvisioningError> {
    let operation =
        openai_codex::operation("images.edits").ok_or(CodexProfileProvisioningError::Conflict)?;
    Ok(ProvisioningBinding {
        provider_id: openai_codex::PROVIDER_ID,
        command_schema: EDIT_COMMAND_SCHEMA,
        operation,
        adapter_revision: CODEX_EDIT_INLINE_ADAPTER_REVISION,
        advisory_lock_key: "factoryctl.provision-codex-edit-profile",
    })
}

async fn ensure_pool(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &CodexExecutionProfileProvisioning,
    binding: ProvisioningBinding,
    now: i64,
) -> Result<Uuid, CodexProfileProvisioningError> {
    let existing: Option<CredentialPoolRow> = sqlx::query_as(
        r#"
        SELECT credential_pool_id, provider_id, state
        FROM provider_credential_pools
        WHERE pool_key = $1
        FOR UPDATE
        "#,
    )
    .bind(&provisioning.credential_pool_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_sql_error)?;
    let credential_pool_id = if let Some(existing) = existing {
        if existing.provider_id != binding.provider_id || existing.state != "enabled" {
            return Err(CodexProfileProvisioningError::Conflict);
        }
        existing.credential_pool_id
    } else {
        let credential_pool_id = Uuid::new_v4();
        sqlx::query(
            r#"
            INSERT INTO provider_credential_pools
              (credential_pool_id, pool_key, provider_id, state,
               created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, 'enabled', $4, $4)
            "#,
        )
        .bind(credential_pool_id)
        .bind(&provisioning.credential_pool_key)
        .bind(binding.provider_id)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(map_sql_error)?;
        credential_pool_id
    };
    Ok(credential_pool_id)
}

async fn ensure_account(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &CodexExecutionProfileProvisioning,
    binding: ProvisioningBinding,
    credential_pool_id: Uuid,
    now: i64,
) -> Result<Uuid, CodexProfileProvisioningError> {
    let existing: Option<ProviderAccountRow> = sqlx::query_as(
        r#"
        SELECT provider_account_id, provider_id, credential_ref,
               credential_revision, credential_auth_sha256, state
        FROM provider_accounts
        WHERE credential_pool_id = $1 AND account_key = $2
        FOR UPDATE
        "#,
    )
    .bind(credential_pool_id)
    .bind(&provisioning.provider_account_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_sql_error)?;
    let provider_account_id = if let Some(existing) = existing {
        if existing.provider_id != binding.provider_id
            || existing.credential_ref != provisioning.credential_ref
            || existing.credential_revision != provisioning.credential_revision
            || existing.credential_auth_sha256 != provisioning.credential_auth_sha256
            || existing.state != "enabled"
        {
            return Err(CodexProfileProvisioningError::Conflict);
        }
        existing.provider_account_id
    } else {
        let provider_account_id = Uuid::new_v4();
        sqlx::query(
            r#"
            INSERT INTO provider_accounts
              (provider_account_id, credential_pool_id, provider_id, account_key,
               credential_ref, credential_revision, credential_auth_sha256,
               state, created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, $4, $5, $6, $7, 'enabled', $8, $8)
            "#,
        )
        .bind(provider_account_id)
        .bind(credential_pool_id)
        .bind(binding.provider_id)
        .bind(&provisioning.provider_account_key)
        .bind(&provisioning.credential_ref)
        .bind(provisioning.credential_revision)
        .bind(&provisioning.credential_auth_sha256)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(map_sql_error)?;
        provider_account_id
    };
    Ok(provider_account_id)
}

async fn ensure_policy(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &CodexExecutionProfileProvisioning,
    binding: ProvisioningBinding,
    credential_pool_id: Uuid,
    provider_account_id: Uuid,
    now: i64,
) -> Result<(Uuid, i64), CodexProfileProvisioningError> {
    let policies: Vec<ResourcePolicyRow> = sqlx::query_as(
        r#"
        SELECT resource_policy_id, revision, credential_pool_id, provider_id,
               execution_class, max_concurrency, state
        FROM executor_resource_policies
        WHERE provider_account_id = $1
        ORDER BY revision, resource_policy_id
        FOR UPDATE
        "#,
    )
    .bind(provider_account_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_sql_error)?;
    let matching = policies
        .iter()
        .filter(|policy| {
            policy.credential_pool_id == credential_pool_id
                && policy.provider_id == binding.provider_id
                && policy.execution_class == EXECUTION_CLASS
                && policy.max_concurrency == provisioning.max_concurrency
        })
        .collect::<Vec<_>>();
    let (resource_policy_id, revision) = match matching.as_slice() {
        [policy] => {
            if policy.state != "enabled"
                || policies.iter().any(|candidate| {
                    candidate.state == "enabled"
                        && (candidate.resource_policy_id, candidate.revision)
                            != (policy.resource_policy_id, policy.revision)
                })
            {
                return Err(CodexProfileProvisioningError::Conflict);
            }
            (policy.resource_policy_id, policy.revision)
        }
        [] if policies.is_empty() => {
            let resource_policy_id = Uuid::new_v4();
            sqlx::query(
                r#"
                INSERT INTO executor_resource_policies
                  (resource_policy_id, revision, credential_pool_id,
                   provider_account_id, provider_id, execution_class,
                   max_concurrency, state, created_at_ms)
                VALUES ($1, 1, $2, $3, $4, $5, $6, 'enabled', $7)
                "#,
            )
            .bind(resource_policy_id)
            .bind(credential_pool_id)
            .bind(provider_account_id)
            .bind(binding.provider_id)
            .bind(EXECUTION_CLASS)
            .bind(provisioning.max_concurrency)
            .bind(now)
            .execute(&mut **tx)
            .await
            .map_err(map_sql_error)?;
            (resource_policy_id, 1)
        }
        _ => return Err(CodexProfileProvisioningError::Conflict),
    };
    Ok((resource_policy_id, revision))
}

#[allow(clippy::too_many_arguments)]
async fn ensure_profile(
    tx: &mut Transaction<'_, Postgres>,
    provisioning: &CodexExecutionProfileProvisioning,
    binding: ProvisioningBinding,
    credential_pool_id: Uuid,
    provider_account_id: Uuid,
    resource_policy_id: Uuid,
    resource_policy_revision: i64,
    now: i64,
    allow_disabled_existing: bool,
) -> Result<Uuid, CodexProfileProvisioningError> {
    let operation = binding.operation;
    let operation_descriptor_sha256_v1 = operation.canonical_sha256_v1_hex();
    let existing: Option<ExecutionProfileRow> = sqlx::query_as(
        r#"
        SELECT execution_profile_id, provider_id, command_schema,
               operation_id, operation_descriptor_revision,
               operation_descriptor_sha256_v1, completion_mode, idempotency_mode,
               adapter_revision,
               credential_pool_id, provider_account_id, credential_ref,
               credential_revision, resource_policy_id, resource_policy_revision,
               state
        FROM provider_execution_profiles
        WHERE profile_key = $1
        FOR UPDATE
        "#,
    )
    .bind(&provisioning.profile_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_sql_error)?;
    let execution_profile_id = if let Some(existing) = existing {
        if existing.provider_id != binding.provider_id
            || existing.command_schema != binding.command_schema
            || existing.operation_id != operation.id
            || existing.operation_descriptor_revision != operation.descriptor_revision
            || existing.operation_descriptor_sha256_v1 != operation_descriptor_sha256_v1
            || existing.completion_mode != operation.completion.as_str()
            || existing.idempotency_mode != operation.idempotency.as_str()
            || existing.adapter_revision != binding.adapter_revision
            || existing.credential_pool_id != credential_pool_id
            || existing.provider_account_id != provider_account_id
            || existing.credential_ref != provisioning.credential_ref
            || existing.credential_revision != provisioning.credential_revision
            || existing.resource_policy_id != resource_policy_id
            || existing.resource_policy_revision != resource_policy_revision
            || (!allow_disabled_existing && existing.state != "enabled")
            || (allow_disabled_existing
                && !matches!(existing.state.as_str(), "enabled" | "disabled"))
        {
            return Err(CodexProfileProvisioningError::Conflict);
        }
        if allow_disabled_existing && existing.state == "disabled" {
            sqlx::query(
                "UPDATE provider_execution_profiles SET state = 'enabled', updated_at_ms = $2 WHERE execution_profile_id = $1",
            )
            .bind(existing.execution_profile_id)
            .bind(now)
            .execute(&mut **tx)
            .await
            .map_err(map_sql_error)?;
        }
        existing.execution_profile_id
    } else {
        let execution_profile_id = Uuid::new_v4();
        sqlx::query(
            r#"
            INSERT INTO provider_execution_profiles
              (execution_profile_id, profile_key, provider_id, command_schema,
               operation_id, operation_descriptor_revision,
               operation_descriptor_sha256_v1, completion_mode, idempotency_mode,
               adapter_revision, credential_pool_id, provider_account_id,
               credential_ref, credential_revision, resource_policy_id,
               resource_policy_revision, state, created_at_ms, updated_at_ms)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12,
                    $13, $14, $15, $16, 'enabled', $17, $17)
            "#,
        )
        .bind(execution_profile_id)
        .bind(&provisioning.profile_key)
        .bind(binding.provider_id)
        .bind(binding.command_schema)
        .bind(operation.id)
        .bind(operation.descriptor_revision)
        .bind(&operation_descriptor_sha256_v1)
        .bind(operation.completion.as_str())
        .bind(operation.idempotency.as_str())
        .bind(binding.adapter_revision)
        .bind(credential_pool_id)
        .bind(provider_account_id)
        .bind(&provisioning.credential_ref)
        .bind(provisioning.credential_revision)
        .bind(resource_policy_id)
        .bind(resource_policy_revision)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(map_sql_error)?;
        execution_profile_id
    };
    Ok(execution_profile_id)
}

fn validate(
    provisioning: &CodexExecutionProfileProvisioning,
) -> Result<(), CodexProfileProvisioningError> {
    if !valid_key(&provisioning.profile_key)
        || !valid_key(&provisioning.credential_pool_key)
        || !valid_key(&provisioning.provider_account_key)
        || provisioning.credential_ref.is_empty()
        || provisioning.credential_ref.len() > MAX_CREDENTIAL_REF_BYTES
        || provisioning
            .credential_ref
            .bytes()
            .any(|byte| byte.is_ascii_control())
        || provisioning.credential_revision <= 0
        || !valid_sha256(&provisioning.credential_auth_sha256)
        || !(1..=MAX_CONCURRENCY).contains(&provisioning.max_concurrency)
    {
        Err(CodexProfileProvisioningError::InvalidInput)
    } else {
        Ok(())
    }
}

fn valid_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_KEY_BYTES
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-'))
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

async fn database_now(
    tx: &mut Transaction<'_, Postgres>,
) -> Result<i64, CodexProfileProvisioningError> {
    sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()) * 1000)::BIGINT")
        .fetch_one(&mut **tx)
        .await
        .map_err(map_sql_error)
}

fn map_sql_error(error: sqlx::Error) -> CodexProfileProvisioningError {
    if let sqlx::Error::Database(database) = &error {
        let code = database.code();
        if code.as_deref().is_some_and(|value| value.starts_with("23"))
            || code.as_deref() == Some("P0001")
        {
            return CodexProfileProvisioningError::Conflict;
        }
    }
    CodexProfileProvisioningError::Unavailable
}

#[cfg(test)]
mod tests {
    use super::{grok_video_v1_provisioning_binding, grok_video_v2_provisioning_binding};

    #[test]
    fn grok_video_v1_and_v2_bindings_are_exact_and_lock_isolated() {
        let v1 = grok_video_v1_provisioning_binding();
        let v2 = grok_video_v2_provisioning_binding();
        assert_eq!(v1.provider_id, "grok-cli");
        assert_eq!(v2.provider_id, "grok-cli");
        assert_eq!(v1.command_schema, "grok-cli.videos.generate.v1");
        assert_eq!(v2.command_schema, "grok-cli.videos.generate.v2");
        assert_eq!(v1.operation.id, v2.operation.id);
        assert_eq!(
            v1.operation.descriptor_revision,
            "grok-cli/videos.generations/v1"
        );
        assert_eq!(
            v2.operation.descriptor_revision,
            "grok-cli/videos.generations/v2"
        );
        assert_eq!(
            v1.operation.canonical_sha256_v1_hex(),
            "13d4f2db461ddddd1b8dbd8cd33df94556e3280453de83ea3de9ef60276cccd0"
        );
        assert_eq!(
            v2.operation.canonical_sha256_v1_hex(),
            "7d9fa78e4528e9cf833abb97261c9f4a7a5c369d74b70d1462a892c4c747aa7b"
        );
        assert_eq!(v1.adapter_revision, "grok-api-1.0.5.direct-image-video.v5");
        assert_eq!(v2.adapter_revision, "grok-cli-1.0.34.agentic-video.v1");
        assert_ne!(v1.advisory_lock_key, v2.advisory_lock_key);
    }
}
