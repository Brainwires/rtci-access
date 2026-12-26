//! Thin codec adapter over `rtci-video`, `rtci-audio`, and `rtci-capture`.
//!
//! All video/audio codecs and SIMD crop/zoom scaling live in the upstream `rtci-*`
//! crates (`rtci-video`, `rtci-audio`, `rtci-capture`); this module only adapts
//! ReachMyDevice's BGRA capture input / RGBA viewer output and keeps OpenH264's
//! H.264 decoder hardening (dropping SVC/MVC NAL types 14/15/20 and resetting on
//! mid-stream SPS changes).

use std::borrow::Cow;
use std::time::{Duration, Instant};

use bytes::Bytes;
use openh264::OpenH264API;
use rtci_video::codec::hw::{
    HevcProfile, HwCodec, HwEncoderConfig, open_hardware_encoder, open_hardware_encoder_with_config,
};
#[cfg(target_os = "windows")]
use rtci_video::codec::mediafoundation::{MediaFoundationCodec, MediaFoundationDecoder};
use rtci_video::codec::openh264::{H264Decoder, H264Encoder};
#[cfg(target_os = "macos")]
use rtci_video::codec::videotoolbox::{
    VideoToolboxCodec, VideoToolboxDecoder, VideoToolboxEncoder, VideoToolboxEncoderConfig,
    VideoToolboxH264Profile, VideoToolboxHevcProfile, VideoToolboxInputFormat,
};
use rtci_video::decoder::VideoDecoder as _;
use rtci_video::encoder::VideoEncoder as _;
use rtci_video::picture::{
    I420, MasteringDisplayMetadata, VideoColorSpace, bgra_to_i444, i420_to_p010,
};
use yuv::{
    BufferStoreMut, YuvConversionMode, YuvPlanarImage, YuvPlanarImageMut, YuvRange,
    YuvStandardMatrix, bgra_to_yuv420, yuv420_to_rgba,
};

pub use rtci_capture::{CropRect, Scaler};

/// Audio sample rate (Hz).
#[cfg(feature = "audio")]
pub const AUDIO_SAMPLE_RATE: u32 = rtci_audio::SAMPLE_RATE;
/// Channel count (mono keeps bandwidth and complexity down for v1).
#[cfg(feature = "audio")]
pub const AUDIO_CHANNELS: u16 = 1;
/// Samples per channel in one 20 ms frame at 48 kHz.
#[cfg(feature = "audio")]
pub const AUDIO_FRAME_SAMPLES: usize = rtci_audio::FRAME_20MS;

/// Rebuild the software encoder only when the bitrate target moves more than this fraction.
const BITRATE_REBUILD_THRESHOLD: f32 = 0.35;
/// Minimum wall-clock gap between software H.264 encoder rebuilds.
const REBUILD_MIN_INTERVAL: Duration = Duration::from_secs(4);
/// Minimum relative bitrate change before pushing a live hardware rate-control update.
const HW_BITRATE_UPDATE_THRESHOLD: f32 = 0.05;
/// Minimum wall-clock gap between live hardware bitrate updates (avoids per-frame thrashing).
const HW_BITRATE_MIN_INTERVAL: Duration = Duration::from_millis(500);
/// NAL unit types the decoder never sees (SVC/MVC extensions RMD never sends;
/// cisco/openh264 #4080).
const DROPPED_NAL_TYPES: [u8; 3] = [14, 15, 20];
/// Sequence parameter set NAL type (cisco/openh264 #3925).
const NAL_SPS: u8 = 7;

/// Video codecs ReachMyDevice can negotiate.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VideoCodec {
    #[default]
    H264,
    Av1,
    H265,
}

impl VideoCodec {
    /// Whether this codec can be decoded natively (H.264 yes; AV1 & H.265 are browser-decoded).
    pub fn is_natively_decodable(self) -> bool {
        matches!(self, VideoCodec::H264)
    }

    /// Short wire/label token.
    pub fn as_str(self) -> &'static str {
        match self {
            VideoCodec::H264 => "h264",
            VideoCodec::Av1 => "av1",
            VideoCodec::H265 => "h265",
        }
    }
}

/// Probe whether this host has a working hardware HEVC (H.265) encoder
/// (VideoToolbox on macOS, MediaFoundation on Windows, VA-API/NVENC on Linux).
pub fn has_hardware_hevc() -> bool {
    HevcScreenEncoder::build(
        &EncoderConfig {
            width: 320,
            height: 240,
            fps: 60,
            bitrate_bps: 2_000_000,
            high_profile: true,
        },
        rmd_protocol::QualityMode::Balanced,
        rmd_protocol::ChromaMode::Yuv420,
        false,
    )
    .is_ok()
}

/// Map viewer chroma subsampling + 10-bit HDR preference onto `rtci-video`'s
/// `HevcProfile` (each profile carries a built-in fallback chain down to `Main`).
pub fn requested_hevc_profile(chroma: rmd_protocol::ChromaMode, hdr10: bool) -> HevcProfile {
    match (chroma, hdr10) {
        (rmd_protocol::ChromaMode::Yuv444, true) => HevcProfile::Main44410,
        (rmd_protocol::ChromaMode::Yuv444, false) => HevcProfile::Main444,
        (rmd_protocol::ChromaMode::Yuv420, true) => HevcProfile::Main10,
        (rmd_protocol::ChromaMode::Yuv420, false) => HevcProfile::Main,
    }
}

/// Desired [`VideoColorSpace`] metadata for the requested chroma/HDR mode.
pub fn requested_color_space(
    chroma: rmd_protocol::ChromaMode,
    hdr10: bool,
) -> Option<VideoColorSpace> {
    if hdr10 {
        Some(VideoColorSpace::bt2020_hdr10(Some(
            MasteringDisplayMetadata::hdr10_1000_nits(),
        )))
    } else if chroma == rmd_protocol::ChromaMode::Yuv444 {
        Some(VideoColorSpace::bt709_full())
    } else {
        None
    }
}

/// Encoder settings.
#[derive(Clone, Copy, Debug)]
pub struct EncoderConfig {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    /// Use H.264 High Profile (CABAC + 8x8 transform) when supported by the
    /// hardware encoder and negotiated with the viewer; `false` forces
    /// Constrained Baseline for legacy viewers.
    pub high_profile: bool,
}

impl Default for EncoderConfig {
    fn default() -> Self {
        Self {
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_bps: 8_000_000,
            high_profile: true,
        }
    }
}

/// One encoded video access unit.
#[derive(Clone)]
pub struct EncodedFrame {
    pub data: Bytes,
    pub is_keyframe: bool,
    pub capture_ts_micros: u64,
}

impl std::fmt::Debug for EncodedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EncodedFrame")
            .field("bytes", &self.data.len())
            .field("is_keyframe", &self.is_keyframe)
            .field("capture_ts_micros", &self.capture_ts_micros)
            .finish()
    }
}

/// A decoded frame as tightly-packed RGBA8 (`data.len() == width * height * 4`).
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub data: Bytes,
}

impl std::fmt::Debug for DecodedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DecodedFrame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// A thread-affine video encoder taking BGRA capture frames.
pub trait Encoder {
    fn encode(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        stride: u32,
        capture_ts_micros: u64,
        force_keyframe: bool,
    ) -> anyhow::Result<Option<EncodedFrame>>;

    fn set_target_bitrate(&mut self, bps: u32);

    /// Switch between H.264 High Profile (`true`) and Constrained Baseline
    /// (`false`) to match SDP negotiation. No-op for codecs/backends that don't
    /// distinguish H.264 profiles.
    fn set_h264_high_profile(&mut self, _high: bool) {}

    /// Update quality/latency bias (`Balanced`, `Responsive`, `Crisp`) live.
    fn set_quality_mode(&mut self, _mode: rmd_protocol::QualityMode) {}

    /// Update requested chroma subsampling (`4:2:0` vs `4:4:4` crisp text) and
    /// 10-bit HDR10 (`P010` / HEVC `Main10`) preference live. Backends that do
    /// not support 4:4:4 or 10-bit fall back cleanly to 8-bit 4:2:0 without error.
    fn set_chroma_and_hdr(&mut self, _chroma: rmd_protocol::ChromaMode, _hdr10: bool) {}

    /// Whether the active encoder backend is currently encoding native 4:4:4 chroma.
    fn is_444_active(&self) -> bool {
        false
    }

