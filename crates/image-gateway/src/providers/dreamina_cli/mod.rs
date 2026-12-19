use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    time::Duration,
};

use image_cli_runtime::{CommandSpec, WorkingDirectory};
use image_provider_contracts::OperationDescriptor;
use image_provider_dreamina_cli::{
    ADAPTER_REVISION, DREAMINA_IMAGE_GENERATION_OPERATION_V1, DREAMINA_SUBMIT_COMMAND_SCHEMA,
    DREAMINA_VIDEO_GENERATION_OPERATION_V1, DreaminaCliPolicyV1, DreaminaSubmitPayloadV1,
    DreaminaSubmitRequestV1, PROVIDER_ID, ReceiptError, StagedInputKindV1,
    is_native_image_batch_command, parse_native_image_batch_command, parse_receipt,
    parse_submit_command,
};
use image_provider_sdk::{
    EffectCertainty, OutputSlot, PendingOperation, ProviderFailure, ProviderFailureClass,
    RemoteOperationRef, RetryDirective, SingleOutputCommand,
};
use uuid::Uuid;

use crate::{
    executor::{ExecutorInputObject, ExecutorLaunchContext, ExecutorSubmissionLease},
    provider_tasks::{
        GatedCliCommand, GatedCliInputFile, GatedCliProcessTerminal, GatedCliReceiptEvidence,
        GatedCliSubmitCodec, ProviderAccountHomeCapability, ProviderAccountHomeCapabilityError,
        ProviderExecutionContext, ProviderRuntimeProfile, ProviderSubmitDriverCall,
        ProviderSubmitIntent, ProviderSubmitProjectionError, ProviderSubmitProjector,
        ProviderSubmitRecoveryLease,
    },
};

mod capacity_query;
mod credential_environment;
mod poll;
mod preacceptance_upload;
mod submit_recovery;
pub(crate) use poll::{ArtifactSinkBridge, ordered_image_outputs, pending_progress};
pub(crate) use preacceptance_upload::is_dreamina_material_upload_failure;

pub use capacity_query::{
    DreaminaCliCapacityQueryDriverV1, ProviderCapacityQueryDriver, ProviderCapacityQueryError,
    ProviderCapacityQueryObservation,
};

pub use credential_environment::{
    DreaminaCredentialEnvironmentError, DreaminaKeychainReplacement,
    dreamina_account_isolation_available, dreamina_credential_fingerprint,
    prepare_dreamina_account_home, seed_dreamina_reauthorization_home,
    shutdown_dreamina_account_home,
};
pub use poll::{
    DreaminaCliPollDriverConfigError, DreaminaCliPollDriverV1, DreaminaCliPollProcessConfig,
};

// Each query starts a CLI process; five seconds bounds status latency without
// keeping an upstream query process busy throughout generation.
const DEFAULT_POLL_AFTER_MS: u64 = 5_000;

#[derive(Clone, Eq, PartialEq)]
pub struct DreaminaCliRuntimeBindingV1 {
    execution_profile_id: Uuid,
    provider_account_id: Uuid,
    credential_auth_sha256: String,
}

impl fmt::Debug for DreaminaCliRuntimeBindingV1 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DreaminaCliRuntimeBindingV1")
            .field("execution_profile_id", &self.execution_profile_id)
            .field("provider_account_id", &self.provider_account_id)
            .field("credential_auth_sha256", &"[redacted]")
            .finish()
    }
}

impl DreaminaCliRuntimeBindingV1 {
    pub fn new(
        execution_profile_id: Uuid,
        provider_account_id: Uuid,
        credential_auth_sha256: impl Into<String>,
    ) -> Result<Self, DreaminaCliCodecConfigError> {
        let credential_auth_sha256 = credential_auth_sha256.into();
        if execution_profile_id.is_nil()
            || provider_account_id.is_nil()
            || !valid_sha256(&credential_auth_sha256)
        {
            return Err(DreaminaCliCodecConfigError::InvalidRuntimeBinding);
        }
        Ok(Self {
            execution_profile_id,
            provider_account_id,
            credential_auth_sha256,
        })
    }

    fn matches_submit(
        &self,
        intent: &ProviderSubmitIntent,
        context: &ProviderExecutionContext,
    ) -> bool {
        intent.provider_account_id == self.provider_account_id
            && context.execution_profile_id() == self.execution_profile_id
            && context.credential_auth_sha256() == self.credential_auth_sha256
    }

    fn matches_poll(&self, provider_account_id: Uuid, context: &ProviderExecutionContext) -> bool {
        provider_account_id == self.provider_account_id
            && context.execution_profile_id() == self.execution_profile_id
            && context.credential_auth_sha256() == self.credential_auth_sha256
    }
}

#[derive(Clone)]
pub struct DreaminaCliSubmitCodecV1 {
    policy: DreaminaCliPolicyV1,
    binding: DreaminaCliRuntimeBindingV1,
}

pub struct DreaminaCliSubmitProcessConfig {
    executable_path: PathBuf,
    executable_sha256: [u8; 32],
    workspace_root: WorkingDirectory,
    wall_timeout: Duration,
    termination_grace: Duration,
}

impl DreaminaCliSubmitProcessConfig {
    pub fn new(
        executable_path: impl AsRef<Path>,
        executable_sha256: [u8; 32],
        workspace_root: WorkingDirectory,
        wall_timeout: Duration,
        termination_grace: Duration,
    ) -> Self {
        Self {
            executable_path: executable_path.as_ref().to_path_buf(),
            executable_sha256,
            workspace_root,
            wall_timeout,
            termination_grace,
        }
    }
}

impl DreaminaCliSubmitCodecV1 {
    pub fn new(policy: DreaminaCliPolicyV1, binding: DreaminaCliRuntimeBindingV1) -> Self {
        Self { policy, binding }
    }

