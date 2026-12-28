//! Canvas-only Seedance models share the frozen Dreamina video payload, but never
//! the legacy executable, OAuth binding or submission path.
use super::*;
use crate::{
    executor::ExecutorInputObject, provider_tasks::GatedCliInputFile,
    providers::dreamina_cli::dreamina_input_files,
};
use image_provider_dreamina_cli::{
    DREAMINA_SUBMIT_COMMAND_SCHEMA, DREAMINA_VIDEO_GENERATION_OPERATION_V1,
    DreaminaSubmitRequestV1, StagedInputKindV1, VideoModelVersion, VideoResolution,
    encode_submit_command, parse_submit_command,
};

pub(super) const VIDEO_EXECUTABLE_SHA256: &str =
    "f2e73c9737523dabf209c84b3c6ba86ea7774daba49101551865f471d0110a83";
pub const CANVAS_VIDEO_MODELS: &[&str] = &["seedance2.6", "seedance2.6flash", "seedance2.5flash"];

pub fn is_canvas_video(model: &str) -> bool {
    CANVAS_VIDEO_MODELS.contains(&model)
}

pub const CANVAS_VIDEO_GENERATION_OPERATION: OperationDescriptor = OperationDescriptor {
    descriptor_revision: "dreamina-canvas/videos.generations/v1",
    official_params: OfficialParamsContract {
        kind: OfficialParamsKind::DreaminaCli,
        schema_id: "dreamina-canvas/seedance-video-v1",
        passthrough_allowed: false,
    },
    ..DREAMINA_VIDEO_GENERATION_OPERATION_V1
};

// Jimeng web list credits per second, 2026-12-19. Exclude temporary discounts.
// This caps vendor spend independently of the customer's published retail rate.
fn credits_per_second(model: VideoModelVersion, resolution: VideoResolution) -> Option<u64> {
    use VideoModelVersion::*;
    use VideoResolution::*;
    match (model, resolution) {
        (Seedance2_6, P720) => Some(26),
        (Seedance2_6, P1080) => Some(64),
        (Seedance2_6, K4) => Some(99),
        (Seedance2_6Flash, P720) => Some(10),
        (Seedance2_6Flash, P1080) => Some(18),
        (Seedance2_5Flash, P480) => Some(9),
        (Seedance2_5Flash, P720) => Some(19),
        _ => None,
    }
}

fn resource_id(submission: Uuid, index: usize) -> Uuid {
    derived_uuid(submission, format!("reference:{index}").as_bytes())
}