    /// Whether the active encoder backend is currently encoding true 10-bit HDR10 (`P010`).
    fn is_hdr10_active(&self) -> bool {
        false
    }

    /// Update the encoder's expected frame rate (fps) live so hardware rate
    /// control budgets bits-per-frame accurately when the viewer caps FPS.
    fn set_target_fps(&mut self, _fps: u32) {}
}

/// A thread-affine video decoder returning RGBA8 frames.
pub trait Decoder {
    fn decode(&mut self, annexb: &[u8]) -> anyhow::Result<Option<DecodedFrame>>;
}

/// Construct an encoder for `codec` backed by `rtci-video`.
pub fn new_encoder(codec: VideoCodec, config: EncoderConfig) -> anyhow::Result<Box<dyn Encoder>> {
    match codec {
        VideoCodec::H264 => Ok(Box::new(H264ScreenEncoder::new(config)?)),
        VideoCodec::H265 => Ok(Box::new(HevcScreenEncoder::new(config)?)),
        #[cfg(feature = "av1")]
        VideoCodec::Av1 => Ok(Box::new(Av1ScreenEncoder::new(config)?)),
        #[cfg(not(feature = "av1"))]
        VideoCodec::Av1 => {
            anyhow::bail!("AV1 encode requires building with `--features av1`")
        }
    }
}

/// Construct a decoder for `codec` backed by `rtci-video`.
pub fn new_decoder(codec: VideoCodec) -> anyhow::Result<Box<dyn Decoder>> {
    match codec {
        VideoCodec::H264 => Ok(Box::new(HardenedH264Decoder::new()?)),
        VideoCodec::H265 => anyhow::bail!("H.265 decode is browser-only; native viewers use H.264"),
        VideoCodec::Av1 => anyhow::bail!("AV1 decode is browser-only; native viewers use H.264"),
    }
}

fn bgra_to_i420_buf(
    bgra: &[u8],
    width: u32,
    height: u32,
    stride: u32,
    y_buf: &mut Vec<u8>,
    u_buf: &mut Vec<u8>,
    v_buf: &mut Vec<u8>,
) -> anyhow::Result<(usize, usize)> {
    let w = width as usize;
    let h = height as usize;
    let cw = w.div_ceil(2);
    let ch = h.div_ceil(2);
    y_buf.resize(w * h, 0);
    u_buf.resize(cw * ch, 0);
    v_buf.resize(cw * ch, 0);
    let mut img = YuvPlanarImageMut {
        y_plane: BufferStoreMut::Borrowed(y_buf.as_mut_slice()),
        y_stride: width,
        u_plane: BufferStoreMut::Borrowed(u_buf.as_mut_slice()),
        u_stride: cw as u32,
        v_plane: BufferStoreMut::Borrowed(v_buf.as_mut_slice()),
        v_stride: cw as u32,
        width,
        height,
    };
    bgra_to_yuv420(
        &mut img,
        bgra,
        stride,
        YuvRange::Limited,
        YuvStandardMatrix::Bt601,
        YuvConversionMode::Balanced,
    )
    .map_err(|e| anyhow::anyhow!("bgra->i420: {e:?}"))?;
    Ok((w, cw))
}

enum H264EncBackend {
    /// macOS Apple VideoToolbox taking 32-bit BGRA directly (hardware RGB→NV12 + H.264 encode).
    #[cfg(target_os = "macos")]
    VideoToolboxBgra(VideoToolboxEncoder),
    /// Platform hardware encoder (Windows Media Foundation QSV/AMF/NVENC, Linux NVENC/VA-API).
    Hardware(Box<dyn rtci_video::encoder::VideoEncoder>),
    /// Software OpenH264 fallback (`CameraVideoRealTime`, 3.6–6.5× faster than `ScreenContentRealTime`).
    Software(Box<H264Encoder>),
}

impl H264EncBackend {
    fn is_hardware(&self) -> bool {
        !matches!(self, Self::Software(_))
    }

    fn name(&self) -> &str {
        match self {
            #[cfg(target_os = "macos")]
            Self::VideoToolboxBgra(e) => e.implementation_name(),
            Self::Hardware(e) => e.implementation_name(),
            Self::Software(e) => e.implementation_name(),
        }
    }
}

struct H264ScreenEncoder {
    backend: H264EncBackend,
    cfg: EncoderConfig,
    quality_mode: rmd_protocol::QualityMode,
    chroma_mode: rmd_protocol::ChromaMode,
    hdr10: bool,
    pending_bitrate_bps: u32,
    pending_fps: u32,
    pending_high_profile: bool,
    pending_quality_mode: rmd_protocol::QualityMode,
    pending_chroma_mode: rmd_protocol::ChromaMode,
    pending_hdr10: bool,
    last_rebuild: Instant,
    y_buf: Vec<u8>,
    u_buf: Vec<u8>,
    v_buf: Vec<u8>,
}

/// Quality-floor QP cap for VideoToolbox (`1..=51`, lower = sharper text/edges).
///
/// NOTE: On macOS VideoToolbox, setting `MaxAllowedFrameQP` overrides
/// `AverageBitRate` on complex/scrolling frames, causing large IDR bursts even
/// when GCC or the user capped bitrate lower. Only enforce QP=30 in `Crisp`
/// mode and QP=40 in `Balanced`; leave it unrestricted (`None`, full range up
/// to QP 51) in `Responsive` mode so the encoder sacrifices visual sharpness
/// (just like WebRTC's real-time rate controller) instead of bursting and
/// adding seconds of latency.
#[cfg(target_os = "macos")]
fn vt_max_frame_qp(mode: rmd_protocol::QualityMode) -> Option<u32> {
    match mode {
        rmd_protocol::QualityMode::Crisp => Some(30),
        rmd_protocol::QualityMode::Balanced => Some(40),
        rmd_protocol::QualityMode::Responsive => None,
    }
}

impl H264ScreenEncoder {
    fn build_software(cfg: &EncoderConfig) -> anyhow::Result<H264EncBackend> {
        let enc = H264Encoder::with_api(
            OpenH264API::from_source(),
            cfg.width,
            cfg.height,
            cfg.fps,
            cfg.bitrate_bps,
        )
        .map_err(|e| anyhow::anyhow!("openh264 encoder init: {e}"))?;
        Ok(H264EncBackend::Software(Box::new(enc)))
    }

