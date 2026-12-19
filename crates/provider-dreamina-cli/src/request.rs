use std::{
    ffi::OsString,
    os::unix::ffi::OsStrExt,
    path::{Component, PathBuf},
};

use image_provider_sdk::OpaqueProviderId;
use thiserror::Error;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageModelVersion {
    V3_0,
    V3_1,
    V4_0,
    V4_1,
    V4_5,
    V4_6,
    V4_7,
    V5_0,
    V5_0Pro,
}

impl ImageModelVersion {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V3_0 => "3.0",
            Self::V3_1 => "3.1",
            Self::V4_0 => "4.0",
            Self::V4_1 => "4.1",
            Self::V4_5 => "4.5",
            Self::V4_6 => "4.6",
            Self::V4_7 => "4.7",
            Self::V5_0 => "5.0",
            Self::V5_0Pro => "5.0Pro",
        }
    }

    const fn supports(self, resolution: ImageResolution) -> bool {
        match self {
            Self::V3_0 | Self::V3_1 => {
                matches!(resolution, ImageResolution::K1 | ImageResolution::K2)
            }
            Self::V4_0 | Self::V4_1 | Self::V4_5 | Self::V4_6 | Self::V4_7 | Self::V5_0 => {
                matches!(resolution, ImageResolution::K2 | ImageResolution::K4)
            }
            Self::V5_0Pro => matches!(
                resolution,
                ImageResolution::K1_5 | ImageResolution::K2 | ImageResolution::K4
            ),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageRatio {
    R21x9,
    R16x9,
    R3x2,
    R4x3,
    R1x1,
    R3x4,
    R2x3,
    R9x16,
}

impl ImageRatio {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::R21x9 => "21:9",
            Self::R16x9 => "16:9",
            Self::R3x2 => "3:2",
            Self::R4x3 => "4:3",
            Self::R1x1 => "1:1",
            Self::R3x4 => "3:4",
            Self::R2x3 => "2:3",
            Self::R9x16 => "9:16",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ImageResolution {
    K1,
    K1_5,
    K2,
    K4,
}

impl ImageResolution {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::K1 => "1k",
            Self::K1_5 => "1.5k",
            Self::K2 => "2k",
            Self::K4 => "4k",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoModelVersion {
    Seedance1_0Fast,
    Seedance1_5Pro,
    Seedance2_0,
    Seedance2_0Fast,
    Seedance2_0Vip,
    Seedance2_0FastVip,
    Seedance2_0Mini,
    Seedance2_5,
    Seedance2_5Flash,
    Seedance2_6,
    Seedance2_6Flash,
}

impl VideoModelVersion {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Seedance1_0Fast => "seedance1.0fast",
            Self::Seedance1_5Pro => "seedance1.5pro",
            Self::Seedance2_0 => "seedance2.0",
            Self::Seedance2_0Fast => "seedance2.0fast",
            Self::Seedance2_0Vip => "seedance2.0_vip",
            Self::Seedance2_0FastVip => "seedance2.0fast_vip",
            Self::Seedance2_0Mini => "seedance2.0mini",
            Self::Seedance2_5 => "seedance2.5",
            Self::Seedance2_5Flash => "seedance2.5flash",
            Self::Seedance2_6 => "seedance2.6",
            Self::Seedance2_6Flash => "seedance2.6flash",
        }
    }

    // These models exist in the official Canvas catalogue, not in the legacy generator.
    pub const fn canvas_model(self) -> Option<&'static str> {
        match self {
            Self::Seedance2_5Flash => Some("seedance_2.5_flash"),
            Self::Seedance2_6 => Some("seedance_2.6"),
            Self::Seedance2_6Flash => Some("seedance_2.6_flash"),
            _ => None,
        }
    }

    pub const fn supports_long_video(self) -> bool {
        matches!(self, Self::Seedance2_5) || self.canvas_model().is_some()
    }

    pub const fn reference_limits(self) -> (usize, usize, usize) {
        match self {
            Self::Seedance2_5 | Self::Seedance2_6 => (30, 10, 50),
            Self::Seedance2_5Flash | Self::Seedance2_6Flash => (10, 5, 20),
            _ => (9, 3, 12),
        }
    }

    pub fn validate_canvas_prompt(self, prompt: &str) -> Result<(), RequestValidationError> {
        // Never let an untrusted prompt read a node or resource from the shared Canvas.
        if self.canvas_model().is_some()
            && (prompt.contains("{{") || prompt.encode_utf16().count() > 15000)
        {
            return Err(RequestValidationError::InvalidPrompt);
        }
        Ok(())
    }

    pub(crate) const fn supports(self, resolution: VideoResolution) -> bool {
        match self {
            Self::Seedance2_5Flash => {
                matches!(resolution, VideoResolution::P480 | VideoResolution::P720)
            }
            Self::Seedance2_6Flash => {
                matches!(resolution, VideoResolution::P720 | VideoResolution::P1080)
            }
            Self::Seedance2_0Vip | Self::Seedance2_6 => matches!(
                resolution,
                VideoResolution::P720 | VideoResolution::P1080 | VideoResolution::K4
            ),
            Self::Seedance2_5 => matches!(
                resolution,
                VideoResolution::P480 | VideoResolution::P720 | VideoResolution::P1080
            ),
            Self::Seedance1_0Fast
            | Self::Seedance1_5Pro
            | Self::Seedance2_0
            | Self::Seedance2_0Fast
            | Self::Seedance2_0FastVip
            | Self::Seedance2_0Mini => {
                matches!(resolution, VideoResolution::P720)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoRatio {
    R1x1,
    R3x4,
    R16x9,
    R4x3,
    R9x16,
    R21x9,
}

impl VideoRatio {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::R1x1 => "1:1",
            Self::R3x4 => "3:4",
            Self::R16x9 => "16:9",
            Self::R4x3 => "4:3",
            Self::R9x16 => "9:16",
            Self::R21x9 => "21:9",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VideoResolution {
    P480,
    P720,
    P1080,
    K4,
}

impl VideoResolution {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::P480 => "480p",
            Self::P720 => "720p",
            Self::P1080 => "1080p",
            Self::K4 => "4k",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextToImageRequestV1 {
    prompt: String,
    model: ImageModelVersion,
    ratio: Option<ImageRatio>,
    width: Option<u32>,
    height: Option<u32>,
    resolution: ImageResolution,
    generate_num: u8,
}

impl TextToImageRequestV1 {
    pub fn new(
        prompt: impl Into<String>,
        model: ImageModelVersion,
        ratio: ImageRatio,
        resolution: ImageResolution,
        generate_num: u8,
    ) -> Result<Self, RequestValidationError> {
        let prompt = validate_prompt(prompt.into())?;
        if !(1..=10).contains(&generate_num) {
            return Err(RequestValidationError::InvalidGenerateNum(generate_num));
        }
        if !model.supports(resolution) {
            return Err(RequestValidationError::UnsupportedImageResolution { model, resolution });
        }
        Ok(Self {
            prompt,
            model,
            ratio: Some(ratio),
            width: None,
            height: None,
            resolution,
            generate_num,
        })
    }

    pub fn new_custom(
        prompt: impl Into<String>,
        model: ImageModelVersion,
        width: u32,
        height: u32,
        resolution: ImageResolution,
        generate_num: u8,
    ) -> Result<Self, RequestValidationError> {
        let prompt = validate_prompt(prompt.into())?;
        if !(1..=10).contains(&generate_num) {
            return Err(RequestValidationError::InvalidGenerateNum(generate_num));
        }
        if !model.supports(resolution) {
            return Err(RequestValidationError::UnsupportedImageResolution { model, resolution });
        }
        if matches!(model, ImageModelVersion::V3_0 | ImageModelVersion::V3_1)
            && resolution != ImageResolution::K2
        {
            return Err(RequestValidationError::UnsupportedCustomImageResolution);
        }
        validate_custom_dimensions(width, height, resolution)?;
        Ok(Self {
            prompt,
            model,
            ratio: None,
            width: Some(width),
            height: Some(height),
            resolution,
            generate_num,
        })
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn model(&self) -> ImageModelVersion {
        self.model
    }

    pub fn ratio(&self) -> Option<ImageRatio> {
        self.ratio
    }

    pub fn width(&self) -> Option<u32> {
        self.width
    }

    pub fn height(&self) -> Option<u32> {
        self.height
    }

    pub fn resolution(&self) -> ImageResolution {
        self.resolution
    }

    pub fn generate_num(&self) -> u8 {
        self.generate_num
    }

    pub(crate) fn into_single_output(mut self) -> Self {
        self.generate_num = 1;
        self
    }

    pub fn to_argv(&self) -> Vec<OsString> {
        let mut arguments = vec![
            "text2image".into(),
            "--prompt".into(),
            self.prompt.clone().into(),
            "--model_version".into(),
            self.model.as_str().into(),
            "--resolution_type".into(),
            self.resolution.as_str().into(),
            "--generate_num".into(),
            self.generate_num.to_string().into(),
            "--poll=0".into(),
        ];
        match (self.ratio, self.width, self.height) {
            (Some(ratio), None, None) => {
                arguments.splice(5..5, [OsString::from("--ratio"), ratio.as_str().into()]);
            }
            (None, Some(width), Some(height)) => {
                arguments.splice(
                    5..5,
                    [
                        OsString::from("--width"),
                        width.to_string().into(),
                        OsString::from("--height"),
                        height.to_string().into(),
                    ],
                );
            }
            _ => unreachable!("validated Dreamina image geometry is complete"),
        }
        arguments
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TextToVideoRequestV1 {
    prompt: String,
    model: VideoModelVersion,
    ratio: VideoRatio,
    duration_seconds: u8,
    resolution: VideoResolution,
}

impl TextToVideoRequestV1 {
    pub fn new(
        prompt: impl Into<String>,
        model: VideoModelVersion,
        ratio: VideoRatio,
        duration_seconds: u8,
        resolution: VideoResolution,
    ) -> Result<Self, RequestValidationError> {
        let prompt = validate_prompt(prompt.into())?;
        if matches!(
            model,
            VideoModelVersion::Seedance1_0Fast | VideoModelVersion::Seedance1_5Pro
        ) {
            return Err(RequestValidationError::UnsupportedWorkflowModel);
        }
        model.validate_canvas_prompt(&prompt)?;
        let maximum_duration = if model.supports_long_video() { 30 } else { 15 };
        if !(4..=maximum_duration).contains(&duration_seconds) {
            return Err(RequestValidationError::InvalidVideoDuration(
                duration_seconds,
            ));
        }
        if !model.supports(resolution) {
            return Err(RequestValidationError::UnsupportedVideoResolution { model, resolution });
        }
        Ok(Self {
            prompt,
            model,
            ratio,
            duration_seconds,
            resolution,
        })
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn model(&self) -> VideoModelVersion {
        self.model
    }

    pub fn ratio(&self) -> VideoRatio {
        self.ratio
    }

    pub fn duration_seconds(&self) -> u8 {
        self.duration_seconds
    }

    pub fn resolution(&self) -> VideoResolution {
        self.resolution
    }

    pub fn to_argv(&self) -> Vec<OsString> {
        vec![
            "text2video".into(),
            "--prompt".into(),
            self.prompt.clone().into(),
            "--model_version".into(),
            self.model.as_str().into(),
            "--ratio".into(),
            self.ratio.as_str().into(),
            "--duration".into(),
            self.duration_seconds.to_string().into(),
            "--video_resolution".into(),
            self.resolution.as_str().into(),
            "--poll=0".into(),
        ]
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QueryResultRequestV1 {
    submit_id: OpaqueProviderId,
    download_dir: PathBuf,
    download_media: bool,
}

impl QueryResultRequestV1 {
    pub fn new(
        submit_id: impl Into<String>,
        download_dir: impl Into<PathBuf>,
    ) -> Result<Self, RequestValidationError> {
        let submit_id = submit_id.into();
        if submit_id.trim().is_empty() {
            return Err(RequestValidationError::EmptySubmitId);
        }
        let submit_id = OpaqueProviderId::new(submit_id)
            .map_err(|_| RequestValidationError::InvalidSubmitId)?;

        let download_dir = download_dir.into();
        if download_dir.as_os_str().is_empty() {
            return Err(RequestValidationError::EmptyDownloadDirectory);
        }
        if !download_dir.is_absolute() {
            return Err(RequestValidationError::DownloadDirectoryNotAbsolute);
        }
        if download_dir
            .components()
            .any(|component| component == Component::ParentDir)
            || download_dir.as_os_str().as_bytes().contains(&0)
        {
            return Err(RequestValidationError::InvalidDownloadDirectory);
        }

        Ok(Self {
            submit_id,
            download_dir,
            download_media: true,
        })
    }

    /// Query remote result metadata, using a private directory only for CLI temporary files.
    pub fn query_only(
        submit_id: impl Into<String>,
        workspace_dir: impl Into<PathBuf>,
    ) -> Result<Self, RequestValidationError> {
        let mut request = Self::new(submit_id, workspace_dir)?;
        request.download_media = false;
        Ok(request)
    }

    pub fn submit_id(&self) -> &str {
        self.submit_id.as_str()
    }

    pub fn download_dir(&self) -> &std::path::Path {
        &self.download_dir
    }

    pub fn downloads_media(&self) -> bool {
        self.download_media
    }

    pub fn to_argv(&self) -> Vec<OsString> {
        let mut args = vec![
            "query_result".into(),
            "--submit_id".into(),
            self.submit_id.as_str().into(),
        ];
        if self.download_media {
            args.push("--download_dir".into());
            args.push(self.download_dir.as_os_str().to_owned());
        }
        args
    }
}

#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum RequestValidationError {
    #[error("the selected model does not support this workflow")]
    UnsupportedWorkflowModel,
    #[error("3.0 and 3.1 custom dimensions require resolution_type 2k")]
    UnsupportedCustomImageResolution,
    #[error("staged input filename must be a single safe ASCII basename")]
    InvalidStagedFilename,
    #[error("staged input SHA-256 must be 64 lowercase hexadecimal characters")]
    InvalidStagedSha256,
    #[error("staged image dimensions must be positive")]
    InvalidStagedImageDimensions,
    #[error("staged media duration must be positive")]
    InvalidStagedMediaDuration,
    #[error("input count is outside the supported range for this workflow and model")]
    InvalidInputCount,
    #[error("staged filenames must be unique within a request")]
    DuplicateStagedFilename,
    #[error("reference-frame Seedance 2.5 does not accept an explicit ratio")]
    ReferenceRatioUnsupported,
    #[error("legacy reference-frame ratio must match the first image")]
    ReferenceRatioMismatch,
    #[error("upscaling resolution must be 2k, 4k, or 8k")]
    InvalidUpscaleResolution,
    #[error("multi-frame video requires 720p or 1080p")]
    InvalidMultiframeResolution,
    #[error("multi-frame video needs one transition per adjacent image pair")]
    InvalidTransitionCount,
    #[error("transition durations must be 1000-8000 ms and total at least 2000 ms")]
    InvalidTransitionDuration,
    #[error("each and total duration per video/audio category exceeds the model's limits")]
    UnsupportedReferenceDuration,
    #[error("prompt must contain non-whitespace text")]
    EmptyPrompt,
    #[error("prompt contains a NUL byte")]
    InvalidPrompt,
    #[error("generate_num must be between 1 and 10, got {0}")]
    InvalidGenerateNum(u8),
    #[error("image model {model:?} does not support resolution {resolution:?}")]
    UnsupportedImageResolution {
        model: ImageModelVersion,
        resolution: ImageResolution,
    },
    #[error("custom image dimensions {width}x{height} are invalid for {resolution:?}")]
    InvalidImageDimensions {
        width: u32,
        height: u32,
        resolution: ImageResolution,
    },
    #[error("video duration is outside the selected model's supported range, got {0}")]
    InvalidVideoDuration(u8),
    #[error("video model {model:?} does not support resolution {resolution:?}")]
    UnsupportedVideoResolution {
        model: VideoModelVersion,
        resolution: VideoResolution,
    },
    #[error("submit_id must contain non-whitespace text")]
    EmptySubmitId,
    #[error("submit_id contains control characters")]
    InvalidSubmitId,
    #[error("download directory must not be empty")]
    EmptyDownloadDirectory,
    #[error("download directory must be absolute")]
    DownloadDirectoryNotAbsolute,
    #[error("download directory contains a parent traversal or NUL byte")]
    InvalidDownloadDirectory,
}

pub(crate) fn validate_prompt(prompt: String) -> Result<String, RequestValidationError> {
    if prompt.trim().is_empty() {
        return Err(RequestValidationError::EmptyPrompt);
    }
    if prompt.contains('\0') {
        return Err(RequestValidationError::InvalidPrompt);
    }
    Ok(prompt)
}

fn validate_custom_dimensions(
    width: u32,
    height: u32,
    resolution: ImageResolution,
) -> Result<(), RequestValidationError> {
    let (minimum, maximum, max_pixels) = match resolution {
        ImageResolution::K1 => (512_u32, 2_016_u32, 1_763_584_u64),
        ImageResolution::K1_5 => (972, 2_268, 2_359_296),
        ImageResolution::K2 => (768, 3_072, 4_194_304),
        ImageResolution::K4 => (1_536, 6_240, 16_777_216),
    };
    if !(minimum..=maximum).contains(&width)
        || !(minimum..=maximum).contains(&height)
        || u64::from(width) * u64::from(height) > max_pixels
    {
        return Err(RequestValidationError::InvalidImageDimensions {
            width,
            height,
            resolution,
        });
    }
    Ok(())
}