fn video_arguments(
    mut args: Vec<String>,
    request: &DreaminaSubmitRequestV1,
    project: Uuid,
    submit: Uuid,
) -> Option<Vec<String>> {
    use DreaminaSubmitRequestV1::*;
    let model = request.video_model()?;
    let vendor = model.canvas_model()?;
    let frame = |options: &image_provider_dreamina_cli::ReferenceVideoOptionsV1| {
        (
            options.ratio(),
            options.resolution(),
            options.duration_seconds(),
        )
    };
    let (mode, prompt, (ratio, resolution, duration)) = match request {
        TextToVideo(r) => (
            "t2v",
            r.prompt(),
            (Some(r.ratio()), r.resolution(), r.duration_seconds()),
        ),
        ImageToVideo(r) => ("first_last_frame", r.options().prompt(), frame(r.options())),
        FramesToVideo(r) => ("first_last_frame", r.options().prompt(), frame(r.options())),
        MultimodalToVideo(r) => (
            "m2v",
            r.prompt(),
            (Some(r.ratio()), r.resolution(), r.duration_seconds()),
        ),
        _ => return None,
    };
    let inputs = request.staged_inputs();
    let input_ms = u64::from(request.canvas_input_video_ms());
    let credits =
        credits_per_second(model, resolution)? * (u64::from(duration) + input_ms.div_ceil(1000));
    args.extend([
        "node".into(),
        "create".into(),
        "video".into(),
        format!("--project-id={project}"),
        format!("--node-id={}", node_id(submit)),
        format!("--update-id={}", derived_uuid(submit, b"update")),
        format!("--mode={mode}"),
        format!("--model={vendor}"),
        format!("--resolution={}", resolution.as_str()),
        format!("--ratio={}", ratio?.as_str()),
        format!("--duration={duration}"),
        "--count=1".into(),
        format!("--prompt={prompt}"),
        format!("--title=Factory {}", model.as_str()),
    ]);
    for index in 0..inputs.len() {
        args.push(format!("--ref=res:{}", resource_id(submit, index)));
    }
    args.extend([
        "--run".into(),
        format!("--submit-id={submit}"),
        format!("--credit-ceiling={credits}"),
    ]);
    Some(args)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Uploaded {
    resource_id: Uuid,
    source_project_id: Option<Uuid>,
    media_type: String,
}

fn upload_matches(bytes: &[u8], project: Uuid, id: Uuid, kind: &str) -> bool {
    response::<Uploaded>(bytes).is_some_and(|upload| {
        upload.resource_id == id
            && upload.source_project_id.is_none_or(|p| p == project)
            && upload.media_type.eq_ignore_ascii_case(kind)
    })
}

pub struct CanvasVideoPayload {
    hash: String,
    request: DreaminaSubmitRequestV1,
}

impl CanonicalCommandPayload for CanvasVideoPayload {
    const SCHEMA_ID: &'static str = DREAMINA_SUBMIT_COMMAND_SCHEMA;
    const ADAPTER_REVISION: &'static str = CANVAS_ADAPTER_REVISION;

    fn source_command_sha256(&self) -> &str {
        &self.hash
    }
    fn into_canonical_bytes(self, _output: OutputSlot) -> Vec<u8> {
        encode_submit_command(self.request)
    }
}

pub(crate) fn project_video(
    source: &serde_json::Value,
    hash: &str,
) -> Result<SingleOutputCommand<CanvasVideoPayload>, ProviderSubmitProjectionError> {
    let invalid = || ProviderSubmitProjectionError::InvalidSourceCommand;
    let request = parse_submit_command(&serde_json::to_vec(source).map_err(|_| invalid())?)
        .map_err(|_| invalid())?;
    if request
        .video_model()
        .and_then(VideoModelVersion::canvas_model)
        .is_none()
    {
        return Err(invalid());
    }
    SingleOutputCommand::new(
        OutputSlot::new(0, 1).map_err(|_| invalid())?,
        CanvasVideoPayload {
            hash: hash.to_owned(),
            request,
        },
    )
    .map_err(|_| invalid())
}

#[derive(Clone)]
pub struct CanvasVideoSubmitCodec {
    config: CanvasCliConfig,
}

impl CanvasVideoSubmitCodec {
    pub fn new(config: CanvasCliConfig) -> Self {
        Self { config }
    }
}

impl<D: ProviderSubmitDriver<Payload = CanvasVideoPayload>> ProviderSubmitProjector<D>
    for CanvasVideoSubmitCodec
{
    fn project_fresh(
        &self,
        lease: &ExecutorSubmissionLease,
        context: &ExecutorLaunchContext,
    ) -> Result<SingleOutputCommand<CanvasVideoPayload>, ProviderSubmitProjectionError> {
        if lease.provider_id != CANVAS_PROVIDER_ID
            || lease.output_index != 0
            || context.output_index() != 0
            || lease.command_hash != context.command_hash()
            || lease.command_schema != DREAMINA_SUBMIT_COMMAND_SCHEMA
            || context.command_schema() != DREAMINA_SUBMIT_COMMAND_SCHEMA
            || lease.adapter_revision != CANVAS_ADAPTER_REVISION
        {
            return Err(ProviderSubmitProjectionError::ContractMismatch);
        }
        project_video(context.command_json(), context.command_hash())
    }

    fn project_recovery(
        &self,
        lease: &ProviderSubmitRecoveryLease,
    ) -> Result<SingleOutputCommand<CanvasVideoPayload>, ProviderSubmitProjectionError> {
        if lease.intent.provider_id != CANVAS_PROVIDER_ID
            || lease.intent.output_index != 0
            || lease.intent.output_total != 1
            || !self
                .config
                .matches(lease.intent.provider_account_id, lease.context())
        {
            return Err(ProviderSubmitProjectionError::ContractMismatch);
        }
        project_video(lease.command_json(), lease.context().command_hash())
    }
}

impl GatedCliSubmitCodec for CanvasVideoSubmitCodec {
    type Payload = CanvasVideoPayload;
    fn provider_id(&self) -> &'static str {
        CANVAS_PROVIDER_ID
    }

    fn input_files(
        &self,
        command: &SingleOutputCommand<Self::Payload>,
        inputs: &[ExecutorInputObject],
    ) -> Result<Vec<GatedCliInputFile>, ProviderFailure> {
        let request = parse_submit_command(command.canonical_payload())
            .map_err(|_| rejected("canvas_video_command_invalid"))?;
        dreamina_input_files(&request, inputs)
    }

    fn command(
        &self,
        intent: &ProviderSubmitIntent,
        context: &ProviderExecutionContext,
        command: &SingleOutputCommand<Self::Payload>,
        workspace: &WorkingDirectory,
    ) -> Result<GatedCliCommand, ProviderFailure> {
        let invalid = || rejected("canvas_video_command_invalid");
        let request = parse_submit_command(command.canonical_payload()).map_err(|_| invalid())?;
        if self.config.media != MediaInputKind::Video
            || intent.provider_id != CANVAS_PROVIDER_ID
            || !self.config.matches(intent.provider_account_id, context)
            || intent.submission_id.is_nil()
            || request.video_model().map(VideoModelVersion::as_str) != Some(context.model())
            || intent.output_index != 0
            || intent.output_total != 1
            || command.output().index() != 0
            || command.output().total() != 1
            || workspace.path().parent() != Some(self.config.workspace.path())
        {
            return Err(rejected("canvas_video_binding_mismatch"));
        }
        let args = video_arguments(
            self.config.arguments(),
            &request,
            self.config.project_id,
            intent.submission_id,
        )
        .ok_or_else(invalid)?;
        GatedCliCommand::new(
            self.config.executable.path(),
            VIDEO_EXECUTABLE_SHA256,
            workspace.path(),
            args,
            self.config.environment(),
            Vec::new(),
            self.config.wall_timeout,
            self.config.termination_grace,
        )
        .map_err(|_| invalid())
    }

    async fn register_inputs(
        &self,
        call: &ProviderSubmitDriverCall<Self::Payload>,
        workspace: &WorkingDirectory,
    ) -> Result<(), ProviderFailure> {
        let failure = || rejected("canvas_material_upload_failed");
        let request =
            parse_submit_command(call.command().canonical_payload()).map_err(|_| failure())?;
        let project = self.config.project_id;
        // This runs only on the fresh path, after digest/geometry checks. Recovery
        // derives exactly the same IDs without uploading or resubmitting anything.
        self.config
            .verify_authenticated()
            .await
            .map_err(|_| failure())?;
        for (index, input) in request.staged_inputs().iter().enumerate() {
            let kind = match input.kind {
                StagedInputKindV1::Image => "image",
                StagedInputKindV1::Video => "video",
                StagedInputKindV1::Audio => "audio",
            };
            let id = resource_id(call.intent().submission_id, index);
            let mut args = self.config.arguments();
            args.extend([
                "resource".into(),
                "upload".into(),
                format!("--project-id={project}"),
                format!("--resource-id={id}"),
                format!("--type={kind}"),
                format!(
                    "--file={}",
                    workspace
                        .path()
                        .join(input.filename)
                        .to_str()
                        .ok_or_else(failure)?
                ),
            ]);
            let result = self
                .config
                .observe(workspace.clone(), args)
                .await
                .map_err(|_| failure())?;
            if !upload_matches(result.stdout.bytes(), project, id, kind) {
                return Err(failure());
            }
        }
        Ok(())
    }

    fn decode_receipt(
        &self,
        intent: &ProviderSubmitIntent,
        _command: &SingleOutputCommand<Self::Payload>,
        stdout: &[u8],
    ) -> Result<PendingOperation, ProviderFailure> {
        validate_submit(stdout, self.config.project_id, intent.submission_id)
            .ok_or_else(|| unknown("canvas_submit_receipt_invalid"))?;
        self.config.pending(intent.submission_id)
    }

    async fn recover_receipt(
        &self,
        call: &ProviderSubmitDriverCall<Self::Payload>,
        evidence: Arc<GatedCliReceiptEvidence>,
    ) -> Result<Option<PendingOperation>, ProviderFailure> {
        recover_canvas_receipt(self, &self.config, call, evidence).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image_provider_dreamina_cli::{
        FramesToVideoRequestV1, MultimodalToVideoRequestV1, ReferenceVideoOptionsV1, StagedImageV1,
        StagedTimedMediaV1, TextToVideoRequestV1, VideoRatio,
    };
    use serde_json::json;

    #[test]
    fn catalogue_matrix_maps_only_real_vendor_ids_and_bounds_credits() {
        use VideoModelVersion::*;
        use VideoResolution::*;
        for (model, vendor, resolution, price) in [
            (Seedance2_6, "seedance_2.6", P720, 26),
            (Seedance2_6, "seedance_2.6", P1080, 64),
            (Seedance2_6, "seedance_2.6", K4, 99),
            (Seedance2_6Flash, "seedance_2.6_flash", P720, 10),
            (Seedance2_6Flash, "seedance_2.6_flash", P1080, 18),
            (Seedance2_5Flash, "seedance_2.5_flash", P480, 9),
            (Seedance2_5Flash, "seedance_2.5_flash", P720, 19),
        ] {
            for duration in [4, 5, 30] {
                let request = DreaminaSubmitRequestV1::from(
                    TextToVideoRequestV1::new(
                        "pan",
                        model,
                        VideoRatio::R9x16,
                        duration,
                        resolution,
                    )
                    .unwrap(),
                );
                let project = Uuid::new_v4();
                let submit = Uuid::new_v4();
                let args = video_arguments(vec![], &request, project, submit).unwrap();
                assert!(args.contains(&format!("--model={vendor}")));
                assert!(
                    args.contains(&format!("--credit-ceiling={}", price * i32::from(duration)))
                );
                assert!(args.contains(&format!("--submit-id={submit}")));
                assert!(args.contains(&"--mode=t2v".into()));
                assert!(!args.iter().any(|a| a.starts_with("--ref")));
                assert_eq!(
                    args,
                    video_arguments(vec![], &request, project, submit).unwrap()
                );
                let value =
                    serde_json::from_slice(&encode_submit_command(request.clone())).unwrap();
                let projected = project_video(&value, &"b".repeat(64)).unwrap();
                assert_eq!(
                    parse_submit_command(projected.canonical_payload()).unwrap(),
                    request
                );
            }
        }
        let legacy =
            TextToVideoRequestV1::new("pan", Seedance2_5, VideoRatio::R16x9, 5, P720).unwrap();
        assert!(video_arguments(vec![], &legacy.into(), Uuid::new_v4(), Uuid::new_v4()).is_none());
    }

    #[test]
    fn frames_keep_order_and_each_upload_is_bound_to_this_submission() {
        let frames = FramesToVideoRequestV1::new(
            StagedImageV1::new("first.jpg", "a".repeat(64), 960, 540).unwrap(),
            StagedImageV1::new("last.jpg", "b".repeat(64), 960, 540).unwrap(),
            ReferenceVideoOptionsV1::new(
                "cut",
                VideoModelVersion::Seedance2_6,
                Some(VideoRatio::R9x16),
                5,
                VideoResolution::P720,
            )
            .unwrap(),
        )
        .unwrap();
        let submit = Uuid::new_v4();
        let project = Uuid::new_v4();
        let args = video_arguments(vec![], &frames.into(), project, submit).unwrap();
        assert!(args.contains(&"--mode=first_last_frame".into()));
        let refs: Vec<_> = args
            .iter()
            .filter_map(|a| a.strip_prefix("--ref=res:"))
            .collect();
        let first = resource_id(submit, 0);
        assert_eq!(
            refs,
            [first.to_string(), resource_id(submit, 1).to_string()]
        );
        assert_ne!(resource_id(submit, 1), first);
        assert_ne!(resource_id(Uuid::new_v4(), 0), first);
        let upload = serde_json::to_vec(&json!({"schemaVersion":"2","ok":true,
            "data":{"resourceId":first,"sourceProjectId":project,"mediaType":"image"}}))
        .unwrap();
        assert!(upload_matches(&upload, project, first, "image"));
        assert!(!upload_matches(&upload, Uuid::new_v4(), first, "image"));
        assert!(!upload_matches(
            &upload,
            project,
            resource_id(submit, 1),
            "image"
        ));
        assert!(!upload_matches(&upload, project, first, "video"));
    }

    #[test]
    fn reference_clips_bill_the_rounded_sum_once_and_audio_is_free() {
        let media = |file: &str, ms| StagedTimedMediaV1::new(file, "a".repeat(64), ms).unwrap();
        let request = DreaminaSubmitRequestV1::from(
            MultimodalToVideoRequestV1::new(
                vec![],
                vec![media("a.mp4", 2001), media("b.mp4", 2500)],
                vec![media("a.wav", 3000)],
                "cut",
                VideoModelVersion::Seedance2_6Flash,
                VideoRatio::R16x9,
                5,
                VideoResolution::P720,
            )
            .unwrap(),
        );
        let args = video_arguments(vec![], &request, Uuid::new_v4(), Uuid::new_v4()).unwrap();
        assert!(args.contains(&"--mode=m2v".into()));
        assert!(args.contains(&"--credit-ceiling=100".into()));
        assert!(args.contains(&"--duration=5".into()));
        assert_eq!(
            args.iter().filter(|a| a.starts_with("--ref=res:")).count(),
            3
        );
        let facts =
            crate::pricing::admission::dreamina_pricing_facts(&request, "dreamina-cli-videos-v1")
                .unwrap();
        assert_eq!(facts.output_billable_units, 10);
        assert_eq!(facts.dimensions["input_video_duration_ms"], "4501");
        assert!(
            crate::pricing::admission::dreamina_pricing_facts(
                &request,
                "volcengine-ark-content-generation-v3"
            )
            .is_err()
        );
    }
}