    pub fn from_runtime_profile(
        profile: &ProviderRuntimeProfile,
        account_home: &ProviderAccountHomeCapability,
        process: DreaminaCliSubmitProcessConfig,
    ) -> Result<Self, DreaminaCliSubmitRuntimeConfigError> {
        let operation = dreamina_operation(profile.operation_id())
            .ok_or(DreaminaCliSubmitRuntimeConfigError::ProfileMismatch)?;
        if profile.provider_id() != PROVIDER_ID
            || profile.command_schema() != operation.command_schema
            || profile.operation_id() != operation.id
            || profile.operation_descriptor_revision() != operation.descriptor_revision
            || profile.operation_descriptor_sha256_v1() != operation.canonical_sha256_v1_hex()
            || profile.idempotency_mode() != operation.idempotency.as_str()
            || profile.adapter_revision() != ADAPTER_REVISION
        {
            return Err(DreaminaCliSubmitRuntimeConfigError::ProfileMismatch);
        }
        let account_home = account_home
            .bind(profile)
            .map_err(DreaminaCliSubmitRuntimeConfigError::AccountHome)?;
        let binding = DreaminaCliRuntimeBindingV1::new(
            profile.execution_profile_id(),
            profile.provider_account_id(),
            profile.credential_auth_sha256(),
        )
        .map_err(|_| DreaminaCliSubmitRuntimeConfigError::ProfileMismatch)?;
        let policy = DreaminaCliPolicyV1::new(
            process.executable_path,
            process.executable_sha256,
            process.workspace_root,
            account_home,
            process.wall_timeout,
            process.termination_grace,
        )
        .map_err(DreaminaCliSubmitRuntimeConfigError::Policy)?;
        Ok(Self::new(policy, binding))
    }

    fn project_request(
        &self,
        request: &DreaminaSubmitRequestV1,
        workspace: &WorkingDirectory,
    ) -> Result<GatedCliCommand, ProviderFailure> {
        let command = self
            .policy
            .command_spec_in(request, workspace.clone())
            .map_err(|_| no_effect_failure("dreamina_submit_command_invalid"))?;
        command_to_gated(&command, self.policy.executable_sha256())
    }

    pub(crate) fn decode_for_submission(
        submission_id: Uuid,
        stdout: &[u8],
    ) -> Result<PendingOperation, ProviderFailure> {
        let receipt = parse_receipt(stdout).map_err(|error| receipt_failure(error, stdout))?;
        let operation = RemoteOperationRef::new(
            PROVIDER_ID,
            submission_id.to_string(),
            receipt.submit_id().to_owned(),
        )
        .map_err(|_| unknown_failure("dreamina_submit_receipt_invalid"))?;
        Ok(PendingOperation::new(
            operation,
            None,
            Some(DEFAULT_POLL_AFTER_MS),
        ))
    }

    fn matches_frozen_runtime(
        &self,
        call: &ProviderSubmitDriverCall<DreaminaSubmitPayloadV1>,
        evidence: &GatedCliReceiptEvidence,
    ) -> bool {
        self.binding
            .matches_submit(call.intent(), call.execution_context())
            && evidence.execution_binding_sha256()
                == call.execution_context().execution_binding_sha256()
            && evidence.command().executable_sha256()
                == hex::encode(self.policy.executable_sha256())
            && evidence.command().environment().get("HOME").map(Path::new)
                == Some(self.policy.account_home_path())
    }
}

impl GatedCliSubmitCodec for DreaminaCliSubmitCodecV1 {
    type Payload = DreaminaSubmitPayloadV1;

    fn provider_id(&self) -> &'static str {
        PROVIDER_ID
    }

    fn input_files(
        &self,
        command: &SingleOutputCommand<Self::Payload>,
        inputs: &[ExecutorInputObject],
    ) -> Result<Vec<GatedCliInputFile>, ProviderFailure> {
        let request = parse_submit_command(command.canonical_payload())
            .map_err(|_| no_effect_failure("dreamina_submit_command_invalid"))?;
        dreamina_input_files(&request, inputs)
    }

    fn command(
        &self,
        intent: &ProviderSubmitIntent,
        context: &ProviderExecutionContext,
        command: &SingleOutputCommand<Self::Payload>,
        workspace: &WorkingDirectory,
    ) -> Result<GatedCliCommand, ProviderFailure> {
        if intent.provider_id != PROVIDER_ID
            || !self.binding.matches_submit(intent, context)
            || context.command_schema() != DREAMINA_SUBMIT_COMMAND_SCHEMA
            || context.adapter_revision() != ADAPTER_REVISION
            || intent.output_index != command.output().index()
            || intent.output_total != command.output().total()
        {
            return Err(no_effect_failure("dreamina_submit_binding_mismatch"));
        }
        let request = parse_submit_command(command.canonical_payload())
            .map_err(|_| no_effect_failure("dreamina_submit_command_invalid"))?;
        if !request_matches_context(&request, context) {
            return Err(no_effect_failure("dreamina_submit_context_mismatch"));
        }
        if is_native_image_batch_command(command.canonical_payload())
            .map_err(|_| no_effect_failure("dreamina_submit_command_invalid"))?
        {
            if command.output().index() != 0
                || command.output().total() != u32::from(request.output_count())
            {
                return Err(no_effect_failure("dreamina_submit_binding_mismatch"));
            }
            let batch = parse_native_image_batch_command(command.canonical_payload())
                .map_err(|_| no_effect_failure("dreamina_submit_command_invalid"))?;
            let spec = self
                .policy
                .command_spec_native_image_batch_in(&batch, workspace.clone())
                .map_err(|_| no_effect_failure("dreamina_submit_command_invalid"))?;
            return command_to_gated(&spec, self.policy.executable_sha256());
        }
        self.project_request(&request, workspace)
    }

    fn normal_command(
        &self,
        intent: &ProviderSubmitIntent,
        context: &ProviderExecutionContext,
        command: &SingleOutputCommand<Self::Payload>,
        workspace: &WorkingDirectory,
    ) -> Result<GatedCliCommand, ProviderFailure> {
        let projected = self.command(intent, context, command, workspace)?;
        submit_recovery::project_normal_material_paths(projected, command, workspace)
    }

    async fn recover_receipt(
        &self,
        call: &crate::provider_tasks::ProviderSubmitDriverCall<Self::Payload>,
        evidence: std::sync::Arc<crate::provider_tasks::GatedCliReceiptEvidence>,
    ) -> Result<Option<PendingOperation>, ProviderFailure> {
        submit_recovery::recover(self, call, evidence).await
    }

    fn decode_receipt(
        &self,
        intent: &ProviderSubmitIntent,
        _command: &SingleOutputCommand<Self::Payload>,
        stdout: &[u8],
    ) -> Result<PendingOperation, ProviderFailure> {
        Self::decode_for_submission(intent.submission_id, stdout)
    }

    fn bound_preacceptance_failure_code(
        &self,
        call: &ProviderSubmitDriverCall<Self::Payload>,
        terminal: &GatedCliProcessTerminal,
        evidence: &GatedCliReceiptEvidence,
    ) -> Option<&'static str> {
        if !self.matches_frozen_runtime(call, evidence)
            || evidence.command().working_directory().parent()
                != Some(self.policy.workspace_root_path())
        {
            return None;
        }
        let failure = preacceptance_upload::dreamina_material_upload_failure(
            terminal,
            evidence,
            call.command(),
        )?;
        failure.log(call, evidence);
        Some("dreamina_material_upload_failed")
    }

    fn nonzero_exit_diagnostic(&self, exit_code: i32, stderr: &[u8]) -> Option<&'static str> {
        if exit_code == 1
            && stderr
                == "当前账号没有 dreamina_cli 使用权限: current account is not allowed to use dreamina_cli\n"
                    .as_bytes()
        {
            return Some("dreamina_cli_permission_denied");
        }
        None
    }
}