    fn build(
        cfg: &EncoderConfig,
        quality_mode: rmd_protocol::QualityMode,
    ) -> anyhow::Result<H264EncBackend> {
        #[cfg(target_os = "macos")]
        {
            let profile = if cfg.high_profile {
                VideoToolboxH264Profile::High
            } else {
                VideoToolboxH264Profile::ConstrainedBaseline
            };
            let max_qp = vt_max_frame_qp(quality_mode);
            let prioritize_speed = !matches!(quality_mode, rmd_protocol::QualityMode::Crisp);
            let mut vt_cfg = VideoToolboxEncoderConfig::new(
                VideoToolboxCodec::H264,
                cfg.width,
                cfg.height,
                cfg.fps,
                cfg.bitrate_bps,
            )
            .with_input_format(VideoToolboxInputFormat::Bgra)
            .with_h264_profile(profile)
            .with_prioritize_encoding_speed_over_quality(prioritize_speed);
            if let Some(qp) = max_qp {
                vt_cfg = vt_cfg.with_max_frame_qp(qp);
            }
            match VideoToolboxEncoder::with_config(vt_cfg) {
                Ok(enc) => {
                    tracing::info!(
                        backend = enc.implementation_name(),
                        width = cfg.width,
                        height = cfg.height,
                        fps = cfg.fps,
                        bitrate_bps = cfg.bitrate_bps,
                        high_profile = cfg.high_profile,
                        quality_mode = ?quality_mode,
                        max_frame_qp = ?max_qp,
                        prioritize_speed,
                        "H.264 encoder initialized (direct BGRA hardware path)"
                    );
                    return Ok(H264EncBackend::VideoToolboxBgra(enc));
                }
                Err(e) => {
                    tracing::warn!("VideoToolbox BGRA init failed ({e}); trying fallback");
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = quality_mode;

        match open_hardware_encoder(
            HwCodec::H264,
            cfg.width,
            cfg.height,
            cfg.fps,
            cfg.bitrate_bps,
        ) {
            Ok((hw_kind, enc)) => {
                tracing::info!(
                    backend = enc.implementation_name(),
                    hw = ?hw_kind,
                    width = cfg.width,
                    height = cfg.height,
                    fps = cfg.fps,
                    bitrate_bps = cfg.bitrate_bps,
                    "H.264 hardware encoder initialized"
                );
                return Ok(H264EncBackend::Hardware(enc));
            }
            Err(e) => {
                tracing::debug!(
                    "no hardware H.264 encoder available ({e}); using software OpenH264"
                );
            }
        }

        let sw = Self::build_software(cfg)?;
        tracing::info!(
            backend = sw.name(),
            width = cfg.width,
            height = cfg.height,
            fps = cfg.fps,
            bitrate_bps = cfg.bitrate_bps,
            "H.264 software encoder initialized"
        );
        Ok(sw)
    }

    fn new(cfg: EncoderConfig) -> anyhow::Result<Self> {
        let quality_mode = rmd_protocol::QualityMode::Balanced;
        Ok(Self {
            backend: Self::build(&cfg, quality_mode)?,
            quality_mode,
            chroma_mode: rmd_protocol::ChromaMode::Yuv420,
            hdr10: false,
            pending_bitrate_bps: cfg.bitrate_bps,
            pending_fps: cfg.fps,
            pending_high_profile: cfg.high_profile,
            pending_quality_mode: quality_mode,
            pending_chroma_mode: rmd_protocol::ChromaMode::Yuv420,
            pending_hdr10: false,
            cfg,
            last_rebuild: Instant::now(),
            y_buf: Vec::new(),
            u_buf: Vec::new(),
            v_buf: Vec::new(),
        })
    }

    fn maybe_reconfigure(&mut self) -> anyhow::Result<()> {
        if self.pending_bitrate_bps == self.cfg.bitrate_bps {
            return Ok(());
        }
        let cur = self.cfg.bitrate_bps.max(1) as f32;
        let delta = (self.pending_bitrate_bps as f32 - cur).abs() / cur;
        let lowering = self.pending_bitrate_bps < self.cfg.bitrate_bps;
        if self.backend.is_hardware() {
            // Hardware encoders support live bitrate updates without rebuild spikes;
            // apply downward caps immediately so user bandwidth limits & GCC backoff
            // take effect on the very next frame, while keeping hysteresis on increases.
            if delta > HW_BITRATE_UPDATE_THRESHOLD
                && (lowering || self.last_rebuild.elapsed() >= HW_BITRATE_MIN_INTERVAL)
            {
                self.cfg.bitrate_bps = self.pending_bitrate_bps;
                match &mut self.backend {
                    #[cfg(target_os = "macos")]
                    H264EncBackend::VideoToolboxBgra(e) => e.set_bitrate(self.cfg.bitrate_bps),
                    H264EncBackend::Hardware(e) => e.set_bitrate(self.cfg.bitrate_bps),
                    H264EncBackend::Software(_) => {}
                }
                self.last_rebuild = Instant::now();
            }
            return Ok(());
        }
        if delta > BITRATE_REBUILD_THRESHOLD
            && (lowering && delta >= 0.50 || self.last_rebuild.elapsed() >= REBUILD_MIN_INTERVAL)
        {
            self.cfg.bitrate_bps = self.pending_bitrate_bps;
            self.backend = Self::build_software(&self.cfg)?;
            self.last_rebuild = Instant::now();
            tracing::debug!(
                bitrate_bps = self.cfg.bitrate_bps,
                "software encoder rebuilt for new bitrate"
            );
        }
        Ok(())
    }
}

impl Encoder for H264ScreenEncoder {
    fn encode(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        stride: u32,
        capture_ts_micros: u64,
        mut force_keyframe: bool,
    ) -> anyhow::Result<Option<EncodedFrame>> {
        let dims_changed = width != self.cfg.width || height != self.cfg.height;
        let fps_changed = self.pending_fps != self.cfg.fps;
        let profile_changed = self.pending_high_profile != self.cfg.high_profile;
        let mode_changed = self.pending_quality_mode != self.quality_mode;
        #[cfg(target_os = "macos")]
        let needs_vt_rebuild = (profile_changed || mode_changed || fps_changed)
            && matches!(self.backend, H264EncBackend::VideoToolboxBgra(_));
        #[cfg(not(target_os = "macos"))]
        let needs_vt_rebuild = false;

        if dims_changed || needs_vt_rebuild {
            self.cfg.width = width;
            self.cfg.height = height;
            self.cfg.fps = self.pending_fps;
            self.cfg.high_profile = self.pending_high_profile;
            self.cfg.bitrate_bps = self.pending_bitrate_bps;
            self.quality_mode = self.pending_quality_mode;
            self.backend = Self::build(&self.cfg, self.quality_mode)?;
            self.last_rebuild = Instant::now();
            force_keyframe = true;
            tracing::debug!(
                width,
                height,
                fps = self.cfg.fps,
                high_profile = self.cfg.high_profile,
                quality_mode = ?self.quality_mode,
                "encoder rebuilt for new frame size, fps, H.264 profile, or quality mode"
            );
        } else {
            if fps_changed {
                self.cfg.fps = self.pending_fps;
            }
            if profile_changed {
                self.cfg.high_profile = self.pending_high_profile;
            }
            if mode_changed {
                self.quality_mode = self.pending_quality_mode;
            }
        }
        if self.pending_chroma_mode != self.chroma_mode || self.pending_hdr10 != self.hdr10 {
            self.chroma_mode = self.pending_chroma_mode;
            self.hdr10 = self.pending_hdr10;
            if self.chroma_mode == rmd_protocol::ChromaMode::Yuv444 || self.hdr10 {
                tracing::info!(
                    backend = self.backend.name(),
                    requested_444 = self.chroma_mode == rmd_protocol::ChromaMode::Yuv444,
                    requested_hdr10 = self.hdr10,
                    active_444 = self.is_444_active(),
                    active_hdr10 = self.is_hdr10_active(),
                    "H.264 encoder color preference updated (falls back to 8-bit 4:2:0 when unsupported)"
                );
            }
        }
        self.maybe_reconfigure()?;

        #[cfg(target_os = "macos")]
        if let H264EncBackend::VideoToolboxBgra(enc) = &mut self.backend {
            // Use constant frame-duration pacing inside VideoToolbox (`encode_bgra`,
            // which feeds `1/fps` duration per frame) while preserving the real
            // monotonic `capture_ts_micros` on `EncodedFrame` for RTP timestamps.
            // Passing multi-second idle/pacer gaps as `CMTime` duration via
            // `encode_bgra_with_pts` causes VideoToolbox's rate controller to budget
            // `AverageBitRate * Δt` (100–300 KB!) into a single IDR, overflowing
            // the pacer and triggering a 0.4 fps keyframe death spiral.
            match enc.encode_bgra(bgra, stride as usize, force_keyframe) {
                Ok(Some(encoded)) if !encoded.data.is_empty() => {
                    return Ok(Some(EncodedFrame {
                        data: Bytes::from(encoded.data),
                        is_keyframe: encoded.keyframe,
                        capture_ts_micros,
                    }));
                }
                Ok(_) => return Ok(None),
                Err(e) => {
                    tracing::warn!(
                        "VideoToolbox BGRA encode error ({e}); falling back to OpenH264"
                    );
                    self.backend = Self::build_software(&self.cfg)?;
                }
            }
        }

        let (y_stride, uv_stride) = bgra_to_i420_buf(
            bgra,
            width,
            height,
            stride,
            &mut self.y_buf,
            &mut self.u_buf,
            &mut self.v_buf,
        )?;
        let pic = I420 {
            width,
            height,
            y: &self.y_buf,
            u: &self.u_buf,
            v: &self.v_buf,
            y_stride,
            uv_stride,
        };
        let encoded = match &mut self.backend {
            #[cfg(target_os = "macos")]
            H264EncBackend::VideoToolboxBgra(enc) => enc.encode(&pic, force_keyframe),
            H264EncBackend::Hardware(enc) => {
                let res = if self.hdr10 && enc.supports_p010() {
                    let p010 = i420_to_p010(&pic).with_color_space(VideoColorSpace::bt2020_hdr10(
                        Some(MasteringDisplayMetadata::hdr10_1000_nits()),
                    ));
                    enc.encode_p010(&p010.view(), force_keyframe)
                } else if self.chroma_mode == rmd_protocol::ChromaMode::Yuv444
                    && enc.supports_i444()
                {
                    let i444 = bgra_to_i444(
                        bgra,
                        width,
                        height,
                        stride as usize,
                        VideoColorSpace::bt709_full(),
                    );
                    enc.encode_i444(&i444.view(), force_keyframe)
                } else {
                    enc.encode(&pic, force_keyframe)
                };
                match res {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        tracing::warn!(
                            "hardware H.264 encode error ({e}); falling back to OpenH264"
                        );
                        self.backend = Self::build_software(&self.cfg)?;
                        match &mut self.backend {
                            H264EncBackend::Software(sw) => sw.encode(&pic, force_keyframe),
                            _ => unreachable!(),
                        }
                    }
                }
            }
            H264EncBackend::Software(enc) => enc.encode(&pic, force_keyframe),
        }
        .map_err(|e| anyhow::anyhow!("h264 encode: {e}"))?;

        match encoded {
            Some(encoded) if !encoded.data.is_empty() => Ok(Some(EncodedFrame {
                data: Bytes::from(encoded.data),
                is_keyframe: encoded.keyframe,
                capture_ts_micros,
            })),
            _ => Ok(None),
        }
    }

    fn set_target_bitrate(&mut self, bps: u32) {
        self.pending_bitrate_bps = bps;
    }

    fn set_h264_high_profile(&mut self, high: bool) {
        self.pending_high_profile = high;
    }

    fn set_quality_mode(&mut self, mode: rmd_protocol::QualityMode) {
        self.pending_quality_mode = mode;
    }

    fn set_chroma_and_hdr(&mut self, chroma: rmd_protocol::ChromaMode, hdr10: bool) {
        self.pending_chroma_mode = chroma;
        self.pending_hdr10 = hdr10;
    }

    fn is_444_active(&self) -> bool {
        self.chroma_mode == rmd_protocol::ChromaMode::Yuv444
            && match &self.backend {
                #[cfg(target_os = "macos")]
                H264EncBackend::VideoToolboxBgra(e) => e.supports_i444(),
                H264EncBackend::Hardware(e) => e.supports_i444(),
                H264EncBackend::Software(e) => e.supports_i444(),
            }
    }

    fn is_hdr10_active(&self) -> bool {
        self.hdr10
            && match &self.backend {
                #[cfg(target_os = "macos")]
                H264EncBackend::VideoToolboxBgra(e) => e.supports_p010(),
                H264EncBackend::Hardware(e) => e.supports_p010(),
                H264EncBackend::Software(e) => e.supports_p010(),
            }
    }

    fn set_target_fps(&mut self, fps: u32) {
        self.pending_fps = fps.max(1);
    }
}

enum HevcEncBackend {
    #[cfg(target_os = "macos")]
    VideoToolboxBgra(VideoToolboxEncoder),
    #[cfg(target_os = "macos")]
    VideoToolboxP010(VideoToolboxEncoder),
    Hardware(Box<dyn rtci_video::encoder::VideoEncoder>),
}

struct HevcScreenEncoder {
    backend: HevcEncBackend,
    cfg: EncoderConfig,
    quality_mode: rmd_protocol::QualityMode,
    chroma_mode: rmd_protocol::ChromaMode,
    hdr10: bool,
    pending_bitrate_bps: u32,
    pending_fps: u32,
    pending_quality_mode: rmd_protocol::QualityMode,
    pending_chroma_mode: rmd_protocol::ChromaMode,
    pending_hdr10: bool,
    last_rebuild: Instant,
    y_buf: Vec<u8>,
    u_buf: Vec<u8>,
    v_buf: Vec<u8>,
}

impl HevcScreenEncoder {
    fn build(
        cfg: &EncoderConfig,
        quality_mode: rmd_protocol::QualityMode,
        chroma_mode: rmd_protocol::ChromaMode,
        hdr10: bool,
    ) -> anyhow::Result<HevcEncBackend> {
        let req_profile = requested_hevc_profile(chroma_mode, hdr10);
        let color_space = requested_color_space(chroma_mode, hdr10);
        #[cfg(target_os = "macos")]
        {
            let max_qp = vt_max_frame_qp(quality_mode);
            let prioritize_speed = !matches!(quality_mode, rmd_protocol::QualityMode::Crisp);
            let vt_profile = VideoToolboxHevcProfile::from(req_profile);

            // 10-bit HDR10 path on macOS VideoToolbox: try native P010 input +
            // Main10/Main44410 + BT.2020 PQ metadata first, falling back cleanly
            // to direct BGRA 8-bit if unsupported on this hardware/OS.
            if hdr10 {
                let mut vt_p010 = VideoToolboxEncoderConfig::new(
                    VideoToolboxCodec::Hevc,
                    cfg.width,
                    cfg.height,
                    cfg.fps,
                    cfg.bitrate_bps,
                )
                .with_input_format(VideoToolboxInputFormat::P010)
                .with_hevc_profile(vt_profile)
                .with_prioritize_encoding_speed_over_quality(prioritize_speed);
                if let Some(qp) = max_qp {
                    vt_p010 = vt_p010.with_max_frame_qp(qp);
                }
                if let Some(cs) = color_space {
                    vt_p010 = vt_p010.with_color_space(cs);
                }
                match VideoToolboxEncoder::with_config(vt_p010) {
                    Ok(enc) if enc.supports_p010() => {
                        tracing::info!(
                            backend = enc.implementation_name(),
                            width = cfg.width,
                            height = cfg.height,
                            fps = cfg.fps,
                            bitrate_bps = cfg.bitrate_bps,
                            quality_mode = ?quality_mode,
                            requested_profile = ?req_profile,
                            active_profile = ?enc.active_hevc_profile(),
                            "H.265 (HEVC) 10-bit HDR10 encoder initialized (P010 VideoToolbox path)"
                        );
                        return Ok(HevcEncBackend::VideoToolboxP010(enc));
                    }
                    Ok(_) => {
                        tracing::info!(
                            requested_profile = ?req_profile,
                            "VideoToolbox fell back to 8-bit HEVC; using direct BGRA path"
                        );
                    }
                    Err(e) => {
                        tracing::warn!(
                            "VideoToolbox HEVC P010 HDR10 init failed ({e}); falling back to 8-bit BGRA"
                        );
                    }
                }
            }

            // Direct BGRA hardware path (supports HEVC Main444 4:4:4 when
            // requested & available, degrading automatically to Main 4:2:0).
            let bgra_profile = if hdr10 {
                VideoToolboxHevcProfile::Main
            } else {
                vt_profile
            };
            let mut vt_cfg = VideoToolboxEncoderConfig::new(
                VideoToolboxCodec::Hevc,
                cfg.width,
                cfg.height,
                cfg.fps,
                cfg.bitrate_bps,
            )
            .with_input_format(VideoToolboxInputFormat::Bgra)
            .with_hevc_profile(bgra_profile)
            .with_prioritize_encoding_speed_over_quality(prioritize_speed);
            if let Some(qp) = max_qp {
                vt_cfg = vt_cfg.with_max_frame_qp(qp);
            }
            if !hdr10 && let Some(cs) = color_space {
                vt_cfg = vt_cfg.with_color_space(cs);
            }
            match VideoToolboxEncoder::with_config(vt_cfg) {
                Ok(enc) => {
                    tracing::info!(
                        backend = enc.implementation_name(),
                        width = cfg.width,
                        height = cfg.height,
                        fps = cfg.fps,
                        bitrate_bps = cfg.bitrate_bps,
                        quality_mode = ?quality_mode,
                        requested_profile = ?bgra_profile,
                        active_profile = ?enc.active_hevc_profile(),
                        max_frame_qp = ?max_qp,
                        prioritize_speed,
                        "H.265 (HEVC) encoder initialized (direct BGRA hardware path)"
                    );
                    return Ok(HevcEncBackend::VideoToolboxBgra(enc));
                }
                Err(e) => {
                    tracing::warn!("VideoToolbox HEVC BGRA init failed ({e}); trying fallback");
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = quality_mode;

        let mut hw_cfg = HwEncoderConfig::new(
            HwCodec::Hevc,
            cfg.width,
            cfg.height,
            cfg.fps,
            cfg.bitrate_bps,
        )
        .with_hevc_profile(req_profile);
        if let Some(cs) = color_space {
            hw_cfg = hw_cfg.with_color_space(cs);
        }
        let (hw_kind, enc) = match open_hardware_encoder_with_config(hw_cfg) {
            Ok(ok) => ok,
            Err(e) if req_profile != HevcProfile::Main => {
                tracing::warn!(
                    requested_profile = ?req_profile,
                    error = %e,
                    "HEVC 4:4:4/10-bit hardware init failed; falling back to 8-bit 4:2:0 Main"
                );
                open_hardware_encoder(
                    HwCodec::Hevc,
                    cfg.width,
                    cfg.height,
                    cfg.fps,
                    cfg.bitrate_bps,
                )
                .map_err(|e2| anyhow::anyhow!("no hardware H.265 (HEVC) encoder available: {e2}"))?
            }
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "no hardware H.265 (HEVC) encoder available: {e}"
                ));
            }
        };
        tracing::info!(
            backend = enc.implementation_name(),
            hw = ?hw_kind,
            width = cfg.width,
            height = cfg.height,
            fps = cfg.fps,
            bitrate_bps = cfg.bitrate_bps,
            requested_profile = ?req_profile,
            supports_i444 = enc.supports_i444(),
            supports_p010 = enc.supports_p010(),
            "H.265 (HEVC) hardware encoder initialized"
        );
        Ok(HevcEncBackend::Hardware(enc))
    }

    fn new(cfg: EncoderConfig) -> anyhow::Result<Self> {
        let quality_mode = rmd_protocol::QualityMode::Balanced;
        let chroma_mode = rmd_protocol::ChromaMode::Yuv420;
        let hdr10 = false;
        Ok(Self {
            backend: Self::build(&cfg, quality_mode, chroma_mode, hdr10)?,
            quality_mode,
            chroma_mode,
            hdr10,
            pending_bitrate_bps: cfg.bitrate_bps,
            pending_fps: cfg.fps,
            pending_quality_mode: quality_mode,
            pending_chroma_mode: chroma_mode,
            pending_hdr10: hdr10,
            cfg,
            last_rebuild: Instant::now(),
            y_buf: Vec::new(),
            u_buf: Vec::new(),
            v_buf: Vec::new(),
        })
    }

    fn maybe_reconfigure(&mut self) {
        if self.pending_bitrate_bps == self.cfg.bitrate_bps {
            return;
        }
        let cur = self.cfg.bitrate_bps.max(1) as f32;
        let delta = (self.pending_bitrate_bps as f32 - cur).abs() / cur;
        let lowering = self.pending_bitrate_bps < self.cfg.bitrate_bps;
        if delta > HW_BITRATE_UPDATE_THRESHOLD
            && (lowering || self.last_rebuild.elapsed() >= HW_BITRATE_MIN_INTERVAL)
        {
            self.cfg.bitrate_bps = self.pending_bitrate_bps;
            match &mut self.backend {
                #[cfg(target_os = "macos")]
                HevcEncBackend::VideoToolboxBgra(e) | HevcEncBackend::VideoToolboxP010(e) => {
                    e.set_bitrate(self.cfg.bitrate_bps);
                }
                HevcEncBackend::Hardware(e) => e.set_bitrate(self.cfg.bitrate_bps),
            }
            self.last_rebuild = Instant::now();
        }
    }
}

impl Encoder for HevcScreenEncoder {
    fn encode(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        stride: u32,
        capture_ts_micros: u64,
        mut force_keyframe: bool,
    ) -> anyhow::Result<Option<EncodedFrame>> {
        let dims_changed = width != self.cfg.width || height != self.cfg.height;
        let fps_changed = self.pending_fps != self.cfg.fps;
        let mode_changed = self.pending_quality_mode != self.quality_mode;
        let color_changed =
            self.pending_chroma_mode != self.chroma_mode || self.pending_hdr10 != self.hdr10;
        #[cfg(target_os = "macos")]
        let needs_vt_rebuild = (mode_changed || fps_changed)
            && matches!(
                self.backend,
                HevcEncBackend::VideoToolboxBgra(_) | HevcEncBackend::VideoToolboxP010(_)
            );
        #[cfg(not(target_os = "macos"))]
        let needs_vt_rebuild = false;

        if dims_changed || needs_vt_rebuild || color_changed {
            self.cfg.width = width;
            self.cfg.height = height;
            self.cfg.fps = self.pending_fps;
            self.cfg.bitrate_bps = self.pending_bitrate_bps;
            self.quality_mode = self.pending_quality_mode;
            self.chroma_mode = self.pending_chroma_mode;
            self.hdr10 = self.pending_hdr10;
            self.backend = Self::build(&self.cfg, self.quality_mode, self.chroma_mode, self.hdr10)?;
            self.last_rebuild = Instant::now();
            force_keyframe = true;
        } else {
            if fps_changed {
                self.cfg.fps = self.pending_fps;
            }
            if mode_changed {
                self.quality_mode = self.pending_quality_mode;
            }
        }
        self.maybe_reconfigure();

        #[cfg(target_os = "macos")]
        if let HevcEncBackend::VideoToolboxBgra(enc) = &mut self.backend {
            return match enc.encode_bgra(bgra, stride as usize, force_keyframe) {
                Ok(Some(encoded)) if !encoded.data.is_empty() => Ok(Some(EncodedFrame {
                    data: Bytes::from(encoded.data),
                    is_keyframe: encoded.keyframe,
                    capture_ts_micros,
                })),
                Ok(_) => Ok(None),
                Err(e) => Err(anyhow::anyhow!("hevc videotoolbox encode: {e}")),
            };
        }

        // Native 4:4:4 I444 path when requested and supported by the active hardware encoder.
        if !self.hdr10
            && self.chroma_mode == rmd_protocol::ChromaMode::Yuv444
            && let HevcEncBackend::Hardware(enc) = &mut self.backend
            && enc.supports_i444()
        {
            let i444 = bgra_to_i444(
                bgra,
                width,
                height,
                stride as usize,
                VideoColorSpace::bt709_full(),
            );
            let encoded = enc
                .encode_i444(&i444.view(), force_keyframe)
                .map_err(|e| anyhow::anyhow!("hevc hardware i444 encode: {e}"))?;
            return match encoded {
                Some(encoded) if !encoded.data.is_empty() => Ok(Some(EncodedFrame {
                    data: Bytes::from(encoded.data),
                    is_keyframe: encoded.keyframe,
                    capture_ts_micros,
                })),
                _ => Ok(None),
            };
        }

        let (y_stride, uv_stride) = bgra_to_i420_buf(
            bgra,
            width,
            height,
            stride,
            &mut self.y_buf,
            &mut self.u_buf,
            &mut self.v_buf,
        )?;
        let pic = I420 {
            width,
            height,
            y: &self.y_buf,
            u: &self.u_buf,
            v: &self.v_buf,
            y_stride,
            uv_stride,
        };
        let encoded = match &mut self.backend {
            #[cfg(target_os = "macos")]
            HevcEncBackend::VideoToolboxBgra(enc) => enc.encode(&pic, force_keyframe),
            #[cfg(target_os = "macos")]
            HevcEncBackend::VideoToolboxP010(enc) => {
                let p010 = i420_to_p010(&pic).with_color_space(VideoColorSpace::bt2020_hdr10(
                    Some(MasteringDisplayMetadata::hdr10_1000_nits()),
                ));
                enc.encode_p010(&p010.view(), force_keyframe)
            }
            HevcEncBackend::Hardware(enc) => {
                if self.hdr10 && enc.supports_p010() {
                    let p010 = i420_to_p010(&pic).with_color_space(VideoColorSpace::bt2020_hdr10(
                        Some(MasteringDisplayMetadata::hdr10_1000_nits()),
                    ));
                    enc.encode_p010(&p010.view(), force_keyframe)
                } else {
                    enc.encode(&pic, force_keyframe)
                }
            }
        }
        .map_err(|e| anyhow::anyhow!("hevc hardware encode: {e}"))?;

        match encoded {
            Some(encoded) if !encoded.data.is_empty() => Ok(Some(EncodedFrame {
                data: Bytes::from(encoded.data),
                is_keyframe: encoded.keyframe,
                capture_ts_micros,
            })),
            _ => Ok(None),
        }
    }

    fn set_target_bitrate(&mut self, bps: u32) {
        self.pending_bitrate_bps = bps;
    }

    fn set_quality_mode(&mut self, mode: rmd_protocol::QualityMode) {
        self.pending_quality_mode = mode;
    }

    fn set_chroma_and_hdr(&mut self, chroma: rmd_protocol::ChromaMode, hdr10: bool) {
        self.pending_chroma_mode = chroma;
        self.pending_hdr10 = hdr10;
    }

    fn is_444_active(&self) -> bool {
        match &self.backend {
            #[cfg(target_os = "macos")]
            HevcEncBackend::VideoToolboxBgra(e) | HevcEncBackend::VideoToolboxP010(e) => e
                .active_hevc_profile()
                .is_some_and(|p| HevcProfile::from(p).chroma_subsampling() == "4:4:4"),
            HevcEncBackend::Hardware(e) => {
                self.chroma_mode == rmd_protocol::ChromaMode::Yuv444 && e.supports_i444()
            }
        }
    }

    fn is_hdr10_active(&self) -> bool {
        self.hdr10
            && match &self.backend {
                #[cfg(target_os = "macos")]
                HevcEncBackend::VideoToolboxBgra(e) | HevcEncBackend::VideoToolboxP010(e) => {
                    e.supports_p010()
                }
                HevcEncBackend::Hardware(e) => e.supports_p010(),
            }
    }

    fn set_target_fps(&mut self, fps: u32) {
        self.pending_fps = fps.max(1);
    }
}

#[cfg(feature = "av1")]
struct Av1ScreenEncoder {
    encoder: rtci_video::codec::av1::Av1Encoder,
    cfg: EncoderConfig,
    dims: (u32, u32),
    pending_bitrate_bps: u32,
    ts_by_index: std::collections::HashMap<u64, u64>,
    next_index: u64,
    y_buf: Vec<u8>,
    u_buf: Vec<u8>,
    v_buf: Vec<u8>,
}

#[cfg(feature = "av1")]
impl Av1ScreenEncoder {
    fn workers() -> usize {
        std::thread::available_parallelism()
            .map(|n| n.get().clamp(1, 4))
            .unwrap_or(1)
    }

    fn build(
        cfg: &EncoderConfig,
        width: u32,
        height: u32,
    ) -> anyhow::Result<rtci_video::codec::av1::Av1Encoder> {
        rtci_video::codec::av1::Av1Encoder::with_threads(
            width,
            height,
            cfg.fps,
            cfg.bitrate_bps,
            10,
            Self::workers(),
        )
        .map_err(|e| anyhow::anyhow!("rav1e init: {e}"))
    }

    fn new(cfg: EncoderConfig) -> anyhow::Result<Self> {
        let dims = (cfg.width.max(2), cfg.height.max(2));
        Ok(Self {
            encoder: Self::build(&cfg, dims.0, dims.1)?,
            pending_bitrate_bps: cfg.bitrate_bps,
            cfg,
            dims,
            ts_by_index: std::collections::HashMap::new(),
            next_index: 0,
            y_buf: Vec::new(),
            u_buf: Vec::new(),
            v_buf: Vec::new(),
        })
    }

    fn maybe_reconfigure(&mut self, width: u32, height: u32) -> anyhow::Result<()> {
        let cur = self.cfg.bitrate_bps.max(1) as f32;
        let drift = (self.pending_bitrate_bps as f32 - cur).abs() / cur;
        if drift > 0.20 || self.dims != (width, height) {
            self.cfg.bitrate_bps = self.pending_bitrate_bps;
            self.dims = (width, height);
            self.encoder = Self::build(&self.cfg, width, height)?;
            self.ts_by_index.clear();
            self.next_index = 0;
        }
        Ok(())
    }
}

#[cfg(feature = "av1")]
impl Encoder for Av1ScreenEncoder {
    fn encode(
        &mut self,
        bgra: &[u8],
        width: u32,
        height: u32,
        stride: u32,
        capture_ts_micros: u64,
        force_keyframe: bool,
    ) -> anyhow::Result<Option<EncodedFrame>> {
        self.maybe_reconfigure(width, height)?;
        let (y_stride, uv_stride) = bgra_to_i420_buf(
            bgra,
            width,
            height,
            stride,
            &mut self.y_buf,
            &mut self.u_buf,
            &mut self.v_buf,
        )?;
        let idx = self.next_index;
        self.next_index += 1;
        self.ts_by_index.insert(idx, capture_ts_micros);
        let pic = I420 {
            width,
            height,
            y: &self.y_buf,
            u: &self.u_buf,
            v: &self.v_buf,
            y_stride,
            uv_stride,
        };
        match self
            .encoder
            .encode(&pic, force_keyframe)
            .map_err(|e| anyhow::anyhow!("rav1e encode: {e}"))?
        {
            Some(encoded) => {
                let ts = self
                    .ts_by_index
                    .remove(&encoded.source_index)
                    .unwrap_or(capture_ts_micros);
                Ok(Some(EncodedFrame {
                    data: Bytes::from(encoded.data),
                    is_keyframe: encoded.keyframe,
                    capture_ts_micros: ts,
                }))
            }
            None => Ok(None),
        }
    }

    fn set_target_bitrate(&mut self, bps: u32) {
        self.pending_bitrate_bps = bps;
    }
}

fn annexb_nal_ranges(annexb: &[u8]) -> Vec<(usize, usize)> {
    let mut starts: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i + 3 <= annexb.len() {
        if annexb[i] == 0 && annexb[i + 1] == 0 {
            if annexb[i + 2] == 1 {
                starts.push((i, 3));
                i += 3;
                continue;
            }
            if i + 4 <= annexb.len() && annexb[i + 2] == 0 && annexb[i + 3] == 1 {
                starts.push((i, 4));
                i += 4;
                continue;
            }
        }
        i += 1;
    }
    let mut ranges = Vec::with_capacity(starts.len());
    for (k, (pos, _)) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map(|(p, _)| *p).unwrap_or(annexb.len());
        ranges.push((*pos, end));
    }
    ranges
}

fn nal_type(annexb: &[u8], range: (usize, usize)) -> Option<u8> {
    let unit = &annexb[range.0..range.1];
    let header = if unit.starts_with(&[0, 0, 0, 1]) {
        unit.get(4)
    } else {
        unit.get(3)
    };
    header.map(|h| h & 0x1F)
}

fn drop_svc_nal_units(annexb: &[u8]) -> Cow<'_, [u8]> {
    let ranges = annexb_nal_ranges(annexb);
    let dropped =
        |r: &(usize, usize)| nal_type(annexb, *r).is_some_and(|t| DROPPED_NAL_TYPES.contains(&t));
    if !ranges.iter().any(dropped) {
        return Cow::Borrowed(annexb);
    }
    let mut out = Vec::with_capacity(annexb.len());
    for r in ranges.iter().filter(|r| !dropped(r)) {
        out.extend_from_slice(&annexb[r.0..r.1]);
    }
    Cow::Owned(out)
}

fn sequence_parameter_set(annexb: &[u8]) -> Option<&[u8]> {
    annexb_nal_ranges(annexb)
        .into_iter()
        .find(|r| nal_type(annexb, *r) == Some(NAL_SPS))
        .map(|(start, end)| {
            let unit = &annexb[start..end];
            if unit.starts_with(&[0, 0, 0, 1]) {
                &unit[4..]
            } else {
                &unit[3..]
            }
        })
}

enum H264DecBackend {
    #[cfg(target_os = "macos")]
    VideoToolbox(Box<VideoToolboxDecoder>),
    #[cfg(target_os = "windows")]
    MediaFoundation(Box<MediaFoundationDecoder>),
    Software(Box<H264Decoder>),
}

impl H264DecBackend {
    fn decode_bytes(&mut self, data: &[u8]) -> Result<bool, rtci_video::decoder::DecodeError> {
        match self {
            #[cfg(target_os = "macos")]
            Self::VideoToolbox(d) => d.decode_bytes(data).map(|p| p.is_some()),
            #[cfg(target_os = "windows")]
            Self::MediaFoundation(d) => d.decode_bytes(data).map(|p| p.is_some()),
            Self::Software(d) => d.decode_bytes(data).map(|p| p.is_some()),
        }
    }

    fn picture(&self) -> Option<I420<'_>> {
        match self {
            #[cfg(target_os = "macos")]
            Self::VideoToolbox(d) => d.picture(),
            #[cfg(target_os = "windows")]
            Self::MediaFoundation(d) => d.picture(),
            Self::Software(d) => d.picture(),
        }
    }
}