impl<D> ProviderSubmitProjector<D> for DreaminaCliSubmitCodecV1
where
    D: crate::provider_tasks::ProviderSubmitDriver<Payload = DreaminaSubmitPayloadV1>,
{
    fn project_fresh(
        &self,
        lease: &ExecutorSubmissionLease,
        context: &ExecutorLaunchContext,
    ) -> Result<SingleOutputCommand<DreaminaSubmitPayloadV1>, ProviderSubmitProjectionError> {
        if lease.provider_id != PROVIDER_ID
            || lease.output_index != context.output_index()
            || lease.command_schema != DREAMINA_SUBMIT_COMMAND_SCHEMA
            || lease.command_schema != context.command_schema()
            || lease.command_hash != context.command_hash()
            || lease.adapter_revision != ADAPTER_REVISION
        {
            return Err(ProviderSubmitProjectionError::ContractMismatch);
        }
        project_submit_command(
            context.command_json(),
            context.command_hash(),
            lease.output_index,
            None,
        )
    }

    fn project_recovery(
        &self,
        lease: &ProviderSubmitRecoveryLease,
    ) -> Result<SingleOutputCommand<DreaminaSubmitPayloadV1>, ProviderSubmitProjectionError> {
        let context = lease.context();
        if lease.intent.provider_id != PROVIDER_ID
            || context.command_schema() != DREAMINA_SUBMIT_COMMAND_SCHEMA
            || context.adapter_revision() != ADAPTER_REVISION
        {
            return Err(ProviderSubmitProjectionError::ContractMismatch);
        }
        project_submit_command(
            lease.command_json(),
            context.command_hash(),
            i32::try_from(lease.intent.output_index)
                .map_err(|_| ProviderSubmitProjectionError::OutputOutOfRange)?,
            Some(
                i32::try_from(lease.intent.output_total)
                    .map_err(|_| ProviderSubmitProjectionError::OutputOutOfRange)?,
            ),
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum DreaminaCliCodecConfigError {
    #[error("Dreamina CLI runtime binding is invalid")]
    InvalidRuntimeBinding,
}

#[derive(Debug, thiserror::Error)]
pub enum DreaminaCliSubmitRuntimeConfigError {
    #[error("Dreamina submit runtime profile does not match the compiled adapter")]
    ProfileMismatch,
    #[error("Dreamina submit account-home capability is invalid")]
    AccountHome(#[source] ProviderAccountHomeCapabilityError),
    #[error("Dreamina submit process policy is invalid")]
    Policy(#[source] image_provider_dreamina_cli::DreaminaCliPolicyError),
}

fn project_submit_command(
    source_command: &serde_json::Value,
    source_command_sha256: &str,
    output_index: i32,
    expected_output_total: Option<i32>,
) -> Result<SingleOutputCommand<DreaminaSubmitPayloadV1>, ProviderSubmitProjectionError> {
    let source_bytes = serde_json::to_vec(source_command)
        .map_err(|_| ProviderSubmitProjectionError::InvalidSourceCommand)?;
    let request = parse_submit_command(&source_bytes)
        .map_err(|_| ProviderSubmitProjectionError::InvalidSourceCommand)?;
    let output_index =
        u32::try_from(output_index).map_err(|_| ProviderSubmitProjectionError::OutputOutOfRange)?;
    let output_total = u32::from(request.output_count());
    if let Some(expected) = expected_output_total
        && u32::try_from(expected).ok() != Some(output_total)
    {
        return Err(ProviderSubmitProjectionError::OutputOutOfRange);
    }
    let output = OutputSlot::new(output_index, output_total)
        .map_err(|_| ProviderSubmitProjectionError::OutputOutOfRange)?;
    let payload = if is_native_image_batch_command(&source_bytes)
        .map_err(|_| ProviderSubmitProjectionError::InvalidSourceCommand)?
    {
        if output_index != 0 {
            return Err(ProviderSubmitProjectionError::OutputOutOfRange);
        }
        let batch = parse_native_image_batch_command(&source_bytes)
            .map_err(|_| ProviderSubmitProjectionError::InvalidSourceCommand)?;
        DreaminaSubmitPayloadV1::new_native_image_batch(source_command_sha256, batch)
    } else {
        DreaminaSubmitPayloadV1::new(source_command_sha256, request.into_single_output())
    }
    .map_err(|_| ProviderSubmitProjectionError::InvalidSourceCommand)?;
    SingleOutputCommand::new(output, payload)
        .map_err(|_| ProviderSubmitProjectionError::InvalidSourceCommand)
}

pub(crate) fn command_to_gated(
    command: &CommandSpec,
    executable_sha256: [u8; 32],
) -> Result<GatedCliCommand, ProviderFailure> {
    if command.output().is_some() {
        return Err(no_effect_failure("dreamina_submit_output_contract_invalid"));
    }
    let arguments = command
        .arguments()
        .iter()
        .map(|value| {
            value
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| no_effect_failure("dreamina_submit_command_non_utf8"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let environment = command
        .environment()
        .iter()
        .map(|(name, value)| {
            let name = name
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| no_effect_failure("dreamina_submit_command_non_utf8"))?;
            let value = value
                .to_str()
                .map(str::to_owned)
                .ok_or_else(|| no_effect_failure("dreamina_submit_command_non_utf8"))?;
            Ok((name, value))
        })
        .collect::<Result<BTreeMap<_, _>, ProviderFailure>>()?;
    GatedCliCommand::new(
        command.executable().path(),
        hex::encode(executable_sha256),
        command.working_directory().path(),
        arguments,
        environment,
        command.stdin_bytes().to_vec(),
        command.wall_timeout(),
        command.termination_grace(),
    )
    .map_err(|_| no_effect_failure("dreamina_submit_command_invalid"))
}

fn receipt_failure(error: ReceiptError, stdout: &[u8]) -> ProviderFailure {
    let code = match error {
        ReceiptError::GenerationFailed { ref reason }
            if compliance_confirmation_required(reason)
                && compliance_refusal_has_no_result(stdout) =>
        {
            return no_effect_failure("dreamina_compliance_confirmation_required");
        }
        ReceiptError::GenerationFailed { .. } if concurrency_refusal_has_no_result(stdout) => {
            return no_effect_failure("dreamina_concurrency_limit_exceeded");
        }
        ReceiptError::GenerationFailed { .. } => "dreamina_submit_rejected",
        ReceiptError::InputTooLarge { .. } => "dreamina_submit_receipt_too_large",
        ReceiptError::InvalidJson(_)
        | ReceiptError::MissingStatus
        | ReceiptError::UnknownStatus(_)
        | ReceiptError::EmptySubmitId
        | ReceiptError::InvalidSubmitId => "dreamina_submit_receipt_invalid",
    };
    unknown_failure(code)
}

fn concurrency_refusal_has_no_result(stdout: &[u8]) -> bool {
    // CLI 1.4.21 allocates submit_id locally before the API can refuse admission.
    // Only the complete observed 1310 response proves non-acceptance, not an ID
    // or a concurrency keyword in an arbitrary diagnostic.
    let Ok(serde_json::Value::Object(receipt)) = serde_json::from_slice(stdout) else {
        return false;
    };
    let Some(reason) = receipt
        .get("fail_reason")
        .and_then(serde_json::Value::as_str)
    else {
        return false;
    };
    let Some(trace) =
        reason.strip_prefix("api error: ret=1310, message=ExceedConcurrencyLimit, logid=")
    else {
        return false;
    };
    receipt
        .get("gen_status")
        .and_then(serde_json::Value::as_str)
        == Some("fail")
        && !trace.is_empty()
        && trace.len() <= 64
        && trace.bytes().all(|b| b.is_ascii_alphanumeric())
        && compliance_refusal_has_no_result(stdout)
}

fn compliance_confirmation_required(reason: &str) -> bool {
    // Only this explicit pre-acceptance refusal establishes that no generation
    // was accepted. Other failed receipts can follow an accepted, billable task.
    reason == "AigcComplianceConfirmationRequired"
        || reason
            .strip_prefix("api error: ret=4010,")
            .is_some_and(|message| {
                message.contains("aigc compliance confirmation required")
                    || message.contains("AigcComplianceConfirmationRequired")
            })
}

fn compliance_refusal_has_no_result(stdout: &[u8]) -> bool {
    // The CLI's failure shape contains a local submit_id before acceptance.
    // Do not infer no effect if a result or an unrecognized acceptance field
    // contradicts that refusal. Parsing is already bounded by parse_receipt.
    let Ok(serde_json::Value::Object(receipt)) = serde_json::from_slice(stdout) else {
        return false;
    };
    receipt.iter().all(|(field, value)| match field.as_str() {
        "submit_id" | "gen_status" | "fail_reason" | "guidance" | "logid" | "prompt" => true,
        "result_json" => value.is_null() || value.as_object().is_some_and(|value| value.is_empty()),
        _ => false,
    })
}

fn no_effect_failure(code: &str) -> ProviderFailure {
    ProviderFailure::new(
        ProviderFailureClass::Permanent,
        code,
        EffectCertainty::NoRemoteEffect,
        RetryDirective::Never,
    )
    .expect("static Dreamina provider failure must be valid")
}

fn unknown_failure(code: &str) -> ProviderFailure {
    ProviderFailure::new(
        ProviderFailureClass::Ambiguous,
        code,
        EffectCertainty::UnknownRemoteEffect,
        RetryDirective::Never,
    )
    .expect("static Dreamina provider failure must be valid")
}

fn valid_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

pub(crate) fn dreamina_input_files(
    request: &DreaminaSubmitRequestV1,
    inputs: &[ExecutorInputObject],
) -> Result<Vec<GatedCliInputFile>, ProviderFailure> {
    let expected = request.staged_inputs();
    if expected.len() != inputs.len() {
        return Err(no_effect_failure("dreamina_submit_input_manifest_invalid"));
    }
    let mut kind_indices = [0_usize; 3];
    expected
        .into_iter()
        .zip(inputs)
        .enumerate()
        .map(|(position, (expected, input))| {
            let (role, kind_index) = match expected.kind {
                StagedInputKindV1::Image => ("image", 0),
                StagedInputKindV1::Video => ("video", 1),
                StagedInputKindV1::Audio => ("audio", 2),
            };
            if input.role() != role
                || usize::from(input.index()) != position
                || expected.index != kind_indices[kind_index]
                || expected.sha256 != input.blob().sha256_hex
            {
                return Err(no_effect_failure("dreamina_submit_input_manifest_invalid"));
            }
            kind_indices[kind_index] += 1;
            match expected.kind {
                StagedInputKindV1::Image => {
                    let (width, height) = expected.dimensions.ok_or_else(|| {
                        no_effect_failure("dreamina_submit_input_manifest_invalid")
                    })?;
                    GatedCliInputFile::image(expected.filename, 32 * 1024 * 1024, width, height)
                }
                StagedInputKindV1::Video => GatedCliInputFile::video(
                    expected.filename,
                    256 * 1024 * 1024,
                    expected.duration_ms.ok_or_else(|| {
                        no_effect_failure("dreamina_submit_input_manifest_invalid")
                    })?,
                ),
                StagedInputKindV1::Audio => {
                    if !matches!(input.media_type(), "audio/mpeg" | "audio/wav") {
                        return Err(no_effect_failure("dreamina_submit_input_manifest_invalid"));
                    }
                    GatedCliInputFile::audio(
                        expected.filename,
                        32 * 1024 * 1024,
                        expected.duration_ms.ok_or_else(|| {
                            no_effect_failure("dreamina_submit_input_manifest_invalid")
                        })?,
                    )
                }
            }
        })
        .collect()
}

fn request_matches_context(
    request: &DreaminaSubmitRequestV1,
    context: &ProviderExecutionContext,
) -> bool {
    request_matches_platform(request, context.operation_id(), context.model())
}

fn request_matches_platform(
    request: &DreaminaSubmitRequestV1,
    operation_id: &str,
    model: &str,
) -> bool {
    match request {
        DreaminaSubmitRequestV1::TextToImage(request) => {
            operation_id == "images.generations"
                && model
                    .strip_prefix("dreamina-image-")
                    .is_some_and(|version| version == request.model().as_str())
        }
        DreaminaSubmitRequestV1::TextToVideo(request) => {
            operation_id == "videos.generations" && model == request.model().as_str()
        }
        DreaminaSubmitRequestV1::ImageToImage(request) => {
            operation_id == "images.generations"
                && model
                    .strip_prefix("dreamina-image-")
                    .is_some_and(|version| version == request.parameters().model().as_str())
        }
        DreaminaSubmitRequestV1::ImageUpscale(_) => {
            operation_id == "images.generations" && model == "dreamina-image-image_upscale"
        }
        DreaminaSubmitRequestV1::ImageToVideo(request) => {
            operation_id == "videos.generations" && model == request.options().model().as_str()
        }
        DreaminaSubmitRequestV1::FramesToVideo(request) => {
            operation_id == "videos.generations" && model == request.options().model().as_str()
        }
        DreaminaSubmitRequestV1::MultimodalToVideo(request) => {
            operation_id == "videos.generations" && model == request.model().as_str()
        }
        DreaminaSubmitRequestV1::MultiframeToVideo(_) => {
            operation_id == "videos.generations" && model == "multiframe2video"
        }
    }
}

fn dreamina_operation(operation_id: &str) -> Option<&'static OperationDescriptor> {
    match operation_id {
        "images.generations" => Some(&DREAMINA_IMAGE_GENERATION_OPERATION_V1),
        "videos.generations" => Some(&DREAMINA_VIDEO_GENERATION_OPERATION_V1),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

    use image_cli_runtime::WorkingDirectory;
    use image_provider_dreamina_cli::{
        ImageModelVersion, ImageRatio, ImageResolution, TextToImageRequestV1, TextToVideoRequestV1,
        VideoModelVersion, VideoRatio, VideoResolution,
    };
    use image_provider_sdk::EffectCertainty;
    use sha2::{Digest, Sha256};
    use tempfile::TempDir;

    use super::*;
    use crate::executor::ExecutorExecutionProfile;

    #[test]
    fn projects_the_pinned_policy_into_a_gated_command() {
        let fixture = Fixture::new();
        let request = fixture.request();
        let workspace = fixture.attempt_workspace();
        let projected = fixture.codec.project_request(&request, &workspace).unwrap();
        let rendered = format!("{projected:?}");

        assert!(rendered.contains("text2image"));
        assert!(rendered.contains("--poll=0"));
        assert!(rendered.contains("HOME"));
        assert!(rendered.contains("TMPDIR"));
        assert!(rendered.contains(&fixture.executable_sha256));
    }

    #[test]
    fn normal_material_projection_does_not_change_operator_historical_argv() {
        let fixture = Fixture::new();
        let workspace = fixture.attempt_workspace();
        let bytes = b"frozen synthetic media";
        let path = workspace.path().join("input-0.png");
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let request = image_provider_dreamina_cli::MultimodalToVideoRequestV1::new(
            vec![
                image_provider_dreamina_cli::StagedImageV1::new(
                    "input-0.png",
                    hex::encode(Sha256::digest(bytes)),
                    1600,
                    900,
                )
                .unwrap(),
            ],
            vec![],
            vec![],
            "--audio",
            VideoModelVersion::Seedance2_0,
            VideoRatio::R16x9,
            6,
            VideoResolution::P720,
        )
        .unwrap();
        let request: DreaminaSubmitRequestV1 = request.into();
        let command = SingleOutputCommand::new(
            OutputSlot::new(0, 1).unwrap(),
            DreaminaSubmitPayloadV1::new(&"a".repeat(64), request.clone()).unwrap(),
        )
        .unwrap();
        let operator = fixture.codec.project_request(&request, &workspace).unwrap();
        let normal =
            submit_recovery::project_normal_material_paths(operator.clone(), &command, &workspace)
                .unwrap();
        assert_eq!(operator.arguments()[2], "input-0.png");
        assert_eq!(normal.arguments()[2], path.to_str().unwrap());
        assert_eq!(
            fixture.codec.project_request(&request, &workspace).unwrap(),
            operator
        );
        // Projection still checks frozen SHA; absolute transport paths cannot
        // admit another input's bytes even when all prompt parameters match.
        fs::write(&path, b"different synthetic media").unwrap();
        assert!(fixture.codec.project_request(&request, &workspace).is_err());
    }

    #[test]
    fn projects_frozen_source_json_into_the_typed_submit_command() {
        let source = serde_json::json!({
            "operation": "text2image",
            "schema_version": 1,
            "prompt": "a red fox",
            "model_version": "5.0",
            "ratio": "16:9",
            "resolution_type": "2k",
            "generate_num": 1,
            "poll": 0
        });
        let command = project_submit_command(&source, &"a".repeat(64), 0, Some(1)).unwrap();

        assert_eq!(command.schema_id(), DREAMINA_SUBMIT_COMMAND_SCHEMA);
        assert_eq!(command.adapter_revision(), ADAPTER_REVISION);
        assert_eq!(command.output(), OutputSlot::new(0, 1).unwrap());
        assert_eq!(
            parse_submit_command(command.canonical_payload()).unwrap(),
            DreaminaSubmitRequestV1::TextToImage(
                TextToImageRequestV1::new(
                    "a red fox",
                    ImageModelVersion::V5_0,
                    ImageRatio::R16x9,
                    ImageResolution::K2,
                    1,
                )
                .unwrap()
            )
        );
    }

    #[test]
    fn frozen_submit_projection_rejects_invalid_source_and_output() {
        assert_eq!(
            project_submit_command(
                &serde_json::json!({"operation": "unknown"}),
                &"a".repeat(64),
                0,
                Some(1)
            ),
            Err(ProviderSubmitProjectionError::InvalidSourceCommand)
        );
        let source = serde_json::json!({
            "operation": "text2image",
            "schema_version": 1,
            "prompt": "a red fox",
            "model_version": "5.0",
            "ratio": "1:1",
            "resolution_type": "2k",
            "generate_num": 1,
            "poll": 0
        });
        assert_eq!(
            project_submit_command(&source, &"a".repeat(64), 1, Some(1)),
            Err(ProviderSubmitProjectionError::OutputOutOfRange)
        );
    }

    #[test]
    fn native_batch_projection_keeps_full_count_and_only_allows_leader() {
        for count in [2, 10] {
            let source = serde_json::json!({
                "operation": "text2image",
                "schema_version": 2,
                "prompt": "a red fox",
                "model_version": "5.0",
                "ratio": "1:1",
                "resolution_type": "2k",
                "generate_num": count,
                "poll": 0
            });
            let command = project_submit_command(&source, &"a".repeat(64), 0, Some(count)).unwrap();
            assert_eq!(command.output(), OutputSlot::new(0, count as u32).unwrap());
            assert!(is_native_image_batch_command(command.canonical_payload()).unwrap());
            assert_eq!(
                parse_submit_command(command.canonical_payload())
                    .unwrap()
                    .output_count(),
                count as u8
            );
            // Recovery reconstructs exactly the same paid command identity.
            let recovered =
                project_submit_command(&source, &"a".repeat(64), 0, Some(count)).unwrap();
            assert_eq!(command, recovered);
            for follower in 1..count {
                assert_eq!(
                    project_submit_command(&source, &"a".repeat(64), follower, Some(count)),
                    Err(ProviderSubmitProjectionError::OutputOutOfRange)
                );
            }
        }
    }

    #[test]
    fn historical_v1_batch_keeps_independent_single_output_projection() {
        let source = serde_json::json!({
            "operation": "text2image",
            "schema_version": 1,
            "prompt": "a red fox",
            "model_version": "5.0",
            "ratio": "1:1",
            "resolution_type": "2k",
            "generate_num": 2,
            "poll": 0
        });
        for index in 0..2 {
            let command = project_submit_command(&source, &"a".repeat(64), index, Some(2)).unwrap();
            assert_eq!(command.output(), OutputSlot::new(index as u32, 2).unwrap());
            assert!(!is_native_image_batch_command(command.canonical_payload()).unwrap());
            assert_eq!(
                parse_submit_command(command.canonical_payload())
                    .unwrap()
                    .output_count(),
                1
            );
        }
    }

    #[test]
    fn accepted_receipt_maps_to_the_frozen_submission() {
        let submission_id = Uuid::new_v4();
        let pending = DreaminaCliSubmitCodecV1::decode_for_submission(
            submission_id,
            br#"{"submit_id":"dreamina-task-1","gen_status":"querying"}"#,
        )
        .unwrap();

        assert_eq!(pending.operation().provider_id(), PROVIDER_ID);
        assert_eq!(
            pending.operation().submission_id(),
            submission_id.to_string()
        );
        assert_eq!(pending.operation().operation_id(), "dreamina-task-1");
        assert_eq!(pending.next_poll_after_ms(), Some(DEFAULT_POLL_AFTER_MS));
    }

    #[test]
    fn malformed_or_failed_receipts_remain_unknown_effect() {
        for receipt in [
            br#"{"gen_status":"success"}"#.as_slice(),
            br#"{"gen_status":"fail","fail_reason":"denied"}"#.as_slice(),
            br#"{"gen_status":"fail","fail_reason":"api error: ret=4010, message=other rejection"}"#.as_slice(),
            br#"{"gen_status":"fail","fail_reason":"api error: ret=40100, message=aigc compliance confirmation required"}"#.as_slice(),
            br#"{"gen_status":"fail","fail_reason":"api error: ret=4001, message=AigcComplianceConfirmationRequired"}"#.as_slice(),
            br#"{"gen_status":"fail","fail_reason":"transport failed: aigc compliance confirmation required"}"#.as_slice(),
        ] {
            let failure = DreaminaCliSubmitCodecV1::decode_for_submission(Uuid::new_v4(), receipt)
                .unwrap_err();
            assert_eq!(failure.effect(), EffectCertainty::UnknownRemoteEffect);
            assert_eq!(failure.retry(), RetryDirective::Never);
        }
    }

    #[test]
    fn compliance_refusal_is_terminal_without_reusing_the_local_submit_id() {
        for reason in [
            "api error: ret=4010, message=rejected, aigc compliance confirmation required, logid=redacted",
            "api error: ret=4010, message=AigcComplianceConfirmationRequired",
            "AigcComplianceConfirmationRequired",
        ] {
            let receipt = serde_json::to_vec(&serde_json::json!({
                // The CLI allocates this ID before upstream acceptance.
                "submit_id": "local-cli-task-only",
                "gen_status": "fail",
                "fail_reason": reason,
                "guidance": "Confirm on Dreamina Web",
                "logid": "local-log-id",
                "prompt": "neutral fixture",
            }))
            .unwrap();
            let failure = DreaminaCliSubmitCodecV1::decode_for_submission(Uuid::new_v4(), &receipt)
                .unwrap_err();
            assert_eq!(failure.code(), "dreamina_compliance_confirmation_required");
            assert_eq!(failure.class(), ProviderFailureClass::Permanent);
            assert_eq!(failure.effect(), EffectCertainty::NoRemoteEffect);
            assert_eq!(failure.retry(), RetryDirective::Never);
            assert!(!failure.to_string().contains(reason));
        }
    }

    #[test]
    fn compliance_refusal_with_result_or_acceptance_evidence_remains_unknown() {
        for evidence in [
            serde_json::json!({"result_json": {"videos": [{"video_url": "https://example.test/result.mp4"}]}}),
            serde_json::json!({"result_json": {"images": []}}),
            serde_json::json!({"result_json": []}),
            serde_json::json!({"remote_operation_id": "accepted-task"}),
            serde_json::json!({"provider_request_id": "accepted-request"}),
            serde_json::json!({"video_url": "https://example.test/result.mp4"}),
            serde_json::json!({"unknown_field": true}),
        ] {
            let mut receipt = serde_json::json!({
                "submit_id": "local-cli-task-only",
                "gen_status": "fail",
                "fail_reason": "api error: ret=4010, aigc compliance confirmation required",
            });
            receipt
                .as_object_mut()
                .unwrap()
                .extend(evidence.as_object().unwrap().clone());
            let failure = DreaminaCliSubmitCodecV1::decode_for_submission(
                Uuid::new_v4(),
                &serde_json::to_vec(&receipt).unwrap(),
            )
            .unwrap_err();
            assert_eq!(failure.code(), "dreamina_submit_rejected");
            assert_eq!(failure.effect(), EffectCertainty::UnknownRemoteEffect);
            assert_eq!(failure.retry(), RetryDirective::Never);
        }
    }

    #[test]
    fn exact_concurrency_refusal_is_terminal_without_retrying_generation() {
        let receipt = serde_json::json!({
            "submit_id": "local-cli-task-only", "gen_status": "fail",
            "fail_reason": "api error: ret=1310, message=ExceedConcurrencyLimit, logid=20261031114521000000000000114E7D0",
            "logid": "20261031114521000000000000114E7D0", "prompt": "neutral fixture",
        });
        let failure = DreaminaCliSubmitCodecV1::decode_for_submission(
            Uuid::new_v4(),
            &serde_json::to_vec(&receipt).unwrap(),
        )
        .unwrap_err();
        assert_eq!(failure.code(), "dreamina_concurrency_limit_exceeded");
        assert_eq!(failure.effect(), EffectCertainty::NoRemoteEffect);
        assert_eq!(failure.retry(), RetryDirective::Never);
        assert!(!failure.to_string().contains("20261031"));

        for reason in [
            "api error: ret=13100, message=ExceedConcurrencyLimit, logid=trace",
            "api error: ret=1310, message=OtherFailure, logid=trace",
            "api error: ret=1310, message=ExceedConcurrencyLimit, logid=",
            "api error: ret=1310, message=ExceedConcurrencyLimit, logid=trace accepted=true",
            "transport failed: ExceedConcurrencyLimit",
        ] {
            let mut invalid = receipt.clone();
            invalid["fail_reason"] = reason.into();
            let failure = DreaminaCliSubmitCodecV1::decode_for_submission(
                Uuid::new_v4(),
                &serde_json::to_vec(&invalid).unwrap(),
            )
            .unwrap_err();
            assert_eq!(failure.effect(), EffectCertainty::UnknownRemoteEffect);
        }
        for evidence in [
            serde_json::json!({"result_json":{"videos":[]}}),
            serde_json::json!({"remote_operation_id":"accepted"}),
            serde_json::json!({"credit_count":60}),
            serde_json::json!({"unknown_acceptance":true}),
        ] {
            let mut invalid = receipt.clone();
            invalid
                .as_object_mut()
                .unwrap()
                .extend(evidence.as_object().unwrap().clone());
            let failure = DreaminaCliSubmitCodecV1::decode_for_submission(
                Uuid::new_v4(),
                &serde_json::to_vec(&invalid).unwrap(),
            )
            .unwrap_err();
            assert_eq!(failure.effect(), EffectCertainty::UnknownRemoteEffect);
        }
    }

    #[test]
    fn runtime_binding_rejects_nil_or_malformed_identity() {
        assert_eq!(
            DreaminaCliRuntimeBindingV1::new(Uuid::nil(), Uuid::new_v4(), "a".repeat(64)),
            Err(DreaminaCliCodecConfigError::InvalidRuntimeBinding)
        );
        assert_eq!(
            DreaminaCliRuntimeBindingV1::new(Uuid::new_v4(), Uuid::new_v4(), "not-a-digest"),
            Err(DreaminaCliCodecConfigError::InvalidRuntimeBinding)
        );
    }

    #[test]
    fn runtime_binding_debug_redacts_credential_authentication_digest() {
        let digest = "a".repeat(64);
        let binding =
            DreaminaCliRuntimeBindingV1::new(Uuid::new_v4(), Uuid::new_v4(), digest.clone())
                .unwrap();
        let rendered = format!("{binding:?}");

        assert!(rendered.contains("[redacted]"));
        assert!(!rendered.contains(&digest));
    }

    #[test]
    fn platform_operation_and_model_mapping_is_strict() {
        let image: DreaminaSubmitRequestV1 = TextToImageRequestV1::new(
            "image",
            ImageModelVersion::V5_0,
            ImageRatio::R1x1,
            ImageResolution::K2,
            1,
        )
        .unwrap()
        .into();
        assert!(request_matches_platform(
            &image,
            "images.generations",
            "dreamina-image-5.0"
        ));
        assert!(!request_matches_platform(
            &image,
            "videos.generations",
            "dreamina-image-5.0"
        ));
        assert!(!request_matches_platform(
            &image,
            "images.generations",
            "dreamina-image-4.7"
        ));

        let video: DreaminaSubmitRequestV1 = TextToVideoRequestV1::new(
            "video",
            VideoModelVersion::Seedance2_0,
            VideoRatio::R16x9,
            4,
            VideoResolution::P720,
        )
        .unwrap()
        .into();
        assert!(request_matches_platform(
            &video,
            "videos.generations",
            "seedance2.0"
        ));
        assert!(!request_matches_platform(
            &video,
            "images.generations",
            "seedance2.0"
        ));
    }

    #[test]
    fn submit_runtime_composition_accepts_only_the_exact_frozen_profile() {
        let fixture = Fixture::new();
        let profile = ProviderRuntimeProfile::new(runtime_profile()).unwrap();
        let capability = ProviderAccountHomeCapability::new(
            PROVIDER_ID,
            profile.credential_pool_id(),
            profile.provider_account_id(),
            profile.credential_ref(),
            profile.credential_revision(),
            profile.credential_auth_sha256(),
            &fixture.account_home,
        )
        .unwrap();
        let codec = DreaminaCliSubmitCodecV1::from_runtime_profile(
            &profile,
            &capability,
            fixture.process_config(),
        )
        .unwrap();
        let projected = codec
            .project_request(&fixture.request(), &fixture.attempt_workspace())
            .unwrap();

        assert!(format!("{projected:?}").contains("text2image"));
    }

    #[test]
    fn submit_runtime_composition_rejects_descriptor_and_account_drift() {
        let fixture = Fixture::new();
        let mut changed = runtime_profile();
        changed.operation_descriptor_sha256_v1 = "f".repeat(64);
        let changed = ProviderRuntimeProfile::new(changed).unwrap();
        let changed_capability = ProviderAccountHomeCapability::new(
            PROVIDER_ID,
            changed.credential_pool_id(),
            changed.provider_account_id(),
            changed.credential_ref(),
            changed.credential_revision(),
            changed.credential_auth_sha256(),
            &fixture.account_home,
        )
        .unwrap();
        assert!(matches!(
            DreaminaCliSubmitCodecV1::from_runtime_profile(
                &changed,
                &changed_capability,
                fixture.process_config(),
            ),
            Err(DreaminaCliSubmitRuntimeConfigError::ProfileMismatch)
        ));

        let profile = ProviderRuntimeProfile::new(runtime_profile()).unwrap();
        let mismatched_capability = ProviderAccountHomeCapability::new(
            PROVIDER_ID,
            profile.credential_pool_id(),
            profile.provider_account_id(),
            profile.credential_ref(),
            profile.credential_revision() + 1,
            profile.credential_auth_sha256(),
            &fixture.account_home,
        )
        .unwrap();
        assert!(matches!(
            DreaminaCliSubmitCodecV1::from_runtime_profile(
                &profile,
                &mismatched_capability,
                fixture.process_config(),
            ),
            Err(DreaminaCliSubmitRuntimeConfigError::AccountHome(
                ProviderAccountHomeCapabilityError::ProfileMismatch
            ))
        ));
    }

    struct Fixture {
        _root: TempDir,
        workspace: std::path::PathBuf,
        account_home: PathBuf,
        executable: PathBuf,
        executable_digest: [u8; 32],
        codec: DreaminaCliSubmitCodecV1,
        executable_sha256: String,
    }

    impl Fixture {
        fn new() -> Self {
            let root = TempDir::new().unwrap();
            let workspace = root.path().join("workspace");
            let account_home = root.path().join("account-home");
            fs::create_dir(&workspace).unwrap();
            fs::create_dir(&account_home).unwrap();
            fs::set_permissions(&workspace, fs::Permissions::from_mode(0o700)).unwrap();
            fs::set_permissions(&account_home, fs::Permissions::from_mode(0o700)).unwrap();
            let executable = root.path().join("dreamina");
            let bytes = b"#!/bin/sh\nprintf '{}'\n";
            fs::write(&executable, bytes).unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o500)).unwrap();
            let digest: [u8; 32] = Sha256::digest(bytes).into();
            let policy = DreaminaCliPolicyV1::new(
                &executable,
                digest,
                WorkingDirectory::new_private(&workspace).unwrap(),
                WorkingDirectory::new_private(&account_home).unwrap(),
                Duration::from_secs(30),
                Duration::from_millis(100),
            )
            .unwrap();
            let binding =
                DreaminaCliRuntimeBindingV1::new(Uuid::new_v4(), Uuid::new_v4(), "a".repeat(64))
                    .unwrap();
            Self {
                _root: root,
                workspace,
                account_home,
                executable,
                executable_digest: digest,
                codec: DreaminaCliSubmitCodecV1::new(policy, binding),
                executable_sha256: hex::encode(digest),
            }
        }

        fn request(&self) -> DreaminaSubmitRequestV1 {
            TextToImageRequestV1::new(
                "a red fox",
                ImageModelVersion::V5_0,
                ImageRatio::R1x1,
                ImageResolution::K2,
                1,
            )
            .unwrap()
            .into()
        }

        fn attempt_workspace(&self) -> WorkingDirectory {
            let attempt = self.workspace.join("attempt");
            fs::create_dir(&attempt).unwrap();
            fs::set_permissions(&attempt, fs::Permissions::from_mode(0o700)).unwrap();
            WorkingDirectory::new_private(attempt).unwrap()
        }

        fn process_config(&self) -> DreaminaCliSubmitProcessConfig {
            DreaminaCliSubmitProcessConfig::new(
                &self.executable,
                self.executable_digest,
                WorkingDirectory::new_private(&self.workspace).unwrap(),
                Duration::from_secs(30),
                Duration::from_millis(100),
            )
        }
    }

    fn runtime_profile() -> ExecutorExecutionProfile {
        let operation = DREAMINA_IMAGE_GENERATION_OPERATION_V1;
        ExecutorExecutionProfile {
            execution_profile_id: Uuid::from_u128(1),
            profile_key: "dreamina-image-test".to_owned(),
            provider_id: PROVIDER_ID.to_owned(),
            command_schema: operation.command_schema.to_owned(),
            operation_id: operation.id.to_owned(),
            operation_descriptor_revision: operation.descriptor_revision.to_owned(),
            operation_descriptor_sha256_v1: operation.canonical_sha256_v1_hex(),
            completion_mode: operation.completion.as_str().to_owned(),
            idempotency_mode: operation.idempotency.as_str().to_owned(),
            adapter_revision: ADAPTER_REVISION.to_owned(),
            credential_pool_id: Uuid::from_u128(2),
            provider_account_id: Uuid::from_u128(3),
            credential_ref: "vault.dreamina.1".to_owned(),
            credential_revision: 1,
            credential_auth_sha256: "c".repeat(64),
            resource_policy_id: Uuid::from_u128(4),
            resource_policy_revision: 1,
            max_concurrency: 2,
        }
    }
}

#[cfg(test)]
mod input_tests;

#[cfg(test)]
mod workflow_identity_tests;