struct HardenedH264Decoder {
    decoder: H264DecBackend,
    active_sps: Option<Vec<u8>>,
}

impl HardenedH264Decoder {
    fn fresh_software() -> anyhow::Result<H264DecBackend> {
        H264Decoder::with_api(OpenH264API::from_source())
            .map(|d| H264DecBackend::Software(Box::new(d)))
            .map_err(|e| anyhow::anyhow!("openh264 decoder init: {e}"))
    }

    fn fresh() -> anyhow::Result<H264DecBackend> {
        #[cfg(target_os = "macos")]
        if let Ok(d) = VideoToolboxDecoder::new(VideoToolboxCodec::H264) {
            return Ok(H264DecBackend::VideoToolbox(Box::new(d)));
        }
        #[cfg(target_os = "windows")]
        if let Ok(d) = MediaFoundationDecoder::new(MediaFoundationCodec::H264) {
            return Ok(H264DecBackend::MediaFoundation(Box::new(d)));
        }
        Self::fresh_software()
    }

    fn new() -> anyhow::Result<Self> {
        Ok(Self {
            decoder: Self::fresh()?,
            active_sps: None,
        })
    }

    fn reset_on_sps_change(&mut self, annexb: &[u8]) -> anyhow::Result<bool> {
        let Some(sps) = sequence_parameter_set(annexb) else {
            return Ok(false);
        };
        match self.active_sps.as_deref() {
            Some(active) if active == sps => Ok(false),
            Some(_) => {
                tracing::info!("h264: sequence parameter set changed; recreating the decoder");
                self.decoder = Self::fresh()?;
                self.active_sps = Some(sps.to_vec());
                Ok(true)
            }
            None => {
                self.active_sps = Some(sps.to_vec());
                Ok(false)
            }
        }
    }
}

impl Decoder for HardenedH264Decoder {
    fn decode(&mut self, annexb: &[u8]) -> anyhow::Result<Option<DecodedFrame>> {
        let annexb = drop_svc_nal_units(annexb);
        self.reset_on_sps_change(&annexb)?;
        let decoded = match self.decoder.decode_bytes(&annexb) {
            Ok(got) => got,
            Err(e) if !matches!(self.decoder, H264DecBackend::Software(_)) => {
                tracing::warn!("hardware H.264 decode error ({e}); falling back to OpenH264");
                self.decoder = Self::fresh_software()?;
                self.decoder
                    .decode_bytes(&annexb)
                    .map_err(|e2| anyhow::anyhow!("openh264 decode: {e2}"))?
            }
            Err(e) => return Err(anyhow::anyhow!("h264 decode: {e}")),
        };
        if decoded && let Some(pic) = self.decoder.picture() {
            let mut rgba = vec![0u8; pic.width as usize * pic.height as usize * 4];
            let planar = YuvPlanarImage {
                y_plane: pic.y,
                y_stride: pic.y_stride as u32,
                u_plane: pic.u,
                u_stride: pic.uv_stride as u32,
                v_plane: pic.v,
                v_stride: pic.uv_stride as u32,
                width: pic.width,
                height: pic.height,
            };
            yuv420_to_rgba(
                &planar,
                &mut rgba,
                pic.width * 4,
                YuvRange::Limited,
                YuvStandardMatrix::Bt601,
            )
            .map_err(|e| anyhow::anyhow!("i420->rgba: {e:?}"))?;
            return Ok(Some(DecodedFrame {
                width: pic.width,
                height: pic.height,
                data: Bytes::from(rgba),
            }));
        }
        Ok(None)
    }
}

/// Pure-Rust Opus encoder backed by `rtci-audio` (mono 48 kHz, 20 ms frames).
#[cfg(feature = "audio")]
pub struct AudioEncoder {
    inner: rtci_audio::opus::OpusEncoder,
    pcm_f32: Vec<f32>,
}

#[cfg(feature = "audio")]
impl AudioEncoder {
    pub fn new(bitrate_bps: i32) -> anyhow::Result<Self> {
        let mut inner = rtci_audio::opus::OpusEncoder::new()
            .map_err(|e| anyhow::anyhow!("create opus encoder: {e}"))?;
        if bitrate_bps > 0 {
            inner.apply_limits(rtci_audio::opus::OpusSendLimits {
                max_average_bitrate: Some(bitrate_bps as u32),
                max_playback_rate: None,
            });
        }
        Ok(Self {
            inner,
            pcm_f32: Vec::with_capacity(AUDIO_FRAME_SAMPLES),
        })
    }

    pub fn encode(&mut self, pcm: &[i16]) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(
            pcm.len() == AUDIO_FRAME_SAMPLES,
            "opus frame must be {AUDIO_FRAME_SAMPLES} samples, got {}",
            pcm.len()
        );
        self.pcm_f32.clear();
        self.pcm_f32.extend(pcm.iter().map(|&s| s as f32 / 32768.0));
        let pkt = self
            .inner
            .encode(&self.pcm_f32)
            .map_err(|e| anyhow::anyhow!("opus encode: {e}"))?;
        Ok(pkt.to_vec())
    }
}

/// Pure-Rust Opus decoder backed by `rtci-audio` (mono 48 kHz).
#[cfg(feature = "audio")]
pub struct AudioDecoder {
    inner: rtci_audio::opus::OpusDecoder,
}

#[cfg(feature = "audio")]
impl AudioDecoder {
    pub fn new() -> anyhow::Result<Self> {
        let inner = rtci_audio::opus::OpusDecoder::new()
            .map_err(|e| anyhow::anyhow!("create opus decoder: {e}"))?;
        Ok(Self { inner })
    }

    pub fn decode(&mut self, packet: Option<&[u8]>, _fec: bool) -> anyhow::Result<Vec<i16>> {
        let Some(bytes) = packet else {
            return Ok(vec![0i16; AUDIO_FRAME_SAMPLES]);
        };
        let pcm = self
            .inner
            .decode(bytes)
            .map_err(|e| anyhow::anyhow!("opus decode: {e}"))?;
        Ok(pcm
            .iter()
            .map(|&s| (s.clamp(-1.0, 1.0) * 32767.0) as i16)
            .collect())
    }
}

#[cfg(feature = "audio")]
impl Default for AudioDecoder {
    fn default() -> Self {
        Self::new().expect("opus decoder init")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_then_decode_roundtrip() {
        let (w, h) = (128u32, 96u32);
        let stride = w * 4;
        let mut bgra = vec![0u8; (stride * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * stride) + x * 4) as usize;
                bgra[i] = (x % 256) as u8;
                bgra[i + 1] = (y % 256) as u8;
                bgra[i + 2] = ((x + y) % 256) as u8;
                bgra[i + 3] = 255;
            }
        }
        let mut enc = new_encoder(
            VideoCodec::H264,
            EncoderConfig {
                width: w,
                height: h,
                fps: 30,
                bitrate_bps: 2_000_000,
                high_profile: true,
            },
        )
        .expect("encoder");
        let mut dec = new_decoder(VideoCodec::H264).expect("decoder");
        // Hardware async encoders (e.g. Windows Media Foundation) may buffer the first frame
        // before emitting the initial keyframe; feed up to 4 frames.
        let mut encoded = None;
        for i in 0..4u64 {
            if let Some(pkt) = enc
                .encode(&bgra, w, h, stride, 1234 + i, i == 0)
                .expect("encode")
            {
                encoded = Some(pkt);
                break;
            }
        }
        let encoded = encoded.expect("some output");
        assert!(encoded.is_keyframe);
        if let Some(frame) = dec.decode(&encoded.data).expect("decode") {
            assert_eq!(frame.width, w);
            assert_eq!(frame.height, h);
            assert_eq!(frame.data.len(), (w * h * 4) as usize);
        }
    }

    #[test]
    fn svc_nal_units_are_dropped_before_the_decoder() {
        let mut au = Vec::new();
        au.extend_from_slice(&[0, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f]);
        au.extend_from_slice(&[0, 0, 1, 0x68, 0xce, 0x3c, 0x80]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x6e, 0xaa, 0xbb]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x6f, 0xcc]);
        au.extend_from_slice(&[0, 0, 1, 0x74, 0xdd, 0xee]);
        au.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84, 0x00]);
        let filtered = drop_svc_nal_units(&au);
        let types: Vec<u8> = annexb_nal_ranges(&filtered)
            .into_iter()
            .filter_map(|r| nal_type(&filtered, r))
            .collect();
        assert_eq!(types, vec![7, 8, 5]);
        assert!(matches!(drop_svc_nal_units(&filtered), Cow::Borrowed(_)));
    }

    #[test]
    fn sps_change_recreates_the_decoder() {
        let mut dec = HardenedH264Decoder::new().expect("decoder");
        let sps_a = [0u8, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 0x8c, 0x8d, 0x40];
        let sps_b = [0u8, 0, 0, 1, 0x67, 0x42, 0xe0, 0x1f, 0x8c, 0x8d, 0x41];
        let idr_only = [0u8, 0, 0, 1, 0x65, 0x88];
        assert!(!dec.reset_on_sps_change(&sps_a).unwrap());
        assert!(!dec.reset_on_sps_change(&sps_a).unwrap());
        assert!(!dec.reset_on_sps_change(&idr_only).unwrap());
        assert!(dec.reset_on_sps_change(&sps_b).unwrap());
        assert_eq!(dec.active_sps.as_deref(), Some(&sps_b[4..]));
        assert!(!dec.reset_on_sps_change(&sps_b).unwrap());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn videotoolbox_high_and_baseline_profile_roundtrip() {
        let (w, h) = (160u32, 120u32);
        let stride = w * 4;
        let mut bgra = vec![0u8; (stride * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * stride) + x * 4) as usize;
                bgra[i] = ((x * 2) % 256) as u8;
                bgra[i + 1] = ((y * 2) % 256) as u8;
                bgra[i + 2] = ((x + y) % 256) as u8;
                bgra[i + 3] = 255;
            }
        }

        // 1. High Profile initial encode + decode roundtrip (profile_idc == 100 / 0x64).
        let mut enc = new_encoder(
            VideoCodec::H264,
            EncoderConfig {
                width: w,
                height: h,
                fps: 30,
                bitrate_bps: 2_000_000,
                high_profile: true,
            },
        )
        .expect("high-profile encoder");
        let mut dec = new_decoder(VideoCodec::H264).expect("decoder");

        let mut high_au = None;
        for i in 0..4u64 {
            if let Some(pkt) = enc
                .encode(&bgra, w, h, stride, 1000 + i * 33_333, i == 0)
                .expect("encode high")
            {
                high_au = Some(pkt);
                break;
            }
        }
        let high_au = high_au.expect("high-profile output");
        assert!(high_au.is_keyframe);
        let high_sps = sequence_parameter_set(&high_au.data).expect("high SPS");
        assert_eq!(high_sps[1], 100, "expected High Profile profile_idc=100");
        let frame = dec
            .decode(&high_au.data)
            .expect("decode high")
            .expect("decoded high frame");
        assert_eq!((frame.width, frame.height), (w, h));

        // 2. Dynamic switch to Constrained Baseline (profile_idc == 66 / 0x42) + roundtrip.
        enc.set_h264_high_profile(false);
        let mut base_au = None;
        for i in 0..4u64 {
            if let Some(pkt) = enc
                .encode(&bgra, w, h, stride, 200_000 + i * 33_333, false)
                .expect("encode baseline")
            {
                base_au = Some(pkt);
                break;
            }
        }
        let base_au = base_au.expect("baseline output after switch");
        assert!(base_au.is_keyframe, "profile switch must force an IDR");
        let base_sps = sequence_parameter_set(&base_au.data).expect("baseline SPS");
        assert_eq!(
            base_sps[1], 66,
            "expected Constrained Baseline profile_idc=66"
        );
        let frame = dec
            .decode(&base_au.data)
            .expect("decode baseline")
            .expect("decoded baseline frame");
        assert_eq!((frame.width, frame.height), (w, h));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn videotoolbox_hevc_120fps_encode_produces_annexb_keyframe() {
        assert!(
            has_hardware_hevc(),
            "macOS Apple Silicon should expose VideoToolbox HEVC"
        );
        let (w, h) = (320u32, 180u32);
        let stride = w * 4;
        let mut bgra = vec![0u8; (stride * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * stride) + x * 4) as usize;
                bgra[i] = ((x * 3) % 256) as u8;
                bgra[i + 1] = ((y * 5) % 256) as u8;
                bgra[i + 2] = ((x ^ y) % 256) as u8;
                bgra[i + 3] = 255;
            }
        }
        let mut enc = new_encoder(
            VideoCodec::H265,
            EncoderConfig {
                width: w,
                height: h,
                fps: 120,
                bitrate_bps: 8_000_000,
                high_profile: true,
            },
        )
        .expect("hevc encoder");
        let mut kf = None;
        for i in 0..4u64 {
            if let Some(pkt) = enc
                .encode(&bgra, w, h, stride, i * 8_333, i == 0)
                .expect("encode hevc")
            {
                kf = Some(pkt);
                break;
            }
        }
        let kf = kf.expect("hevc keyframe");
        assert!(kf.is_keyframe);
        assert!(kf.data.starts_with(&[0, 0, 0, 1]) || kf.data.starts_with(&[0, 0, 1]));
    }

    #[test]
    fn requested_hevc_profile_and_color_space_mapping() {
        use rmd_protocol::ChromaMode;
        assert_eq!(
            requested_hevc_profile(ChromaMode::Yuv420, false),
            HevcProfile::Main
        );
        assert_eq!(
            requested_hevc_profile(ChromaMode::Yuv444, false),
            HevcProfile::Main444
        );
        assert_eq!(
            requested_hevc_profile(ChromaMode::Yuv420, true),
            HevcProfile::Main10
        );
        assert_eq!(
            requested_hevc_profile(ChromaMode::Yuv444, true),
            HevcProfile::Main44410
        );

        assert!(requested_color_space(ChromaMode::Yuv420, false).is_none());
        let cs444 = requested_color_space(ChromaMode::Yuv444, false).expect("444 color space");
        assert_eq!(cs444, VideoColorSpace::bt709_full());
        let cshdr = requested_color_space(ChromaMode::Yuv420, true).expect("hdr10 color space");
        assert!(cshdr.transfer.is_hdr());
        assert!(cshdr.mastering_display.is_some());
    }

    #[test]
    fn h264_encoder_falls_back_cleanly_when_444_or_hdr10_requested() {
        let (w, h) = (128u32, 96u32);
        let stride = w * 4;
        let bgra = vec![128u8; (stride * h) as usize];
        let mut enc = new_encoder(
            VideoCodec::H264,
            EncoderConfig {
                width: w,
                height: h,
                fps: 30,
                bitrate_bps: 2_000_000,
                high_profile: true,
            },
        )
        .expect("h264 encoder");
        enc.set_chroma_and_hdr(rmd_protocol::ChromaMode::Yuv444, true);
        let mut produced = None;
        for i in 0..4u64 {
            if let Some(pkt) = enc
                .encode(&bgra, w, h, stride, 5_000 + i * 33_333, i == 0)
                .expect("encode with 444/hdr10 fallback must not error")
            {
                produced = Some(pkt);
                break;
            }
        }
        assert!(
            produced.is_some(),
            "fallback encode should still emit frames"
        );
        assert!(!enc.is_hdr10_active());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn videotoolbox_hevc_switches_between_444_hdr10_and_420_cleanly() {
        let (w, h) = (256u32, 160u32);
        let stride = w * 4;
        let mut bgra = vec![0u8; (stride * h) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * stride) + x * 4) as usize;
                bgra[i] = ((x * 5) % 256) as u8;
                bgra[i + 1] = ((y * 7) % 256) as u8;
                bgra[i + 2] = ((x + y) % 256) as u8;
                bgra[i + 3] = 255;
            }
        }
        let mut enc = new_encoder(
            VideoCodec::H265,
            EncoderConfig {
                width: w,
                height: h,
                fps: 60,
                bitrate_bps: 6_000_000,
                high_profile: true,
            },
        )
        .expect("hevc encoder");

        for (step, (chroma, hdr10)) in [
            (rmd_protocol::ChromaMode::Yuv444, false),
            (rmd_protocol::ChromaMode::Yuv420, true),
            (rmd_protocol::ChromaMode::Yuv444, true),
            (rmd_protocol::ChromaMode::Yuv420, false),
        ]
        .into_iter()
        .enumerate()
        {
            enc.set_chroma_and_hdr(chroma, hdr10);
            let mut out = None;
            for i in 0..4u64 {
                if let Some(pkt) = enc
                    .encode(
                        &bgra,
                        w,
                        h,
                        stride,
                        (step as u64) * 200_000 + i * 16_666,
                        false,
                    )
                    .expect("hevc mode switch encode")
                {
                    out = Some(pkt);
                    break;
                }
            }
            let pkt = out.expect("hevc frame after color mode switch");
            assert!(pkt.is_keyframe, "color mode switch must force an IDR");
            assert!(pkt.data.starts_with(&[0, 0, 0, 1]) || pkt.data.starts_with(&[0, 0, 1]));
        }
    }
}
