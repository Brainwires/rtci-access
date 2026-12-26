//! Host session: capture → encode → transport (send), and control data → input.
//!
//! Headless. Spawns capture (its own queue), an encode thread, the transport
//! driver (its own thread), and runs the control/event loop here. The host is
//! the WebRTC offerer and the video sender; it validates the viewer's protocol
//! version, injects the viewer's input, and answers Ping with Pong.

#[cfg(feature = "audio")]
use crate::audio::AudioCapture;
use crate::clipboard::ClipboardSync;
use crate::codec;
use crate::filexfer::{FileEvent, FileTransferConfig, FileTransfers};
use crate::signal::Signaling;
#[cfg(target_os = "windows")]
use crate::win_capture as platform_capture;
use bytes::Bytes;
use rmd_input as input;
use rmd_protocol as proto;
use rmd_protocol::pb::envelope::Payload;
use rmd_transport::{
    IceServer, Transport, TransportConfig, TransportEvent, TransportRole, TransportSender,
};
use rtci_capture as capture;
#[cfg(not(target_os = "windows"))]
use rtci_capture as platform_capture;
use std::sync::Arc;
use std::sync::Mutex;
#[cfg(feature = "audio")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// Map the codec crate's `VideoCodec` to the transport's local mirror (the
/// transport deliberately doesn't link the codec crate).
pub(crate) fn to_transport_codec(c: codec::VideoCodec) -> rmd_transport::VideoCodec {
    match c {
        codec::VideoCodec::H264 => rmd_transport::VideoCodec::H264,
        codec::VideoCodec::Av1 => rmd_transport::VideoCodec::Av1,
        codec::VideoCodec::H265 => rmd_transport::VideoCodec::H265,
    }
}

/// Map the transport's negotiated `VideoCodec` back to the codec crate's enum.
pub(crate) fn from_transport_codec(c: rmd_transport::VideoCodec) -> codec::VideoCodec {
    match c {
        rmd_transport::VideoCodec::H264 => codec::VideoCodec::H264,
        rmd_transport::VideoCodec::Av1 => codec::VideoCodec::Av1,
        rmd_transport::VideoCodec::H265 => codec::VideoCodec::H265,
    }
}

/// Map the codec crate's `VideoCodec` to the protocol enum (for the HelloAck
/// announcement + the viewer's decode-capability check).
pub(crate) fn to_proto_codec(c: codec::VideoCodec) -> proto::VideoCodec {
    match c {
        codec::VideoCodec::H264 => proto::VideoCodec::H264,
        codec::VideoCodec::Av1 => proto::VideoCodec::Av1,
        codec::VideoCodec::H265 => proto::VideoCodec::H265,
    }
}

/// Reject a viewer that cannot decode the codec this host is sending. An empty
/// `supported_video_codecs` means a MINOR<5 peer, which is H.264-only — so an
/// AV1 host correctly refuses it, and an H.264 or H.265 (auto-H.264-fallback)
/// host accepts it.
fn check_codec_compatible(h: &proto::Hello, host_codec: proto::VideoCodec) -> Result<(), String> {
    let supported: Vec<i32> = if h.supported_video_codecs.is_empty() {
        vec![proto::VideoCodec::H264 as i32]
    } else {
        h.supported_video_codecs.clone()
    };
    let compatible = supported.contains(&(host_codec as i32))
        || (host_codec == proto::VideoCodec::H265
            && supported.contains(&(proto::VideoCodec::H264 as i32)));
    if compatible {
        Ok(())
    } else {
        Err(format!(
            "viewer cannot decode the host's video codec ({:?}); \
             it supports {:?}",
            host_codec, supported
        ))
    }
}

/// Host configuration.
#[derive(Clone, Debug)]
pub struct HostConfig {
    pub display_index: usize,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub device_name: String,
    /// ICE server URLs (STUN/TURN); empty for LAN/loopback.
    pub ice_servers: Vec<IceServer>,
    /// Local UDP bind address for the transport (e.g. `0.0.0.0:0`, or
    /// `127.0.0.1:0` for a same-host loopback session).
    pub bind_addr: String,
    /// Stream host audio (Opus) to the viewer. Off by default — see `audio.rs`
    /// for the current source (default input device) and transport caveats.
    pub enable_audio: bool,
    /// Video codec to encode with. Default H.264 (symmetric, browser-decodable).
    /// `VideoCodec::Av1` uses the pure-Rust rav1e encoder (requires the codec
    /// crate's `av1` feature) for browser viewers, which decode AV1 themselves.
    pub video_codec: codec::VideoCodec,
    /// Require viewers to prove an authorized device identity before a session
    /// is accepted (unattended-access gate). When false, any viewer that
    /// completes the handshake is accepted (LAN/dev convenience).
    pub require_authorization: bool,
    /// Authorized viewer `device_id`s (32-hex-char fingerprints). Only consulted
    /// when `require_authorization` is set.
    pub authorized_device_ids: Vec<String>,
    /// This host's identity. When present, the host proves possession of it —
    /// bound to the session's DTLS fingerprint — in its `HelloAck`, so the viewer
    /// can authenticate the real endpoint (closes first-connect MITM).
    pub identity: Option<std::sync::Arc<crate::identity::DeviceIdentity>>,
    /// Optional connection password (RealVNC-style shared secret). When set, a
    /// viewer must supply the matching password in its `Hello` before the session
    /// is authorized; when `None`, no password is required. Independent of the
    /// device-identity allowlist — both can apply. Set via `rmdd set password`.
    pub connect_password: Option<String>,
    /// Wayland portal ScreenCast restore token from a previous run (if any). Lets
    /// the capture backend re-grant without re-prompting. The host persists a
    /// refreshed token back to the settings store when the portal issues one.
    pub screencast_restore_token: Option<String>,
    /// Wayland capture source: real monitor (dual-use) vs virtual (headless).
    /// Ignored on X11/macOS.
    pub capture_source: capture::CaptureSource,
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            display_index: 0,
            width: 1920,
            height: 1080,
            fps: 60,
            bitrate_bps: 8_000_000,
            device_name: "rmd-host".to_string(),
            ice_servers: Vec::new(),
            bind_addr: "0.0.0.0:0".to_string(),
            enable_audio: false,
            video_codec: codec::VideoCodec::default(),
            // Fail closed by default: an embedder that takes the default must opt
            // into an open host explicitly. The `rmdd` daemon sets this field
            // itself and guards the open-relay case at startup.
            require_authorization: true,
            authorized_device_ids: Vec::new(),
            identity: None,
            connect_password: None,
            screencast_restore_token: None,
            capture_source: capture::CaptureSource::Monitor,
        }
    }
}

/// Host-side access policy for unattended operation.
struct AccessControl {
    require: bool,
    authorized: std::collections::HashSet<String>,
}

impl AccessControl {
    /// Decide whether a `Hello` is authorized. `binding` is the channel binding of
    /// the actual DTLS session ([`crate::identity::session_binding`] over the
    /// viewer's verified certificate fingerprint and our own, as the transport
    /// reported them on `Connected`), which the proof must be signed over —
    /// defeating proof replay by a malicious relay or a harvesting host. `None`
    /// (no session) rejects. Returns `Ok` to accept, or an error whose message is
    /// the rejection reason.
    fn authorize(&self, hello: &proto::Hello, binding: Option<&[u8; 32]>) -> Result<(), String> {
        if !self.require {
            return Ok(());
        }
        if hello.public_key.is_empty() || hello.signature.is_empty() {
            return Err("authorization required but viewer sent no identity proof".into());
        }
        let Some(binding) = binding else {
            return Err("no DTLS session binding for this Hello".into());
        };
        let device_id = crate::identity::verify_access_proof(
            &hello.public_key,
            &hello.signature,
            hello.proof_alg,
            crate::identity::ProofRole::Viewer,
            binding,
        )
        .map_err(|e| format!("identity proof rejected: {e}"))?;
        if self.authorized.contains(&device_id) {
            Ok(())
        } else {
            Err(format!("device {device_id} is not authorized"))
        }
    }
}

/// High-level host session state, reported to an optional observer (e.g. a tray
/// companion) so a UI can reflect whether a remote is connected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostStatus {
    /// Ready, no viewer connected.
    Waiting,
    /// A viewer is connected (remote session active).
    Active,
    /// The viewer disconnected; back to waiting.
    Ended,
}

/// Viewer-requested stream bandwidth / FPS / quality-latency settings, shared
/// between the control loop and the encode thread. Reset to default on each
/// disconnect so a fresh viewer starts clean.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct StreamQuality {
    /// Optional upper bitrate cap (bits/sec). `None` = host default.
    pub(crate) max_bitrate_bps: Option<u32>,
    /// Optional encode FPS cap. `None` = host default.
    pub(crate) max_fps: Option<u32>,
    /// Quality vs latency bias (`Balanced`, `Responsive`, `Crisp`).
    pub(crate) mode: proto::QualityMode,
    /// Chroma subsampling preference (`4:2:0` default vs `4:4:4` sharp text).
    pub(crate) chroma: proto::ChromaMode,
    /// Prefer 10-bit HDR10 (`P010` / HEVC `Main10`) when supported by encoder.
    pub(crate) hdr10: bool,
}

/// Maximum payload bytes per `DiagnosticsChunk` control message (matches
/// `ViewportTile` to stay comfortably below SCTP message limits).
const DIAGNOSTICS_CHUNK_BYTES: usize = 16 * 1024;
/// Maximum total diagnostics JSON size sent over the control channel (2 MiB).
const MAX_DIAGNOSTICS_JSON_BYTES: usize = 2 * 1024 * 1024;

/// Run the host session with the given signaling backend. Blocks until stopped.
pub fn run_host(cfg: HostConfig, signal: Box<dyn Signaling>) -> anyhow::Result<()> {
    run_host_reporting(cfg, signal, |_| {})
}

/// Like [`run_host`], but invokes `on_status` on each [`HostStatus`] transition.
/// The callback runs on the session thread and must not block.
pub fn run_host_reporting<F>(
    cfg: HostConfig,
    signal: Box<dyn Signaling>,
    on_status: F,
) -> anyhow::Result<()>
where
    F: Fn(HostStatus),
{
    let transport = spawn_host_transport(&cfg)?;
    // Security boundary: no screen is encoded/streamed and no input injected until
    // an accepted Hello sets this. Reset on every (re)connect.
    let authorized = Arc::new(AtomicBool::new(false));
    // Digital-zoom crop rect (viewer-driven, via `SetZoom`). Shared by the encode
    // thread (crops+scales to it) and the input path (remaps pointer coords).
    let zoom = Arc::new(Mutex::new(codec::CropRect::FULL));
    // Locally-zoomed visible viewport reported by the viewer (`ViewportHint`).
    // Shared by `handle_control` and the encode thread's crisp-tile refiner.
    let viewport_hint = Arc::new(Mutex::new(None::<proto::ViewportHint>));
    // Viewer-driven bandwidth / FPS / quality-latency balance (`SetQuality`).
    let stream_quality = Arc::new(Mutex::new(StreamQuality::default()));
    // Local capture+encode plane: the default in-process video source.
    let video: Box<dyn VideoPlane> = Box::new(LocalVideoPlane::start(
        &cfg,
        transport.sender(),
        authorized.clone(),
        zoom.clone(),
        viewport_hint.clone(),
        stream_quality.clone(),
    )?);
    run_host_core(
        cfg,
        signal,
        on_status,
        transport,
        authorized,
        zoom,
        viewport_hint,
        stream_quality,
        video,
    )
}

/// Spawn the host's WebRTC transport (offerer role) from `cfg`. Shared by the
/// single-process host and the system-mode broker.
pub(crate) fn spawn_host_transport(cfg: &HostConfig) -> anyhow::Result<Transport> {
    let bind_addr = cfg
        .bind_addr
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid bind_addr {:?}: {e}", cfg.bind_addr))?;
    Transport::spawn(TransportConfig {
        role: TransportRole::Host,
        ice_servers: cfg.ice_servers.clone(),
        bind_addr,
        video_bitrate_bps: cfg.bitrate_bps,
        video_codec: to_transport_codec(cfg.video_codec),
        // Not on the host: it builds its peer connection before it knows whether
        // the viewer is native or the browser web viewer (DTLS 1.2, no hybrids).
        require_post_quantum: false,
    })
}

/// Dynamic capture resolution cap per viewer quality mode.
///
/// `Responsive` caps capture to 1280×720 (aspect-fitted) so hardware capture
/// downscales on the GPU before H.264 encode (2.25× fewer pixels → faster
/// encode, smaller RTP bursts, smoother 60 fps updates). `Balanced` and `Crisp`
/// keep the host's configured capture cap.
fn resolution_cap_for_mode(mode: proto::QualityMode) -> Option<(u32, u32)> {
    match mode {
        proto::QualityMode::Responsive => Some((1280, 720)),
        proto::QualityMode::Balanced | proto::QualityMode::Crisp => None,
    }
}

/// WebRTC `maintain-framerate`-style adaptive resolution ladder driven by GCC's
/// live target bitrate (similar to YouTube ABR / Chrome `VideoStreamEncoder`).
///
/// When available bandwidth drops on a constrained or congested link, stepping
/// capture down on the GPU (720p → 540p → 360p → 270p) cuts pixel volume up to
/// 7× so every frame — including keyframes — stays tiny and crosses the wire in
/// tens of milliseconds instead of stalling for seconds. Hysteresis (2 s down,
/// 4 s up with +35% headroom) prevents oscillation. Disabled in `Crisp` mode.
#[derive(Debug, Clone)]
struct AdaptiveResolution {
    tier: usize,
    last_mode: proto::QualityMode,
    pending_dir: i8,
    pending_since: Option<Instant>,
}

impl AdaptiveResolution {
    const TIERS: [Option<(u32, u32)>; 4] = [
        None,             // Tier 0: mode's base cap (720p in Responsive, native in Balanced)
        Some((960, 540)), // Tier 1: ~1.8× fewer pixels than 720p
        Some((640, 360)), // Tier 2: 4× fewer pixels than 720p
        Some((480, 270)), // Tier 3: 7× fewer pixels than 720p (blurry but instant)
    ];
    /// Step down from tier `i` to `i + 1` when sustained below this bitrate (bps).
    const DOWN_BPS: [u32; 3] = [1_100_000, 600_000, 320_000];
    /// Step up from tier `i + 1` to `i` when sustained at/above this bitrate (bps).
    const UP_BPS: [u32; 3] = [1_500_000, 900_000, 500_000];
    const STEP_DOWN_HOLD: Duration = Duration::from_secs(2);
    const STEP_UP_HOLD: Duration = Duration::from_secs(4);

    fn new() -> Self {
        Self {
            tier: 0,
            last_mode: proto::QualityMode::Balanced,
            pending_dir: 0,
            pending_since: None,
        }
    }

    fn reset(&mut self) {
        self.tier = 0;
        self.last_mode = proto::QualityMode::Balanced;
        self.pending_dir = 0;
        self.pending_since = None;
    }

    /// Effective capture resolution cap for `mode` at the current adaptive tier.
    fn current_cap(&self, mode: proto::QualityMode) -> Option<(u32, u32)> {
        if mode == proto::QualityMode::Crisp || self.tier == 0 {
            return resolution_cap_for_mode(mode);
        }
        Self::TIERS[self.tier]
    }

    /// Feed the live effective bitrate target; returns `Some(new_cap)` when the
    /// adaptive tier changes and capture should switch resolution.
    fn update(
        &mut self,
        mode: proto::QualityMode,
        bitrate_bps: u32,
        now: Instant,
    ) -> Option<Option<(u32, u32)>> {
        if mode != self.last_mode {
            // Mode switch (`SetQuality`) already applied the mode's base cap.
            self.last_mode = mode;
            self.tier = 0;
            self.pending_dir = 0;
            self.pending_since = None;
            return None;
        }
        if mode == proto::QualityMode::Crisp {
            return None;
        }
        let want_down = self.tier < Self::DOWN_BPS.len() && bitrate_bps < Self::DOWN_BPS[self.tier];
        let want_up = self.tier > 0 && bitrate_bps >= Self::UP_BPS[self.tier - 1];
        let dir: i8 = if want_down {
            -1
        } else if want_up {
            1
        } else {
            0
        };
        if dir == 0 {
            self.pending_dir = 0;
            self.pending_since = None;
            return None;
        }
        if dir != self.pending_dir {
            self.pending_dir = dir;
            self.pending_since = Some(now);
            return None;
        }
        let hold = if dir < 0 {
            Self::STEP_DOWN_HOLD
        } else {
            Self::STEP_UP_HOLD
        };
        if self
            .pending_since
            .is_some_and(|since| now.saturating_duration_since(since) >= hold)
        {
            if dir < 0 {
                self.tier += 1;
            } else {
                self.tier -= 1;
            }
            self.pending_dir = 0;
            self.pending_since = None;
            return Some(self.current_cap(mode));
        }
        None
    }
}

/// Minimum gap between advisory keyframe requests (RTCP PLI, viewer
/// `RequestKeyframe`, pacer discard) so a slow link never enters an IDR storm.
const KEYFRAME_REQUEST_COOLDOWN: Duration = Duration::from_secs(2);

/// Whether `ev` is a control `Data` envelope carrying a `MouseMove` input event.
fn is_mouse_move_event(ev: &TransportEvent) -> bool {
    let TransportEvent::Data(bytes) = ev else {
        return false;
    };
    matches!(
        proto::decode(bytes).ok().and_then(|e| e.payload),
        Some(Payload::Input(proto::InputEvent {
            event: Some(proto::input_event::Event::MouseMove(_)),
        }))
    )
}

/// Coalesce consecutive `MouseMove` events within a drained transport burst so
/// a jitter spike jumps straight to the freshest cursor position without
/// replaying stale intermediate moves ahead of clicks or keypresses. Every
/// non-`MouseMove` event (`MouseButton`, `Key`, `MouseScroll`, `Ping`, …) acts
/// as an ordering barrier.
fn coalesce_mouse_moves(events: Vec<TransportEvent>) -> Vec<TransportEvent> {
    if events.len() <= 1 {
        return events;
    }
    let mut out = Vec::with_capacity(events.len());
    let mut prev_was_move = false;
    for ev in events {
        let is_move = is_mouse_move_event(&ev);
        if is_move && prev_was_move {
            *out.last_mut().unwrap() = ev;
        } else {
            out.push(ev);
            prev_was_move = is_move;
        }
    }
    out
}

/// The video-source-agnostic host session core: access control, input injection,
/// clipboard, file transfer, the authorization handshake, and the transport event
/// loop. The `video` plane is either local capture+encode ([`LocalVideoPlane`],
/// the default per-user service) or the broker's per-session agent stream
/// ([`BrokerVideoPlane`]) — everything here is identical for both.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_host_core<F>(
    cfg: HostConfig,
    signal: Box<dyn Signaling>,
    on_status: F,
    transport: Transport,
    authorized: Arc<AtomicBool>,
    zoom: Arc<Mutex<codec::CropRect>>,
    viewport_hint: Arc<Mutex<Option<proto::ViewportHint>>>,
    stream_quality: Arc<Mutex<StreamQuality>>,
    mut video: Box<dyn VideoPlane>,
) -> anyhow::Result<()>
where
    F: Fn(HostStatus),
{
    // Whether a viewer's DTLS session is up. Tracks connection lifecycle.
    let connected = Arc::new(AtomicBool::new(false));

    // Unattended-access policy.
    let access = AccessControl {
        require: cfg.require_authorization,
        authorized: cfg.authorized_device_ids.iter().cloned().collect(),
    };
    // An unattended host must stay reachable, so inhibit system idle sleep for
    // the host's lifetime (opt out with RMD_NO_KEEPAWAKE). Held in `_keep_awake`.
    let _keep_awake = if access.require {
        tracing::info!(
            authorized = access.authorized.len(),
            "unattended access ENFORCED: only authorized devices may connect"
        );
        (std::env::var("RMD_NO_KEEPAWAKE").is_err())
            .then(|| crate::power::prevent_sleep("ReachMyDevice unattended host"))
    } else if cfg.connect_password.is_some() {
        // Not open: the connection-password handshake still gates every session
        // (no screen/input until it passes). Only the optional device-ID allowlist
        // is off, so this is informational, not a warning.
        tracing::info!(
            "device-ID allowlist OFF; access is gated by the connection password. \
             To also pin specific devices, add authorized device IDs or set RMD_REQUIRE_AUTH"
        );
        None
    } else {
        tracing::warn!(
            "no access control: no device allowlist AND no connection password — any viewer \
             completing the handshake is accepted. Set a password (`rmdd set password …`), \
             add authorized device IDs, or set RMD_REQUIRE_AUTH"
        );
        None
    };

    // Input injector (best effort; needs Accessibility permission).
    // The video plane reports the captured output's placement within the desktop
    // bounding box for multi-monitor absolute mapping (`None` = whole-desktop, and
    // the `RMD_INPUT_MONITOR_RECT` env override still applies). The broker plane
    // can change this on handover to a new agent, so it's rebuildable.
    let build_injector = |rect: Option<input::MonitorRect>| match input::new_injector(rect) {
        Ok(i) => Some(i),
        Err(e) => {
            tracing::warn!(error=%e, "input injection unavailable (grant Accessibility?)");
            None
        }
    };
    let mut injector = build_injector(video.monitor_rect());

    // Clipboard sync: forward local clipboard changes to the viewer and apply
    // the viewer's. Nothing leaves for a peer that is merely DTLS-connected: like
    // the video and audio paths, the send is gated on `authorized` (H4), so a
    // peer that never sends an acceptable Hello sees no clipboard change.
    let clipboard = {
        let sender = transport.sender();
        ClipboardSync::spawn(gate_on(authorized.clone(), move |env| {
            sender.send_data(Bytes::from(proto::encode(&env)))
        }))
    };

    // File transfer (receive side; files land in the download dir). Events are
    // logged since the host is headless. Outbound frames (acks) are gated the
    // same way.
    let (file_ev_tx, file_ev_rx) = mpsc::channel();
    let mut files = {
        let sender = transport.sender();
        let out = Arc::new(gate_on(authorized.clone(), move |env: proto::Envelope| {
            sender.send_data(Bytes::from(proto::encode(&env)))
        }));
        // The host's peer is an authorized operator, so offers are taken without
        // a prompt (the host is headless); the size cap and no-overwrite rules
        // still apply.
        FileTransfers::new(
            out,
            file_ev_tx,
            FileTransferConfig {
                auto_accept: true,
                ..Default::default()
            },
        )
    };

    // Optional audio capture (default off, and only in builds compiled with the
    // `audio` feature). Held alive for the session; the callback sends Opus frames
    // only while a viewer is connected.
    #[cfg(feature = "audio")]
    let _audio = if cfg.enable_audio {
        let sender = transport.sender();
        let authorized = authorized.clone();
        let seq = Arc::new(AtomicU64::new(0));
        match AudioCapture::start(48_000, move |pkt| {
            if authorized.load(Ordering::Relaxed) {
                let s = seq.fetch_add(1, Ordering::Relaxed);
                sender.send_data(Bytes::from(proto::encode(&proto::audio_frame(pkt, s))));
            }
        }) {
            Ok(c) => {
                tracing::info!("audio capture enabled (host -> viewer)");
                Some(c)
            }
            Err(e) => {
                tracing::warn!(error=%e, "audio capture unavailable; continuing without audio");
                None
            }
        }
    } else {
        None
    };
    #[cfg(not(feature = "audio"))]
    if cfg.enable_audio {
        tracing::warn!(
            "audio requested but this build has no `audio` feature; \
             rebuild with `--features audio` to enable host->viewer Opus audio"
        );
    }

    tracing::info!(device = %cfg.device_name, "host ready; waiting for a viewer to connect");
    on_status(HostStatus::Waiting);

    // The channel binding of the current DTLS session: a hash over the viewer's
    // certificate fingerprint (the certificate our DTLS handshake verified) and
    // our own, both from the transport's `Connected` event — never from the
    // viewer's SDP, which a relay rewrites at will (H3). The viewer's access
    // proof must be signed over it, and our identity proof is. `None` between
    // sessions.
    let mut binding: Option<[u8; 32]> = None;
    // The viewer's certificate fingerprint, for the log lines of rejected
    // password attempts (so an operator can tell the peers apart).
    let mut peer_fingerprint: Option<String> = None;
    // Tracks the authorized-state edge so we surface "session active" only once,
    // when the viewer actually becomes authorized (not merely DTLS-connected).
    let mut was_authorized = false;

    // Per-connection connection-password brute-force throttle; reset when the
    // peer disconnects (a new connection is a fresh DTLS handshake).
    let mut pw_throttle = PasswordThrottle::new();
    // Per-session view-only state, set by the viewer's `ViewOnly` control message
    // and enforced HERE (input injection suppressed while on), not just in the
    // viewer's UI — a modified viewer must not be able to bypass it. Reset per
    // connection so a new session always starts with input enabled.
    let mut view_only = false;
    // When the current peer connected without being authorized yet, and how many
    // Hellos it has sent that were not accepted. A peer that stays unauthorized
    // past `AUTH_TIMEOUT`, sends more than `MAX_HELLOS_PER_CONNECTION` unaccepted
    // Hellos, or is rejected outright is dropped: the transport rebuilds with a
    // fresh offer, which tears the peer connection down (H4). Otherwise the
    // rendezvous operator or any same-account device could hold an
    // unauthenticated DTLS session open indefinitely.
    let mut unauthorized_since: Option<Instant> = None;
    let mut unaccepted_hellos: u32 = 0;
    let mut adaptive_res = AdaptiveResolution::new();
    let mut last_kf_req_at: Option<Instant> = None;

    // Control / event loop: forward peer signaling in, react to transport events.
    loop {
        while let Some(msg) = signal.try_recv() {
            transport.feed_signal(msg);
        }
        // Adaptive resolution scaling (`maintain-framerate`): when GCC backs
        // off on a congested link, step GPU capture resolution down so every
        // frame stays small and real-time; step back up once bandwidth recovers.
        if authorized.load(Ordering::Relaxed) {
            let q = *stream_quality.lock().unwrap();
            let eff_bps = match q.max_bitrate_bps {
                Some(cap) => transport.target_bitrate_bps().min(cap),
                None => transport.target_bitrate_bps(),
            };
            if let Some(new_cap) = adaptive_res.update(q.mode, eff_bps, Instant::now()) {
                tracing::info!(
                    target_kbps = eff_bps / 1000,
                    cap = ?new_cap,
                    mode = ?q.mode,
                    "host: adaptive resolution tier changed to keep realtime framerate"
                );
                video.set_resolution_cap(new_cap);
            }
        }
        // A different viewer device just took over. Tear down the current peer
        // connection and rebuild with a fresh offer aimed at the newcomer, rather
        // than letting it answer the previous viewer's stale offer (which stalls
        // the first attempt until the old PC times out). See `RendezvousClient`.
        if signal.take_peer_switched() {
            tracing::info!("viewer switched device; rebuilding session with a fresh offer");
            transport.request_ice_restart();
        }
        // The captured session's geometry changed (broker handover to a new agent
        // — e.g. greeter -> user login): rebuild the input injector so absolute
        // pointer mapping matches the new output. Local capture never fires this.
        if let Some(new_rect) = video.poll_geometry_changed() {
            tracing::info!("captured session changed; rebuilding input injector");
            injector = build_injector(new_rect);
        }
        while let Ok(ev) = file_ev_rx.try_recv() {
            log_file_event(ev);
        }
        // Drop a peer that has been connected without authorization for too long.
        if let Some(since) = unauthorized_since
            && !authorized.load(Ordering::Relaxed)
            && since.elapsed() >= AUTH_TIMEOUT
        {
            tracing::warn!(
                secs = AUTH_TIMEOUT.as_secs(),
                "peer connected but not authorized within the limit; dropping it"
            );
            unauthorized_since = None;
            transport.request_ice_restart();
        }
        // Block briefly on transport events so the loop isn't a busy-spin, then
        // drain any immediately-queued burst and coalesce consecutive MouseMove
        // frames so a jitter spike never replays stale cursor lag ahead of clicks.
        let Some(first_ev) = transport.recv_event_timeout(Duration::from_millis(4)) else {
            continue;
        };
        let mut burst = Vec::with_capacity(8);
        burst.push(first_ev);
        while let Some(more) = transport.try_event() {
            burst.push(more);
        }
        for ev in coalesce_mouse_moves(burst) {
            match ev {
                TransportEvent::LocalSignal(msg) => {
                    if let Err(e) = signal.send(&msg) {
                        tracing::warn!(error=%e, "failed to send local signaling");
                    }
                }
                TransportEvent::Connected {
                    local_fingerprint,
                    remote_fingerprint,
                } => {
                    // DTLS is up, but the viewer is NOT trusted yet — it must send a
                    // Hello we accept. Until then no capture, no video, no input.
                    connected.store(true, Ordering::Relaxed);
                    authorized.store(false, Ordering::Relaxed);
                    was_authorized = false;
                    view_only = false;
                    *viewport_hint.lock().unwrap() = None;
                    *stream_quality.lock().unwrap() = StreamQuality::default();
                    adaptive_res.reset();
                    last_kf_req_at = None;
                    video.set_resolution_cap(None);
                    transport.set_max_bitrate_bps(None);
                    transport.set_hdr_color_space(false);
                    binding = Some(crate::identity::session_binding(
                        &remote_fingerprint,
                        &local_fingerprint,
                    ));
                    peer_fingerprint = Some(remote_fingerprint.clone());
                    unauthorized_since = Some(Instant::now());
                    unaccepted_hellos = 0;
                    tracing::info!(
                        viewer_fingerprint = %remote_fingerprint,
                        "viewer connected (DTLS); awaiting authorization"
                    );
                }
                TransportEvent::Disconnected => {
                    tracing::warn!("remote session ended");
                    connected.store(false, Ordering::Relaxed);
                    authorized.store(false, Ordering::Relaxed);
                    was_authorized = false;
                    view_only = false;
                    *viewport_hint.lock().unwrap() = None;
                    *stream_quality.lock().unwrap() = StreamQuality::default();
                    adaptive_res.reset();
                    last_kf_req_at = None;
                    video.set_resolution_cap(None);
                    transport.set_max_bitrate_bps(None);
                    transport.set_hdr_color_space(false);
                    binding = None;
                    peer_fingerprint = None;
                    unauthorized_since = None;
                    unaccepted_hellos = 0;
                    // Release any keys/buttons the viewer left held, so nothing leaks
                    // stuck into the host (or the next session) after disconnect.
                    if let Some(inj) = injector.as_deref_mut() {
                        inj.release_all();
                    }
                    // Fresh throttle state for the next connection.
                    pw_throttle.reset();
                    // Stop capturing so nothing is grabbed (and the OS screen-share
                    // indicator clears) while no viewer is connected. Also tear down
                    // any viewer-matched virtual display so no orphan screen remains.
                    let _ = video.set_match_display(None);
                    video.pause();
                    on_status(HostStatus::Ended);
                }
                TransportEvent::Data(bytes) => {
                    let send = |env: proto::Envelope| {
                        transport.send_data(Bytes::from(proto::encode(&env)));
                    };
                    let set_max_bitrate = |cap: Option<u32>| {
                        transport.set_max_bitrate_bps(cap);
                    };
                    let export_diagnostics =
                        || transport.export_diagnostics(Duration::from_millis(1500));
                    let active_codec =
                        to_proto_codec(from_transport_codec(transport.negotiated_video_codec()));
                    let outcome = handle_control(
                        &bytes,
                        &send,
                        &set_max_bitrate,
                        &export_diagnostics,
                        &mut injector,
                        &clipboard,
                        &mut files,
                        video.as_mut(),
                        &access,
                        &authorized,
                        binding.as_ref(),
                        peer_fingerprint.as_deref().unwrap_or("-"),
                        cfg.identity.as_deref(),
                        &cfg.device_name,
                        active_codec,
                        cfg.bitrate_bps,
                        cfg.fps,
                        cfg.connect_password.as_deref(),
                        &mut pw_throttle,
                        &zoom,
                        &viewport_hint,
                        &stream_quality,
                        &mut view_only,
                    );
                    let drop_peer = match outcome {
                        ControlOutcome::Accepted => {
                            unauthorized_since = None;
                            unaccepted_hellos = 0;
                            false
                        }
                        ControlOutcome::Rejected => true,
                        ControlOutcome::PasswordPending => {
                            unaccepted_hellos = unaccepted_hellos.saturating_add(1);
                            unaccepted_hellos > MAX_HELLOS_PER_CONNECTION
                        }
                        ControlOutcome::Other => false,
                    };
                    if drop_peer {
                        tracing::warn!("dropping the unauthorized peer (rebuilding the session)");
                        authorized.store(false, Ordering::Relaxed);
                        *viewport_hint.lock().unwrap() = None;
                        *stream_quality.lock().unwrap() = StreamQuality::default();
                        adaptive_res.reset();
                        last_kf_req_at = None;
                        video.set_resolution_cap(None);
                        transport.set_max_bitrate_bps(None);
                        unauthorized_since = None;
                        transport.request_ice_restart();
                    }
                    // The viewer just became authorized (accepted Hello) — surface the
                    // active session once, and start streaming.
                    if authorized.load(Ordering::Relaxed) && !was_authorized {
                        was_authorized = true;
                        tracing::warn!("★ REMOTE SESSION ACTIVE ★");
                        on_status(HostStatus::Active);
                    }
                }
                TransportEvent::Video { .. } => {} // host does not receive video
                TransportEvent::KeyframeRequested => {
                    // The viewer's RTCP (PLI/FIR) or a pacer discard asked for a
                    // fresh keyframe. Rate-limit to avoid IDR storms on slow links.
                    let now = Instant::now();
                    if last_kf_req_at.is_none_or(|t| {
                        now.saturating_duration_since(t) >= KEYFRAME_REQUEST_COOLDOWN
                    }) {
                        last_kf_req_at = Some(now);
                        tracing::debug!("host: honoring transport keyframe request (PLI/pacer)");
                        video.request_keyframe();
                    }
                }
            }
        }
    }
}

/// The video source and capture-control surface behind [`run_host_core`].
///
/// Two implementations: [`LocalVideoPlane`] captures+encodes the screen in-process
/// (the default per-user host), and `BrokerVideoPlane` (system mode) receives
/// encoded frames from a per-session agent over a Unix socket and relays capture
/// control to it. The core loop drives either identically.
///
/// Not `Send`: the local plane owns a thread-affine capture session, and the plane
/// only ever lives on the core loop's own thread.
pub(crate) trait VideoPlane {
    /// Displays available to offer the viewer.
    fn descriptors(&self) -> Vec<proto::DisplayDescriptor>;
    /// Start streaming (viewer authorized).
    fn resume(&mut self);
    /// Stop streaming (viewer gone / disconnected).
    fn pause(&mut self);
    /// Switch the captured display.
    fn select(&mut self, id: u32);
    /// Bake the OS cursor into the captured video, or not.
    fn set_show_cursor(&mut self, show: bool);
    /// Optional dynamic capture resolution cap (e.g. `Some((1280, 720))` in
    /// `Responsive` mode so hardware capture scales down before encode, cutting
    /// pixel count 2.25× for fluid 60 fps updates). `None` restores the host's
    /// configured cap.
    fn set_resolution_cap(&mut self, _cap: Option<(u32, u32)>) {}
    /// Enable/resize (`Some(spec)`) or disable (`None`) a viewer-matched virtual
    /// display. Returns `true` if the active display list or captured display
    /// changed so the caller can broadcast an updated `DisplayList`.
    fn set_match_display(
        &mut self,
        _spec: Option<crate::virtual_display::VirtualDisplaySpec>,
    ) -> bool {
        false
    }
    /// Emit an IDR now (viewer join / decoder PLI).
    fn request_keyframe(&mut self);
    /// The captured output's rect for absolute-pointer mapping, if known.
    fn monitor_rect(&self) -> Option<input::MonitorRect>;
    /// Returns `Some(rect)` once when the captured session's geometry changed
    /// (broker handover to a new agent), so the core rebuilds the input injector.
    /// Local capture returns `None` — its geometry is fixed for the session.
    fn poll_geometry_changed(&mut self) -> Option<Option<input::MonitorRect>> {
        None
    }
}

/// The default in-process video plane: local screen capture + H.264 encode feeding
/// the WebRTC transport. Wraps the [`CaptureController`] (which owns the live
/// capture session) and the encode thread; both share a `force_keyframe` flag.
struct LocalVideoPlane {
    ctl: CaptureController,
}

impl LocalVideoPlane {
    /// Start capture (idle until [`resume`](VideoPlane::resume)) and the encode
    /// thread. `zoom` is shared with the core's input-remap path.
    fn start(
        cfg: &HostConfig,
        sender: TransportSender,
        authorized: Arc<AtomicBool>,
        zoom: Arc<Mutex<codec::CropRect>>,
        viewport_hint: Arc<Mutex<Option<proto::ViewportHint>>>,
        stream_quality: Arc<Mutex<StreamQuality>>,
    ) -> anyhow::Result<Self> {
        // Force a keyframe on start and whenever a viewer (re)connects. Shared by
        // the capture controller (sets it on stream restart) and the encode thread.
        let force_keyframe = Arc::new(AtomicBool::new(true));
        // Capture -> frame channel. The controller owns the capture session so it
        // can restart on a different display or resolution without disturbing the
        // encode thread, which keeps reading the same channel. Anchor every
        // captured frame and idle keyframe to one shared monotonic wall clock so
        // variable-FPS desktop / 24-30 fps video and capture restarts never drift
        // or reset RTP timestamps.
        let clock_epoch = Instant::now();
        let capture_clock: capture::TimestampClock =
            Arc::new(move || clock_epoch.elapsed().as_micros() as u64);
        let (frame_tx, frame_rx) = mpsc::channel();
        let capture_cfg = capture::CaptureConfig {
            width: cfg.width,
            height: cfg.height,
            fps: cfg.fps,
            show_cursor: true,
            restore_token: cfg.screencast_restore_token.clone(),
            capture_source: cfg.capture_source,
            clock: Some(capture_clock),
        };
        let ctl = CaptureController::start(
            capture_cfg,
            cfg.display_index,
            frame_tx,
            force_keyframe.clone(),
            cfg.identity.clone(),
        )?;
        // Encode thread: frames -> H.264 -> transport, with GCC-driven bitrate.
        // Gated on `authorized`, so screen content is never streamed to a peer that
        // has completed DTLS but not been authorized.
        spawn_encode_thread(
            cfg,
            sender,
            force_keyframe,
            authorized,
            frame_rx,
            zoom,
            viewport_hint,
            stream_quality,
            clock_epoch,
        )?;
        Ok(Self { ctl })
    }
}

impl VideoPlane for LocalVideoPlane {
    fn descriptors(&self) -> Vec<proto::DisplayDescriptor> {
        self.ctl.descriptors()
    }
    fn resume(&mut self) {
        self.ctl.resume();
    }
    fn pause(&mut self) {
        self.ctl.pause();
    }
    fn select(&mut self, id: u32) {
        self.ctl.select(id);
    }
    fn set_show_cursor(&mut self, show: bool) {
        self.ctl.set_show_cursor(show);
    }
    fn set_resolution_cap(&mut self, cap: Option<(u32, u32)>) {
        self.ctl.set_resolution_cap(cap);
    }
    fn set_match_display(
        &mut self,
        spec: Option<crate::virtual_display::VirtualDisplaySpec>,
    ) -> bool {
        self.ctl.set_match_display(spec)
    }
    fn request_keyframe(&mut self) {
        self.ctl.force_keyframe.store(true, Ordering::Relaxed);
    }
    fn monitor_rect(&self) -> Option<input::MonitorRect> {
        platform_capture::primary_monitor_rect().map(|r| input::MonitorRect {
            ox: r.ox,
            oy: r.oy,
            mw: r.mw,
            mh: r.mh,
            dw: r.dw,
            dh: r.dh,
        })
    }
}

/// Largest even-dimensioned rectangle with the `disp_w : disp_h` aspect ratio that
/// fits within the `(cap_w, cap_h)` box. Used to fit the encode size to the captured
/// display's real aspect, so a non-16:9 panel is sent edge-to-edge instead of being
/// letterboxed or cropped by a fixed-aspect cap (which also keeps the normalized
/// pointer mapping honest). Falls back to the cap if any input is zero.
fn fit_display_aspect(disp_w: u32, disp_h: u32, cap_w: u32, cap_h: u32) -> (u32, u32) {
    if disp_w == 0 || disp_h == 0 || cap_w == 0 || cap_h == 0 {
        return (cap_w.max(2), cap_h.max(2));
    }
    let scale = f64::min(cap_w as f64 / disp_w as f64, cap_h as f64 / disp_h as f64);
    let even = |v: f64| ((v.round() as u32).max(2)) & !1u32;
    (even(disp_w as f64 * scale), even(disp_h as f64 * scale))
}

/// Owns the live capture session and can restart it on another display
/// (multi-monitor). The encode thread reads a stable frame channel, so switching
/// displays only swaps the producer. The encode size is fitted to each display's
/// real aspect ratio (bounded by the configured `width`/`height` cap) via
/// [`fit_display_aspect`], so a non-16:9 display is captured edge-to-edge; the
/// encoder adopts whatever frame size the capture produces.
///
/// `pub(crate)` so the system-mode [agent](crate::agent) can reuse it as its
/// capture source (driven by broker control messages instead of a local viewer).
pub(crate) struct CaptureController {
    config: capture::CaptureConfig,
    /// Optional viewer-driven capture resolution cap (`QualityMode::Responsive`
    /// caps to 1280×720 so GPU capture scales down before H.264 encode).
    resolution_cap: Option<(u32, u32)>,
    frame_tx: mpsc::Sender<capture::Frame>,
    displays: Vec<capture::DisplayInfo>,
    current: usize,
    /// The live capture session while a viewer is connected. `None` while idle —
    /// capturing is stopped so nothing is grabbed (and macOS drops its
    /// "screen is being shared" indicator) when no one is controlling.
    handle: Option<Box<dyn capture::CaptureSession>>,
    force_keyframe: Arc<AtomicBool>,
    /// Host identity, used to (re)open the encrypted settings store when
    /// persisting a refreshed Wayland portal restore token. `None` disables
    /// persistence (the token still works for the current process).
    identity: Option<Arc<crate::identity::DeviceIdentity>>,
    /// Active viewer-matched virtual display (macOS `CGVirtualDisplay`), if any.
    virtual_display: Option<crate::virtual_display::VirtualDisplay>,
    /// Physical display index active before Match Screen created a virtual display.
    saved_display: Option<usize>,
}

impl CaptureController {
    /// Prepare the controller **without** starting capture. Enumerates displays
    /// (metadata only — no capture stream, so no sharing indicator) and waits for
    /// [`resume`](Self::resume) when a viewer connects.
    pub(crate) fn start(
        config: capture::CaptureConfig,
        display_index: usize,
        frame_tx: mpsc::Sender<capture::Frame>,
        force_keyframe: Arc<AtomicBool>,
        identity: Option<Arc<crate::identity::DeviceIdentity>>,
    ) -> anyhow::Result<Self> {
        let displays = platform_capture::list_displays().unwrap_or_default();
        Ok(Self {
            config,
            resolution_cap: None,
            frame_tx,
            displays,
            current: display_index,
            handle: None,
            force_keyframe,
            identity,
            virtual_display: None,
            saved_display: None,
        })
    }

    /// The capture config with the encode size fitted to the CURRENT display's
    /// aspect ratio (bounded by the configured `width`/`height` cap), so a non-16:9
    /// display is captured edge-to-edge instead of letterboxed/cropped.
    /// `self.config.{width,height}` stay the cap; only the returned clone is fitted,
    /// so switching to a differently-shaped display re-fits correctly.
    fn fitted_config(&self) -> capture::CaptureConfig {
        let mut cfg = self.config.clone();
        let (cap_w, cap_h) = match self.resolution_cap {
            Some((rw, rh)) => (self.config.width.min(rw), self.config.height.min(rh)),
            None => (self.config.width, self.config.height),
        };
        if let Some(d) = self.displays.get(self.current) {
            let (w, h) = fit_display_aspect(d.width, d.height, cap_w, cap_h);
            cfg.width = w;
            cfg.height = h;
        } else {
            cfg.width = cap_w;
            cfg.height = cap_h;
        }
        cfg
    }

    /// Update the dynamic resolution cap (`Responsive` mode uses 1280×720 for
    /// 2.25× lower pixel volume and faster 60 fps encode). Restarts capture
    /// cleanly only if the fitted capture dimensions actually changed while live.
    pub(crate) fn set_resolution_cap(&mut self, cap: Option<(u32, u32)>) {
        if self.resolution_cap == cap {
            return;
        }
        let prev = self.fitted_config();
        self.resolution_cap = cap;
        let next = self.fitted_config();
        if self.handle.is_none() || (prev.width == next.width && prev.height == next.height) {
            return;
        }
        match platform_capture::start_capture(next.clone(), self.current, self.frame_tx.clone()) {
            Ok(handle) => {
                let token = handle.restore_token();
                self.handle = Some(handle);
                self.absorb_restore_token(token);
                self.force_keyframe.store(true, Ordering::Relaxed);
                tracing::info!(
                    width = next.width,
                    height = next.height,
                    "capture resolution updated for quality mode"
                );
            }
            Err(e) => tracing::warn!(error=%e, "failed to restart capture for resolution cap"),
        }
    }

    /// Persist a portal restore token the capture backend just obtained, so the
    /// next session (and next daemon start) re-grants without a consent prompt.
    /// A no-op unless the token is new and we have an identity to encrypt the
    /// settings store with. Also updates the in-memory config so later restarts
    /// this session reuse it.
    fn absorb_restore_token(&mut self, token: Option<String>) {
        let Some(token) = token else { return };
        if self.config.restore_token.as_deref() == Some(token.as_str()) {
            return; // unchanged — nothing to persist
        }
        self.config.restore_token = Some(token.clone());
        let Some(identity) = self.identity.clone() else {
            return;
        };
        let path = crate::settings::SettingsStore::default_path();
        // Hold the settings lock across load-modify-save so a concurrent
        // `rmdd set` can't clobber this write (or vice versa).
        let _lock = match crate::settings::lock(&path) {
            Ok(l) => l,
            Err(e) => {
                tracing::warn!(error = %e, "failed to lock settings to persist restore token");
                return;
            }
        };
        match crate::settings::SettingsStore::load(&identity, &path) {
            Ok(mut store) => {
                store.set(crate::settings::KEY_SCREENCAST_RESTORE_TOKEN, token);
                match store.save(&identity, &path) {
                    Ok(()) => tracing::info!(
                        "saved Wayland screencast restore token (future sessions skip the consent prompt)"
                    ),
                    Err(e) => tracing::warn!(error = %e, "failed to save screencast restore token"),
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "failed to open settings to persist restore token")
            }
        }
    }

    /// Start capturing the current display (viewer connected). Idempotent.
    /// Whether a capture session is currently live. Used by the system-mode agent
    /// (Linux) to retry capture start after unlocking; unused elsewhere.
    #[cfg(target_os = "linux")]
    pub(crate) fn is_capturing(&self) -> bool {
        self.handle.is_some()
    }

    pub(crate) fn resume(&mut self) {
        if self.handle.is_some() {
            return;
        }
        match platform_capture::start_capture(
            self.fitted_config(),
            self.current,
            self.frame_tx.clone(),
        ) {
            Ok(h) => {
                let token = h.restore_token();
                self.handle = Some(h);
                self.absorb_restore_token(token);
                self.force_keyframe.store(true, Ordering::Relaxed);
                tracing::info!(display = self.current, "capture started (viewer connected)");
            }
            Err(e) => tracing::error!(error=%e, "failed to start capture on viewer connect"),
        }
    }

    /// Stop capturing (viewer disconnected) — drops the session, so the OS-level
    /// screen-capture indicator goes away while idle. Idempotent.
    pub(crate) fn pause(&mut self) {
        if let Some(handle) = self.handle.take() {
            // The portal grant resolves asynchronously (non-blocking start), so the
            // restore token usually isn't available until well after resume(). Grab
            // it now, as the session ends, and persist it — so the NEXT connect (and
            // every connect after a restart) re-grants headlessly with no prompt.
            self.absorb_restore_token(handle.restore_token());
            tracing::info!("capture stopped (no viewer connected)");
        }
    }

    /// The host's displays as protocol descriptors (id = enumeration index).
    fn descriptors(&self) -> Vec<proto::DisplayDescriptor> {
        self.displays
            .iter()
            .map(|d| proto::DisplayDescriptor {
                id: d.index as u32,
                width: d.width,
                height: d.height,
                name: format!("Display {}", d.index + 1),
                primary: d.index == 0,
            })
            .collect()
    }

    /// Set whether the OS cursor is baked into the captured video, restarting the
    /// live stream if the setting actually changed while capturing. A viewer that
    /// renders its own cursor asks for `false` so the pointer isn't subject to the
    /// video pipeline's latency (it draws the cursor locally instead). A no-op when
    /// unchanged, so re-Hellos on the same session don't churn the capture.
    pub(crate) fn set_show_cursor(&mut self, show: bool) {
        if self.config.show_cursor == show {
            return;
        }
        self.config.show_cursor = show;
        if self.handle.is_none() {
            return; // not capturing yet — the next resume() picks up the new config
        }
        match platform_capture::start_capture(
            self.fitted_config(),
            self.current,
            self.frame_tx.clone(),
        ) {
            Ok(handle) => {
                let token = handle.restore_token();
                self.handle = Some(handle); // dropping the old session stops it
                self.absorb_restore_token(token);
                self.force_keyframe.store(true, Ordering::Relaxed);
                tracing::info!(show_cursor = show, "capture cursor visibility changed");
            }
            Err(e) => tracing::warn!(error=%e, "failed to restart capture for cursor change"),
        }
    }

    /// Switch capture to display `id` (a no-op if already current or invalid).
    pub(crate) fn select(&mut self, id: u32) {
        let idx = id as usize;
        if idx == self.current {
            return;
        }
        if idx >= self.displays.len().max(1) {
            tracing::warn!(id, "select_display: no such display");
            return;
        }
        self.current = idx;
        // Only (re)start the stream if we're currently capturing (a viewer is
        // connected); otherwise just remember the choice for the next `resume`.
        if self.handle.is_none() {
            return;
        }
        match platform_capture::start_capture(self.fitted_config(), idx, self.frame_tx.clone()) {
            Ok(handle) => {
                let token = handle.restore_token();
                self.handle = Some(handle); // dropping the old session stops it
                self.absorb_restore_token(token);
                self.force_keyframe.store(true, Ordering::Relaxed);
                tracing::info!(display = idx, "switched captured display");
            }
            Err(e) => tracing::warn!(error=%e, id, "failed to switch display"),
        }
    }

    /// Create/resize (`Some(spec)`) or tear down (`None`) a viewer-matched
    /// virtual display and switch capture onto it cleanly.
    pub(crate) fn set_match_display(
        &mut self,
        spec: Option<crate::virtual_display::VirtualDisplaySpec>,
    ) -> bool {
        match spec {
            Some(spec) => {
                let was_existing = self.virtual_display.is_some();
                let prev_count = self.displays.len();
                let res = if let Some(vd) = self.virtual_display.as_mut() {
                    vd.resize(spec)
                } else {
                    match crate::virtual_display::VirtualDisplay::create(
                        "RTCI Virtual Display",
                        spec,
                    ) {
                        Ok(vd) => {
                            self.saved_display = Some(self.current);
                            self.virtual_display = Some(vd);
                            Ok(())
                        }
                        Err(e) => Err(e),
                    }
                };
                if let Err(e) = res {
                    tracing::warn!(error = %e, "match_display request failed");
                    return false;
                }
                // Wait briefly for CoreGraphics / ScreenCaptureKit to register
                // the newly created virtual monitor (or its updated geometry) in
                // `list_displays()`. HiDPI displays report 2x backing pixels.
                let matches_spec = |d: &capture::DisplayInfo| {
                    (d.width == spec.width && d.height == spec.height)
                        || (d.width == spec.width.saturating_mul(2)
                            && d.height == spec.height.saturating_mul(2))
                };
                let mut refreshed = platform_capture::list_displays().unwrap_or_default();
                for _ in 0..20 {
                    let ready = if was_existing {
                        refreshed.iter().any(matches_spec)
                    } else {
                        refreshed.len() > prev_count
                    };
                    if ready {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                    refreshed = platform_capture::list_displays().unwrap_or_default();
                }
                if refreshed.is_empty() {
                    return false;
                }
                self.displays = refreshed;
                let target_idx = self
                    .displays
                    .iter()
                    .position(matches_spec)
                    .unwrap_or_else(|| self.displays.len().saturating_sub(1));
                self.current = target_idx;
                if self.handle.is_some() {
                    match platform_capture::start_capture(
                        self.fitted_config(),
                        target_idx,
                        self.frame_tx.clone(),
                    ) {
                        Ok(handle) => {
                            let token = handle.restore_token();
                            self.handle = Some(handle);
                            self.absorb_restore_token(token);
                            self.force_keyframe.store(true, Ordering::Relaxed);
                            tracing::info!(
                                display = target_idx,
                                width = spec.width,
                                height = spec.height,
                                hidpi = spec.hidpi,
                                "switched capture to viewer-matched virtual display"
                            );
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "failed to capture virtual display");
                        }
                    }
                }
                true
            }
            None => {
                if self.virtual_display.take().is_none() {
                    return false;
                }
                // Give CoreGraphics a moment to drop the virtual display before
                // re-enumerating physical monitors.
                std::thread::sleep(Duration::from_millis(80));
                self.displays = platform_capture::list_displays().unwrap_or_default();
                let restored = self
                    .saved_display
                    .take()
                    .unwrap_or(0)
                    .min(self.displays.len().saturating_sub(1));
                self.current = restored;
                if self.handle.is_some() {
                    match platform_capture::start_capture(
                        self.fitted_config(),
                        restored,
                        self.frame_tx.clone(),
                    ) {
                        Ok(handle) => {
                            let token = handle.restore_token();
                            self.handle = Some(handle);
                            self.absorb_restore_token(token);
                            self.force_keyframe.store(true, Ordering::Relaxed);
                            tracing::info!(
                                display = restored,
                                "restored capture to physical display after removing virtual display"
                            );
                        }
                        Err(e) => {
                            tracing::warn!(error = %e, "failed to restore physical display capture");
                        }
                    }
                }
                true
            }
        }
    }
}

/// How long the encode thread waits for a new captured frame before falling
/// through to its idle path. Small enough (one 60 Hz frame) that a keyframe
/// request or a paced frame is answered almost immediately, large enough not
/// to spin.
const ENCODE_POLL: Duration = Duration::from_millis(16);
/// Wall-clock period for a keyframe when no new frame is arriving. Long enough
/// that static screens don't thrash hardware encoder rate control every 2 s
/// (PLI / NACK still trigger immediate keyframes on loss), while still
/// refreshing on-change capture backends that deliver nothing while static.
const KEYFRAME_INTERVAL: Duration = Duration::from_secs(5);

/// Whether the encode thread should emit a keyframe on its idle path (no new frame
/// this interval). True when a keyframe was explicitly requested — a viewer join,
/// display switch, or an inbound RTCP PLI / data-channel `RequestKeyframe` — or when
/// the periodic interval has elapsed since we last sent anything. Factored out as a
/// pure predicate so it can be unit-tested without a live capture/transport.
fn should_emit_idle_keyframe(force_pending: bool, since_last_send: Duration) -> bool {
    force_pending || since_last_send >= KEYFRAME_INTERVAL
}

/// Crop/scale to the active zoom (if any) and encode one frame, handing any output
/// access unit to the transport. Shared by the live-frame and idle-keyframe paths so
/// both apply zoom, bitrate, and packetization identically. When no zoom is active
/// `crop_scale` returns `None` and the frame is encoded untouched (zero added cost).
///
/// Returns `Some((bytes, is_keyframe))` when an encoded frame was emitted and
/// queued on the transport.
fn encode_and_send(
    encoder: &mut dyn codec::Encoder,
    scaler: &mut codec::Scaler,
    zoom: &Arc<Mutex<codec::CropRect>>,
    sender: &TransportSender,
    frame: &capture::Frame,
    ts_micros: u64,
    force_keyframe: bool,
) -> Option<(usize, bool)> {
    let rect = *zoom.lock().unwrap();
    let (data, width, height, stride) = match scaler.crop_scale(
        &frame.data,
        frame.width,
        frame.height,
        frame.bytes_per_row,
        rect,
        frame.width,
        frame.height,
    ) {
        Some(scaled) => (scaled, frame.width, frame.height, frame.width * 4),
        None => (
            frame.data.as_ref(),
            frame.width,
            frame.height,
            frame.bytes_per_row,
        ),
    };
    match encoder.encode(data, width, height, stride, ts_micros, force_keyframe) {
        Ok(Some(ef)) => {
            let bytes = ef.data.len();
            let is_kf = ef.is_keyframe;
            sender.send_video(ef.data, ef.is_keyframe, ef.capture_ts_micros);
            Some((bytes, is_kf))
        }
        Ok(None) => None,
        Err(e) => {
            tracing::warn!(error=%e, "encode error");
            None
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_encode_thread(
    cfg: &HostConfig,
    sender: TransportSender,
    force_keyframe: Arc<AtomicBool>,
    authorized: Arc<AtomicBool>,
    frame_rx: mpsc::Receiver<capture::Frame>,
    zoom: Arc<Mutex<codec::CropRect>>,
    viewport_hint: Arc<Mutex<Option<proto::ViewportHint>>>,
    stream_quality: Arc<Mutex<StreamQuality>>,
    clock_epoch: Instant,
) -> anyhow::Result<()> {
    let enc_cfg = codec::EncoderConfig {
        width: cfg.width,
        height: cfg.height,
        fps: cfg.fps,
        bitrate_bps: cfg.bitrate_bps,
        high_profile: true,
    };
    let video_codec = cfg.video_codec;
    std::thread::Builder::new()
        .name("rmd-encode".into())
        .spawn(move || {
            let mut active_codec = video_codec;
            let mut encoder = match codec::new_encoder(active_codec, enc_cfg) {
                Ok(e) => e,
                Err(e) if active_codec == codec::VideoCodec::H265 => {
                    tracing::warn!(
                        error = %e,
                        "H.265 encoder unavailable; falling back to H.264"
                    );
                    active_codec = codec::VideoCodec::H264;
                    match codec::new_encoder(active_codec, enc_cfg) {
                        Ok(e) => e,
                        Err(e2) => {
                            tracing::error!(error=%e2, "H.264 fallback encoder init failed");
                            return;
                        }
                    }
                }
                Err(e) => {
                    tracing::error!(error=%e, "encoder init failed");
                    return;
                }
            };
            // Reused across frames; only does work when a zoom is active.
            let mut scaler = codec::Scaler::new();
            // Crisp lossless PNG tile engine for locally-zoomed viewers.
            let mut refiner = crate::viewport::ViewportRefiner::new();
            // The most recent raw frame, retained so we can re-emit a keyframe while
            // the screen is static (an on-change capture backend delivers nothing
            // then). `Frame.data` is `Bytes`, so holding it is a cheap Arc bump.
            let mut last_frame: Option<capture::Frame> = None;
            let mut last_sent = Instant::now();
            let mut pending_frame = false;
            // Lightweight 5-second stream telemetry window for live diagnostics.
            let mut stats_since = Instant::now();
            let mut stats_frames: u32 = 0;
            let mut stats_keyframes: u32 = 0;
            let mut stats_bytes: u64 = 0;
            let mut stats_encode_us: u64 = 0;
            let mut stats_pacer_skips: u32 = 0;
            let mut stats_dropped: u32 = 0;
            let send_tiles = |envs: Vec<proto::Envelope>| {
                if !authorized.load(Ordering::Relaxed) {
                    return;
                }
                for env in envs {
                    if !authorized.load(Ordering::Relaxed) {
                        break;
                    }
                    sender.send_data(Bytes::from(proto::encode(&env)));
                }
            };
            loop {
                let quality = *stream_quality.lock().unwrap();
                let min_frame_gap = quality
                    .max_fps
                    .map(|fps| Duration::from_secs_f64(1.0 / f64::from(fps.max(1))));
                let wait = if sender.is_pacer_paused() {
                    // Sleep up to ENCODE_POLL while the pacer drains instead of
                    // busy-spinning on a pending frame.
                    ENCODE_POLL
                } else if pending_frame {
                    min_frame_gap
                        .map(|gap| gap.saturating_sub(last_sent.elapsed()).min(ENCODE_POLL))
                        .unwrap_or(Duration::ZERO)
                } else {
                    ENCODE_POLL
                };

                // Wait for the next captured frame, but wake on a timeout so the idle
                // path (or a rate-paced / pacer-unpaused pending frame) runs promptly.
                let frame = match frame_rx.recv_timeout(wait) {
                    Ok(mut frame) => {
                        // Keep-latest: if we fell behind (encoding slower than capture,
                        // or a slow link backing the pipeline up), skip straight to the
                        // newest captured frame and drop the stale ones. The
                        // capture→encode channel is unbounded and FIFO, so without this
                        // the encoder perpetually works on old frames and latency grows
                        // without bound ("minutes behind"). A screen share only ever
                        // wants the freshest frame; dropping *raw* frames is safe (unlike
                        // dropping encoded P-frames, which would corrupt the stream) — it
                        // just lowers the effective FPS.
                        let mut dropped = 0u32;
                        while let Ok(newer) = frame_rx.try_recv() {
                            frame = newer;
                            dropped += 1;
                        }
                        if dropped > 0 {
                            stats_dropped = stats_dropped.saturating_add(dropped);
                            tracing::trace!(dropped, "encode: dropped stale frames to stay live");
                        }
                        Some(frame)
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    // Capture closed (controller dropped): exit the thread.
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };

                // Only encode/send once the viewer is authorized (never stream the
                // screen to an unauthorized peer; also avoids RTP before SRTP is up
                // and saves CPU when idle). Still retain the latest frame so we can
                // key-frame immediately once authorized, even on a static screen.
                if !authorized.load(Ordering::Relaxed) {
                    refiner.reset();
                    pending_frame = false;
                    stats_since = Instant::now();
                    stats_frames = 0;
                    stats_keyframes = 0;
                    stats_bytes = 0;
                    stats_encode_us = 0;
                    stats_pacer_skips = 0;
                    stats_dropped = 0;
                    if let Some(f) = frame {
                        last_frame = Some(f);
                    }
                    continue;
                }

                // Track the GCC target (bounded by any viewer cap), quality/latency
                // mode, negotiated video codec (H.265 vs H.264 fallback), and
                // negotiated H.264 profile so the stream adapts live.
                let want_codec = from_transport_codec(sender.negotiated_video_codec());
                if want_codec != active_codec {
                    let mut next_cfg = enc_cfg;
                    next_cfg.high_profile = sender.negotiated_h264_high_profile();
                    next_cfg.fps = quality.max_fps.unwrap_or(enc_cfg.fps);
                    next_cfg.bitrate_bps = match quality.max_bitrate_bps {
                        Some(cap) => sender.target_bitrate_bps().min(cap),
                        None => sender.target_bitrate_bps(),
                    };
                    match codec::new_encoder(want_codec, next_cfg) {
                        Ok(new_enc) => {
                            tracing::info!(
                                from = active_codec.as_str(),
                                to = want_codec.as_str(),
                                "encode: switched video encoder to match SDP negotiation"
                            );
                            encoder = new_enc;
                            active_codec = want_codec;
                            force_keyframe.store(true, Ordering::Relaxed);
                        }
                        Err(e) => {
                            tracing::warn!(
                                codec = want_codec.as_str(),
                                error = %e,
                                "encode: could not switch video encoder; keeping active codec"
                            );
                        }
                    }
                }
                let target_bps = match quality.max_bitrate_bps {
                    Some(cap) => sender.target_bitrate_bps().min(cap),
                    None => sender.target_bitrate_bps(),
                };
                encoder.set_target_bitrate(target_bps);
                encoder.set_target_fps(quality.max_fps.unwrap_or(enc_cfg.fps));
                encoder.set_h264_high_profile(sender.negotiated_h264_high_profile());
                encoder.set_quality_mode(quality.mode);
                encoder.set_chroma_and_hdr(quality.chroma, quality.hdr10);
                sender.set_hdr_color_space(encoder.is_hdr10_active());

                // In Responsive mode, pause lossless zoomed PNG bursts so SCTP
                // mouse input never competes with multi-packet PNG tiles.
                let active_hint = if quality.mode == proto::QualityMode::Responsive {
                    refiner.reset();
                    None
                } else {
                    *viewport_hint.lock().unwrap()
                };
                let zoom_is_full = zoom.lock().unwrap().is_full();

                if let Some(f) = frame {
                    last_frame = Some(f);
                    pending_frame = true;
                }

                // Honor `rtci`'s pacer backpressure: if the outbound pacer queue
                // exceeded half its latency bound, hold off encoding new frames
                // (while still keeping `last_frame` updated with keep-latest) so
                // the queue drains cleanly instead of building multi-second lag or
                // forcing pacer frame discards.
                if sender.is_pacer_paused() {
                    if pending_frame {
                        stats_pacer_skips = stats_pacer_skips.saturating_add(1);
                    }
                } else {
                    let force_pending = force_keyframe.load(Ordering::Relaxed);
                    let due_for_fps = min_frame_gap.is_none_or(|gap| last_sent.elapsed() >= gap);

                    if pending_frame && (force_pending || due_for_fps) {
                        if let Some(frame) = last_frame.as_ref() {
                            let force = force_keyframe.swap(false, Ordering::Relaxed);
                            let ts = frame.capture_ts_micros;
                            let t0 = Instant::now();
                            let emitted = encode_and_send(
                                encoder.as_mut(),
                                &mut scaler,
                                &zoom,
                                &sender,
                                frame,
                                ts,
                                force,
                            );
                            let enc_us = t0.elapsed().as_micros() as u64;
                            if force && emitted.is_none() {
                                force_keyframe.store(true, Ordering::Relaxed);
                            }
                            let now = Instant::now();
                            if let Some((bytes, is_kf)) = emitted {
                                last_sent = now;
                                stats_frames = stats_frames.saturating_add(1);
                                stats_bytes = stats_bytes.saturating_add(bytes as u64);
                                stats_encode_us = stats_encode_us.saturating_add(enc_us);
                                if is_kf {
                                    stats_keyframes = stats_keyframes.saturating_add(1);
                                }
                            }
                            pending_frame = false;
                            let tiles =
                                refiner.on_frame(frame, active_hint.as_ref(), zoom_is_full, now);
                            send_tiles(tiles);
                        }
                    } else if !pending_frame {
                        // No new frame this interval. Re-emit a keyframe if one was
                        // requested (PLI / RequestKeyframe / join) or the periodic interval
                        // elapsed, so a static screen still recovers from loss and refreshes
                        // late joiners — the encoder's own periodic IDR never fires here
                        // because we never call `encode()` without a frame.
                        if let Some(frame) = last_frame.as_ref()
                            && should_emit_idle_keyframe(force_pending, last_sent.elapsed())
                        {
                            force_keyframe.store(false, Ordering::Relaxed);
                            let ts = clock_epoch.elapsed().as_micros() as u64;
                            let t0 = Instant::now();
                            let emitted = encode_and_send(
                                encoder.as_mut(),
                                &mut scaler,
                                &zoom,
                                &sender,
                                frame,
                                ts,
                                true,
                            );
                            let enc_us = t0.elapsed().as_micros() as u64;
                            if let Some((bytes, is_kf)) = emitted {
                                last_sent = Instant::now();
                                stats_frames = stats_frames.saturating_add(1);
                                stats_bytes = stats_bytes.saturating_add(bytes as u64);
                                stats_encode_us = stats_encode_us.saturating_add(enc_us);
                                if is_kf {
                                    stats_keyframes = stats_keyframes.saturating_add(1);
                                }
                            } else if force_pending {
                                force_keyframe.store(true, Ordering::Relaxed);
                            }
                        }
                        let tiles = refiner.on_idle(
                            last_frame.as_ref(),
                            active_hint.as_ref(),
                            zoom_is_full,
                            Instant::now(),
                        );
                        send_tiles(tiles);
                    }
                }

                let stats_elapsed = stats_since.elapsed();
                if stats_elapsed >= Duration::from_secs(5) {
                    if stats_frames > 0 || stats_pacer_skips > 0 {
                        let secs = stats_elapsed.as_secs_f64();
                        let fps = f64::from(stats_frames) / secs;
                        let actual_kbps = ((stats_bytes as f64 * 8.0) / (secs * 1000.0)) as u32;
                        let avg_enc_ms = if stats_frames > 0 {
                            (stats_encode_us as f64 / f64::from(stats_frames)) / 1000.0
                        } else {
                            0.0
                        };
                        tracing::info!(
                            fps = format_args!("{fps:.1}"),
                            actual_kbps,
                            target_kbps = target_bps / 1000,
                            keyframes = stats_keyframes,
                            avg_enc_ms = format_args!("{avg_enc_ms:.1}"),
                            pacer_skips = stats_pacer_skips,
                            dropped = stats_dropped,
                            mode = ?quality.mode,
                            chroma_444 = encoder.is_444_active(),
                            hdr10 = encoder.is_hdr10_active(),
                            "encode: stream stats (5s)"
                        );
                    }
                    stats_since = Instant::now();
                    stats_frames = 0;
                    stats_keyframes = 0;
                    stats_bytes = 0;
                    stats_encode_us = 0;
                    stats_pacer_skips = 0;
                    stats_dropped = 0;
                }
            }
            tracing::info!("encode thread ended (capture closed)");
        })?;
    Ok(())
}

/// Wrap a host → viewer sender so it sends only while the peer is authorized.
/// Used for every host-originated data (clipboard, file-transfer frames): the
/// authorization gate on inbound messages alone would still let the host *push*
/// to a peer that merely completed DTLS (H4).
fn gate_on<F>(authorized: Arc<AtomicBool>, send: F) -> impl Fn(proto::Envelope) + Send + Sync
where
    F: Fn(proto::Envelope) + Send + Sync,
{
    move |env| {
        if authorized.load(Ordering::Relaxed) {
            send(env)
        } else {
            tracing::debug!("not sending to an unauthorized peer");
        }
    }
}

/// How long a peer may stay DTLS-connected without an accepted `Hello` before
/// the host drops it. Long enough for a person to type the connection password
/// (the viewer prompts after the first ack).
const AUTH_TIMEOUT: Duration = Duration::from_secs(90);
/// Unaccepted `Hello`s one peer connection may send (the password dialogue is
/// one Hello per attempt, and the throttle slows them) before it is dropped.
const MAX_HELLOS_PER_CONNECTION: u32 = 8;

/// What [`handle_control`] did with a message, for the session loop's
/// peer-dropping policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ControlOutcome {
    /// A `Hello` was accepted: the peer is authorized.
    Accepted,
    /// A `Hello` was rejected (version, codec, identity): drop the peer.
    Rejected,
    /// A `Hello` passed the identity checks but the password is missing / wrong /
    /// throttled: the peer may retry (bounded by `MAX_HELLOS_PER_CONNECTION`).
    PasswordPending,
    /// Anything else (or a message dropped by a gate).
    Other,
}

/// The authorization gate, as a pure predicate so a regression test can pin the
/// exact allowlist. Before a viewer is authorized (its `Hello` accepted), ONLY a
/// `Hello` may be processed; every other control message — input injection, file
/// transfer, clipboard, keyframe, display switch, ping — must be dropped. This is
/// what actually enforces `require_authorization`; the HelloAck alone gates
/// nothing. A future refactor that widens this (e.g. lets `Input` through before
/// authorization) re-opens the pre-auth-RCE hole, so it is tested exhaustively.
fn authorization_permits(payload: &Payload, authorized: bool) -> bool {
    authorized || matches!(payload, Payload::Hello(_))
}

/// The view-only gate, as a pure predicate: while the session is view-only (the
/// viewer sent `ViewOnly { enabled: true }`), `Input` events are dropped on the
/// HOST, so a modified viewer that ignores its own view-only toggle still can't
/// inject. Every other control message (ping, clipboard, display switch, the
/// `ViewOnly` toggle itself…) is unaffected.
fn view_only_suppresses(payload: &Payload, view_only: bool) -> bool {
    view_only && matches!(payload, Payload::Input(_) | Payload::Gamepad(_))
}

/// Whether a viewer's supplied connection password satisfies the host's. `None`
/// configured → no password required (always ok). Constant-time comparison.
fn verify_connect_password(configured: Option<&str>, supplied: &str) -> bool {
    match configured {
        None => true,
        Some(expected) => ct_eq(expected.as_bytes(), supplied.as_bytes()),
    }
}

/// Brute-force throttle for the connection password, in two layers. In
/// password-only mode the password is the sole gate, so an attacker who can
/// complete DTLS could otherwise guess without limit:
///
/// - **Per connection:** after [`THROTTLE_AFTER`] misses each further attempt
///   is locked out for an escalating window capped at [`THROTTLE_MAX_SECS`];
///   reset when the peer disconnects (a reconnect costs a DTLS handshake).
/// - **Host-global (M6):** failures from *every* connection accumulate for the
///   host's lifetime; after [`GLOBAL_THROTTLE_AFTER`] of them the host refuses
///   password checks for [`GLOBAL_THROTTLE_BASE_SECS`], doubling per further
///   failure up to [`GLOBAL_THROTTLE_MAX_SECS`]. Reconnecting does not help.
///
/// A correct password clears both.
struct PasswordThrottle {
    failures: u32,
    locked_until: Option<Instant>,
    global_failures: u32,
    global_locked_until: Option<Instant>,
}

/// Misses before the per-connection lockout kicks in.
const THROTTLE_AFTER: u32 = 3;
/// Maximum per-connection lockout window.
const THROTTLE_MAX_SECS: u64 = 30;
/// Misses from any peer before the host-global lockout kicks in.
const GLOBAL_THROTTLE_AFTER: u32 = 10;
/// First host-global lockout window; doubles per further failure.
const GLOBAL_THROTTLE_BASE_SECS: u64 = 30;
/// Longest host-global lockout window (one hour).
const GLOBAL_THROTTLE_MAX_SECS: u64 = 3600;

impl PasswordThrottle {
    fn new() -> Self {
        Self {
            failures: 0,
            locked_until: None,
            global_failures: 0,
            global_locked_until: None,
        }
    }

    /// True while a lockout window — per connection or host-global — is active
    /// (reject without evaluating a guess).
    fn locked(&self) -> bool {
        self.locked_at(Instant::now())
    }

    fn locked_at(&self, now: Instant) -> bool {
        self.locked_until.is_some_and(|t| now < t)
            || self.global_locked_until.is_some_and(|t| now < t)
    }

    /// Record a wrong guess and arm/extend the lockouts once past the grace counts.
    fn record_failure(&mut self) {
        self.record_failure_at(Instant::now());
    }

    fn record_failure_at(&mut self, now: Instant) {
        self.failures = self.failures.saturating_add(1);
        if self.failures >= THROTTLE_AFTER {
            let steps = (self.failures - THROTTLE_AFTER + 1) as u64;
            let secs = (steps * 2).min(THROTTLE_MAX_SECS);
            self.locked_until = Some(now + Duration::from_secs(secs));
        }
        self.global_failures = self.global_failures.saturating_add(1);
        if self.global_failures >= GLOBAL_THROTTLE_AFTER {
            let exp = (self.global_failures - GLOBAL_THROTTLE_AFTER).min(20);
            let secs = GLOBAL_THROTTLE_BASE_SECS
                .saturating_mul(1u64 << exp)
                .min(GLOBAL_THROTTLE_MAX_SECS);
            self.global_locked_until = Some(now + Duration::from_secs(secs));
        }
    }

    /// The peer disconnected: fresh per-connection state. The host-global
    /// counter is kept — that is the point of it.
    fn reset(&mut self) {
        self.failures = 0;
        self.locked_until = None;
    }

    /// A correct password: clear both layers.
    fn clear(&mut self) {
        self.reset();
        self.global_failures = 0;
        self.global_locked_until = None;
    }
}

/// Constant-time byte comparison (length may leak; a password's length is not the
/// secret). Avoids a timing oracle on the password compare.
fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

// This dispatcher legitimately depends on the whole session's control surface
// (transport, injector, clipboard, files, capture, access, identity, codec); the
// authorization gate added one more. Splitting it would only scatter that state.
#[allow(clippy::too_many_arguments)]
fn handle_control(
    bytes: &[u8],
    send: &dyn Fn(proto::Envelope),
    set_max_bitrate: &dyn Fn(Option<u32>),
    export_diagnostics: &dyn Fn() -> Option<String>,
    injector: &mut Option<Box<dyn input::Injector>>,
    clipboard: &ClipboardSync,
    files: &mut FileTransfers,
    video: &mut dyn VideoPlane,
    access: &AccessControl,
    authorized: &AtomicBool,
    binding: Option<&[u8; 32]>,
    peer_fingerprint: &str,
    host_identity: Option<&crate::identity::DeviceIdentity>,
    device_name: &str,
    host_codec: proto::VideoCodec,
    host_bitrate_bps: u32,
    host_fps: u32,
    connect_password: Option<&str>,
    pw_throttle: &mut PasswordThrottle,
    zoom: &Mutex<codec::CropRect>,
    viewport_hint: &Mutex<Option<proto::ViewportHint>>,
    stream_quality: &Mutex<StreamQuality>,
    view_only: &mut bool,
) -> ControlOutcome {
    let env = match proto::decode(bytes) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!(error=%e, "undecodable control message");
            return ControlOutcome::Other;
        }
    };
    let Some(payload) = env.payload else {
        return ControlOutcome::Other;
    };

    // AUTHORIZATION GATE. Only a `Hello` is processed before the viewer is
    // authorized; every other message (input injection, file transfer, clipboard,
    // display switch, keyframe/ping) is dropped until an accepted Hello sets
    // `authorized`. This is what actually enforces `require_authorization` — the
    // HelloAck alone gates nothing.
    if !authorization_permits(&payload, authorized.load(Ordering::Relaxed)) {
        tracing::debug!("dropping control message from unauthorized viewer");
        return ControlOutcome::Other;
    }

    // VIEW-ONLY GATE. Host-side enforcement of the viewer's `ViewOnly` toggle:
    // while on, input events are dropped here regardless of what the viewer sends.
    if view_only_suppresses(&payload, *view_only) {
        tracing::debug!("dropping input event: session is view-only");
        return ControlOutcome::Other;
    }

    // File-transfer payloads are handled by the transfer manager (only reached
    // once authorized, per the gate above).
    if files.handle(&payload) {
        return ControlOutcome::Other;
    }
    match payload {
        Payload::Hello(h) => {
            // 1. Protocol compatibility, 2. the viewer can decode our codec, then
            // 3. unattended-access authorization.
            let decision = proto::check_compatibility(env.protocol_major)
                .map_err(|e| format!("{e}"))
                .and_then(|()| check_codec_compatible(&h, host_codec))
                .and_then(|()| access.authorize(&h, binding));
            // 4. Connection password (RealVNC-style). Checked separately from the
            // chain above so a missing/wrong password gets a *distinguishable* ack
            // (`password_required`), prompting the viewer to ask + retry — but only
            // once the device-identity checks passed, so we never prompt an
            // otherwise-rejected peer. Brute-force throttled per connection (M5).
            // Every ack the host sends carries its identity proof (bound to this
            // DTLS session), the `password_required` ones included: the viewer
            // authenticates the host BEFORE it discloses the connection password.
            let signed = |ack: proto::Envelope| match (host_identity, binding) {
                (Some(id), Some(binding)) => proto::with_host_proof(
                    ack,
                    id.public_key_bytes().to_vec(),
                    id.access_proof(crate::identity::ProofRole::Host, binding)
                        .to_vec(),
                ),
                (Some(_), None) => {
                    tracing::error!("no DTLS session binding; sending an unsigned HelloAck");
                    ack
                }
                (None, _) => ack,
            };
            if decision.is_ok() {
                if pw_throttle.locked() {
                    authorized.store(false, Ordering::Relaxed);
                    let ack = signed(proto::hello_ack_password_required(
                        "too many password attempts; wait and retry",
                    ));
                    send(ack);
                    tracing::warn!(
                        viewer = ?h.device_name,
                        peer = %peer_fingerprint,
                        failures = pw_throttle.failures,
                        global_failures = pw_throttle.global_failures,
                        "connection-password attempts throttled"
                    );
                    return ControlOutcome::PasswordPending;
                }
                if !verify_connect_password(connect_password, &h.password) {
                    pw_throttle.record_failure();
                    authorized.store(false, Ordering::Relaxed);
                    let ack = signed(proto::hello_ack_password_required(
                        "connection password required",
                    ));
                    send(ack);
                    tracing::warn!(
                        viewer = ?h.device_name,
                        peer = %peer_fingerprint,
                        failures = pw_throttle.failures,
                        global_failures = pw_throttle.global_failures,
                        "viewer supplied wrong/no connection password"
                    );
                    return ControlOutcome::PasswordPending;
                }
                // Correct password — clear any accumulated backoff, host-wide.
                pw_throttle.clear();
            }
            match decision {
                Ok(()) => {
                    // Authorize this session: unblocks input/capture/video/file/
                    // clipboard handling and starts the screen stream.
                    authorized.store(true, Ordering::Relaxed);
                    // If the viewer renders its own cursor, drop the OS cursor from
                    // the capture (set before resume so the stream starts cursor-less)
                    // — the pointer is then lag-free client-side, not pipelined video.
                    let client_cursor = h.features & proto::FEATURE_CLIENT_CURSOR != 0;
                    video.set_show_cursor(!client_cursor);
                    video.resume();
                    // Prove the host's identity bound to this DTLS session so the
                    // viewer can authenticate the real endpoint (closes A2 MITM).
                    let ack = signed(proto::hello_ack_ok(device_name, 0, host_codec));
                    send(ack);
                    // Advertise the host's displays so the viewer can switch monitors.
                    let list = proto::display_list(video.descriptors());
                    send(list);
                    tracing::info!(viewer = ?h.device_name, "viewer accepted");
                    return ControlOutcome::Accepted;
                }
                Err(reason) => {
                    // Stay unauthorized: the peer's subsequent messages keep being
                    // dropped, no screen is streamed, and the session loop drops
                    // the peer connection (H4).
                    authorized.store(false, Ordering::Relaxed);
                    let ack = signed(proto::hello_ack_reject(reason.clone()));
                    send(ack);
                    tracing::warn!(%reason, viewer = ?h.device_name, "rejected viewer");
                    return ControlOutcome::Rejected;
                }
            }
        }
        Payload::Input(ie) => {
            if let (Some(inj), Some(mut ev)) = (injector.as_deref_mut(), ie.event) {
                // Remap pointer coords through the active zoom crop: the viewer
                // sends coords normalized over the *visible* (cropped) region, so
                // `screen = crop.origin + coord * crop.size`. Non-positional events
                // (scroll/key) pass through. `sanitized()` makes a full rect a no-op.
                let rect = zoom.lock().unwrap().sanitized();
                if !rect.is_full() {
                    use proto::input_event::Event;
                    match &mut ev {
                        Event::MouseMove(m) => {
                            m.x = rect.x + m.x * rect.w;
                            m.y = rect.y + m.y * rect.h;
                        }
                        Event::MouseButton(b) => {
                            b.x = rect.x + b.x * rect.w;
                            b.y = rect.y + b.y * rect.h;
                        }
                        _ => {}
                    }
                }
                if let Err(e) = inj.inject(&ev) {
                    tracing::warn!(error=%e, "inject failed");
                }
            }
        }
        Payload::Ping(p) => {
            let pong = proto::pong(p.t_micros);
            send(pong);
        }
        Payload::Clipboard(update) => clipboard.apply_remote(update),
        Payload::RequestKeyframe(_) => video.request_keyframe(),
        Payload::SelectDisplay(sel) => video.select(sel.id),
        Payload::ViewOnly(v) => {
            if v.enabled != *view_only {
                tracing::info!(enabled = v.enabled, "viewer toggled view-only");
            }
            *view_only = v.enabled;
            if v.enabled {
                // Nothing the viewer was holding may stay pressed once its input
                // is cut off (a stuck modifier/button would otherwise persist
                // until it disabled view-only or disconnected).
                if let Some(inj) = injector.as_deref_mut() {
                    inj.release_all();
                }
            }
        }
        Payload::SetZoom(z) => {
            *zoom.lock().unwrap() = codec::CropRect {
                x: z.x,
                y: z.y,
                w: z.w,
                h: z.h,
            }
            .sanitized();
        }
        Payload::ViewportHint(vh) => {
            *viewport_hint.lock().unwrap() = Some(vh);
        }
        Payload::SetQuality(q) => {
            let max_bitrate_bps = if q.max_bitrate_bps == 0 {
                None
            } else {
                Some(
                    q.max_bitrate_bps
                        .clamp(200_000, host_bitrate_bps.max(200_000)),
                )
            };
            let max_fps = if q.max_fps == 0 {
                None
            } else {
                Some(q.max_fps.clamp(5, host_fps.max(120)))
            };
            let mode = proto::QualityMode::try_from(q.mode).unwrap_or(proto::QualityMode::Balanced);
            let chroma = proto::ChromaMode::try_from(q.chroma).unwrap_or(proto::ChromaMode::Yuv420);
            let hdr10 = q.hdr10;
            let next = StreamQuality {
                max_bitrate_bps,
                max_fps,
                mode,
                chroma,
                hdr10,
            };
            *stream_quality.lock().unwrap() = next;
            video.set_resolution_cap(resolution_cap_for_mode(mode));
            set_max_bitrate(max_bitrate_bps);
            tracing::info!(
                max_bitrate_bps = ?max_bitrate_bps,
                max_fps = ?max_fps,
                mode = ?mode,
                chroma = ?chroma,
                hdr10,
                "viewer updated stream bandwidth/quality balance"
            );
        }
        Payload::RequestDiagnostics(req) => {
            if let Some(json) = export_diagnostics() {
                let raw = json.into_bytes();
                if raw.is_empty() || raw.len() > MAX_DIAGNOSTICS_JSON_BYTES {
                    send(proto::diagnostics_chunk(req.request_id, 0, 0, Vec::new()));
                } else {
                    let total_chunks = raw.len().div_ceil(DIAGNOSTICS_CHUNK_BYTES) as u32;
                    for (idx, part) in raw.chunks(DIAGNOSTICS_CHUNK_BYTES).enumerate() {
                        send(proto::diagnostics_chunk(
                            req.request_id,
                            idx as u32,
                            total_chunks,
                            part.to_vec(),
                        ));
                    }
                    tracing::info!(
                        request_id = req.request_id,
                        bytes = raw.len(),
                        chunks = total_chunks,
                        "sent scrubbed host diagnostics bundle"
                    );
                }
            } else {
                send(proto::diagnostics_chunk(req.request_id, 0, 0, Vec::new()));
            }
        }
        Payload::MatchDisplay(req) => {
            let spec = req
                .enabled
                .then_some(crate::virtual_display::VirtualDisplaySpec {
                    width: req.width,
                    height: req.height,
                    hidpi: req.hidpi,
                    refresh_hz: req.refresh_hz,
                });
            if video.set_match_display(spec) {
                send(proto::display_list(video.descriptors()));
                video.request_keyframe();
            }
        }
        Payload::Gamepad(g) => {
            tracing::trace!(
                index = g.index,
                connected = g.connected,
                buttons_mask = format_args!("0x{:x}", g.buttons_mask),
                axes = ?g.axes,
                triggers = ?g.triggers,
                "received remote gamepad state"
            );
        }
        _ => {}
    }
    ControlOutcome::Other
}

/// Log a file-transfer event (the host is headless; the viewer surfaces these
/// in its UI).
fn log_file_event(ev: FileEvent) {
    match ev {
        FileEvent::Offered { name, size, .. } => {
            tracing::info!(%name, size, "incoming file")
        }
        FileEvent::Completed { path, .. } => {
            if let Some(p) = path {
                tracing::warn!(path = %p.display(), "file received");
            }
        }
        FileEvent::Failed { reason, .. } => tracing::warn!(%reason, "file transfer failed"),
        FileEvent::Progress { .. } => {}
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AccessControl, KEYFRAME_INTERVAL, authorization_permits, check_codec_compatible,
        should_emit_idle_keyframe, verify_connect_password, view_only_suppresses,
    };
    use crate::identity::DeviceIdentity;
    use rmd_protocol as proto;
    use rmd_protocol::pb::envelope::Payload;
    use std::collections::HashSet;
    use std::time::Duration;

    /// The encode thread's idle path must emit a keyframe when one was explicitly
    /// requested (PLI / `RequestKeyframe` / join) OR the periodic interval has
    /// elapsed since the last send — and must stay quiet otherwise, so a static
    /// screen isn't re-keyed every poll tick. This is what lets a frozen static
    /// screen recover even though the on-change capture backend delivers no frames.
    #[test]
    fn idle_keyframe_fires_on_request_or_interval_only() {
        assert_eq!(KEYFRAME_INTERVAL, Duration::from_secs(5));
        let short = KEYFRAME_INTERVAL - Duration::from_millis(1);
        // A pending request forces a keyframe immediately, regardless of timing.
        assert!(should_emit_idle_keyframe(true, Duration::ZERO));
        assert!(should_emit_idle_keyframe(true, short));
        // No request, interval not yet elapsed → stay quiet.
        assert!(!should_emit_idle_keyframe(false, Duration::ZERO));
        assert!(!should_emit_idle_keyframe(false, short));
        // No request, but the periodic interval elapsed → periodic refresh fires.
        assert!(should_emit_idle_keyframe(false, KEYFRAME_INTERVAL));
        assert!(should_emit_idle_keyframe(
            false,
            KEYFRAME_INTERVAL + Duration::from_secs(1)
        ));
    }

    fn hello_payload() -> Payload {
        proto::hello("v", proto::Role::Viewer, 0).payload.unwrap()
    }

    /// Regression guard for the pre-authorization RCE hole: before a viewer is
    /// authorized, EVERY control message except `Hello` must be dropped. If a
    /// refactor lets any of these through pre-auth, this fails.
    #[test]
    fn authorization_gate_drops_every_non_hello_before_auth() {
        use proto::pb;
        // The sensitive control surface a peer could abuse before authorizing:
        // input injection, clipboard, file transfer, keyframe, display switch,
        // ping, view-only, audio. None may be processed while unauthorized.
        let gated: Vec<Payload> = vec![
            Payload::Input(pb::InputEvent::default()),
            Payload::Clipboard(pb::ClipboardUpdate::default()),
            Payload::FileOffer(pb::FileOffer::default()),
            Payload::FileChunk(pb::FileChunk::default()),
            Payload::SelectDisplay(pb::SelectDisplay::default()),
            Payload::RequestKeyframe(pb::RequestKeyframe::default()),
            Payload::Ping(pb::Ping::default()),
            Payload::ViewOnly(pb::ViewOnly::default()),
            Payload::Audio(pb::AudioFrame::default()),
            Payload::SetZoom(pb::SetZoom::default()),
            Payload::ViewportHint(pb::ViewportHint::default()),
            Payload::SetQuality(pb::SetQuality::default()),
            Payload::MatchDisplay(pb::MatchDisplay::default()),
            Payload::Gamepad(pb::GamepadState::default()),
            Payload::RequestDiagnostics(pb::RequestDiagnostics::default()),
        ];
        for p in &gated {
            assert!(
                !authorization_permits(p, false),
                "{p:?} must be dropped before authorization"
            );
            // Once authorized, the same messages are allowed through.
            assert!(
                authorization_permits(p, true),
                "{p:?} must pass once authorized"
            );
        }

        // A `Hello` is the ONLY message allowed pre-authorization (it's how a
        // viewer authorizes in the first place); it also passes post-auth.
        let hello = hello_payload();
        assert!(
            authorization_permits(&hello, false),
            "Hello must pass pre-auth"
        );
        assert!(
            authorization_permits(&hello, true),
            "Hello must pass post-auth"
        );
    }

    /// View-only is enforced on the HOST (the protocol doc promises "input
    /// suppressed while enabled"): with view-only on, `Input` is dropped and
    /// everything else — including the `ViewOnly` toggle needed to turn it back
    /// off — still passes. With it off, nothing is suppressed.
    #[test]
    fn view_only_gate_drops_only_input_while_enabled() {
        use proto::pb;
        let input = Payload::Input(pb::InputEvent::default());
        assert!(
            view_only_suppresses(&input, true),
            "Input must be dropped while view-only"
        );
        assert!(
            !view_only_suppresses(&input, false),
            "Input must pass when view-only is off"
        );
        let gamepad = Payload::Gamepad(pb::GamepadState::default());
        assert!(
            view_only_suppresses(&gamepad, true),
            "Gamepad must be dropped while view-only"
        );
        assert!(!view_only_suppresses(&gamepad, false));

        let passthrough: Vec<Payload> = vec![
            hello_payload(),
            Payload::Clipboard(pb::ClipboardUpdate::default()),
            Payload::FileOffer(pb::FileOffer::default()),
            Payload::SelectDisplay(pb::SelectDisplay::default()),
            Payload::RequestKeyframe(pb::RequestKeyframe::default()),
            Payload::Ping(pb::Ping::default()),
            Payload::ViewOnly(pb::ViewOnly { enabled: false }),
            Payload::ViewOnly(pb::ViewOnly { enabled: true }),
            Payload::SetZoom(pb::SetZoom::default()),
            Payload::ViewportHint(pb::ViewportHint::default()),
            Payload::SetQuality(pb::SetQuality::default()),
            Payload::MatchDisplay(pb::MatchDisplay::default()),
            Payload::RequestDiagnostics(pb::RequestDiagnostics::default()),
        ];
        for p in &passthrough {
            assert!(
                !view_only_suppresses(p, true),
                "{p:?} must not be suppressed by view-only"
            );
            assert!(!view_only_suppresses(p, false));
        }
    }

    use crate::identity::{ProofRole, session_binding};

    const FP_V: &str = "SHA-256 AA:BB:CC";
    const FP_H: &str = "SHA-256 11:22:33";

    /// Build a viewer `Hello` carrying an access proof bound to `binding`.
    fn authed_hello(id: &DeviceIdentity, binding: &[u8; 32]) -> proto::Hello {
        let env = proto::hello_authenticated(
            "viewer",
            proto::Role::Viewer,
            0,
            id.public_key_bytes().to_vec(),
            id.access_proof(ProofRole::Viewer, binding).to_vec(),
        );
        match env.payload.unwrap() {
            proto::pb::envelope::Payload::Hello(h) => h,
            _ => unreachable!(),
        }
    }

    #[test]
    fn authorize_accepts_bound_proof_and_rejects_mitm() {
        let id = DeviceIdentity::generate().unwrap();
        let binding = session_binding(FP_V, FP_H);
        let hello = authed_hello(&id, &binding);

        let mut authorized = HashSet::new();
        authorized.insert(id.device_id());
        let access = AccessControl {
            require: true,
            authorized,
        };

        // Correct device + matching session binding → accepted.
        assert!(access.authorize(&hello, Some(&binding)).is_ok());

        // Same proof but a DIFFERENT viewer fingerprint (a relay that MITM'd the
        // DTLS and had to present its own cert towards us) → rejected.
        let relay = session_binding("SHA-256 99:88:77", FP_H);
        assert!(access.authorize(&hello, Some(&relay)).is_err());
        // No session at all → rejected.
        assert!(access.authorize(&hello, None).is_err());
    }

    /// H3: the binding covers the HOST's own certificate too. A proof the viewer
    /// made towards another host (same viewer certificate fingerprint, other host
    /// fingerprint) — harvested by that host, or made for an injected answer —
    /// does not verify here, whatever signaling claimed.
    #[test]
    fn authorize_rejects_a_proof_made_towards_another_host() {
        let id = DeviceIdentity::generate().unwrap();
        let mut authorized = HashSet::new();
        authorized.insert(id.device_id());
        let access = AccessControl {
            require: true,
            authorized,
        };
        // Our session: viewer FP_V, our own certificate FP_H.
        let ours = session_binding(FP_V, FP_H);
        // The viewer's proof towards host B (certificate 44:55:66).
        let towards_b = authed_hello(&id, &session_binding(FP_V, "SHA-256 44:55:66"));
        assert!(access.authorize(&towards_b, Some(&ours)).is_err());
        // The genuine proof towards us still passes.
        assert!(
            access
                .authorize(&authed_hello(&id, &ours), Some(&ours))
                .is_ok()
        );
    }

    /// A v2-format proof (no `proof_alg`) is refused even for an authorized
    /// device: the format is versioned and the old one is gone.
    #[test]
    fn authorize_refuses_an_unversioned_proof() {
        let id = DeviceIdentity::generate().unwrap();
        let mut authorized = HashSet::new();
        authorized.insert(id.device_id());
        let access = AccessControl {
            require: true,
            authorized,
        };
        let binding = session_binding(FP_V, FP_H);
        let mut hello = authed_hello(&id, &binding);
        hello.proof_alg = proto::ProofAlg::Unspecified as i32;
        assert!(access.authorize(&hello, Some(&binding)).is_err());
    }

    #[test]
    fn authorize_rejects_unknown_device_and_missing_proof() {
        let id = DeviceIdentity::generate().unwrap();
        let binding = session_binding(FP_V, FP_H);
        let access = AccessControl {
            require: true,
            authorized: HashSet::new(), // empty → nobody authorized
        };
        assert!(
            access
                .authorize(&authed_hello(&id, &binding), Some(&binding))
                .is_err()
        );

        // No proof at all is rejected when authorization is required.
        let bare = match proto::hello("v", proto::Role::Viewer, 0).payload.unwrap() {
            proto::pb::envelope::Payload::Hello(h) => h,
            _ => unreachable!(),
        };
        assert!(access.authorize(&bare, Some(&binding)).is_err());
    }

    /// M6: the connection-password throttle is host-global as well as per
    /// connection: reconnecting (which resets the per-connection layer) does not
    /// buy fresh guesses once the host-wide count is past its threshold, the
    /// lockout grows per further failure up to an hour, and a correct password
    /// clears it.
    #[test]
    fn password_throttle_survives_reconnects_and_backs_off() {
        use super::{
            GLOBAL_THROTTLE_AFTER, GLOBAL_THROTTLE_BASE_SECS, GLOBAL_THROTTLE_MAX_SECS,
            PasswordThrottle,
        };
        use std::time::Instant;
        let mut t = PasswordThrottle::new();
        let t0 = Instant::now();
        // 50 connect / one wrong guess / disconnect cycles.
        let mut locked_at_cycle = None;
        for cycle in 0..50u32 {
            if t.locked_at(t0) {
                locked_at_cycle.get_or_insert(cycle);
            } else {
                t.record_failure_at(t0);
            }
            t.reset(); // disconnect: per-connection state gone, global kept
        }
        let locked = locked_at_cycle.expect("the host-global lockout engages");
        assert_eq!(
            locked, GLOBAL_THROTTLE_AFTER,
            "after {GLOBAL_THROTTLE_AFTER} failures"
        );
        assert!(t.locked_at(t0), "still locked after the last reconnect");
        // The first global window is the base; it is not over 29 s in.
        assert!(t.locked_at(t0 + Duration::from_secs(GLOBAL_THROTTLE_BASE_SECS - 1)));
        assert!(!t.locked_at(t0 + Duration::from_secs(GLOBAL_THROTTLE_BASE_SECS + 1)));
        // Further failures double the window, capped at an hour.
        let later = t0 + Duration::from_secs(GLOBAL_THROTTLE_BASE_SECS + 1);
        t.record_failure_at(later);
        assert!(t.locked_at(later + Duration::from_secs(GLOBAL_THROTTLE_BASE_SECS * 2 - 1)));
        for _ in 0..30 {
            t.record_failure_at(later);
        }
        assert!(t.locked_at(later + Duration::from_secs(GLOBAL_THROTTLE_MAX_SECS - 1)));
        assert!(!t.locked_at(later + Duration::from_secs(GLOBAL_THROTTLE_MAX_SECS + 1)));
        // A correct password clears both layers.
        t.clear();
        assert!(!t.locked_at(later));
        assert_eq!(t.global_failures, 0);
    }

    #[test]
    fn connect_password_gate() {
        // No password configured → any supplied value passes (feature off).
        assert!(verify_connect_password(None, ""));
        assert!(verify_connect_password(None, "whatever"));
        // Configured → exact match required (case-sensitive, constant-time).
        assert!(verify_connect_password(Some("taco"), "taco"));
        assert!(!verify_connect_password(Some("taco"), "Taco"));
        assert!(!verify_connect_password(Some("taco"), ""));
        assert!(!verify_connect_password(Some("taco"), "tacos"));
        assert!(!verify_connect_password(Some("taco"), "tac"));
    }

    #[test]
    fn authorize_is_open_when_not_required() {
        let access = AccessControl {
            require: false,
            authorized: HashSet::new(),
        };
        let bare = match proto::hello("v", proto::Role::Viewer, 0).payload.unwrap() {
            proto::pb::envelope::Payload::Hello(h) => h,
            _ => unreachable!(),
        };
        assert!(access.authorize(&bare, None).is_ok());
    }

    /// A video plane that records what the session asked of it.
    #[derive(Default)]
    struct FakeVideo {
        resumed: bool,
    }
    impl super::VideoPlane for FakeVideo {
        fn descriptors(&self) -> Vec<proto::DisplayDescriptor> {
            vec![proto::DisplayDescriptor {
                id: 0,
                width: 640,
                height: 480,
                name: "Display 1".into(),
                primary: true,
            }]
        }
        fn resume(&mut self) {
            self.resumed = true;
        }
        fn pause(&mut self) {
            self.resumed = false;
        }
        fn select(&mut self, _id: u32) {}
        fn set_show_cursor(&mut self, _show: bool) {}
        fn request_keyframe(&mut self) {}
        fn monitor_rect(&self) -> Option<rmd_input::MonitorRect> {
            None
        }
    }

    /// Everything `handle_control` needs besides the message, with a capturing
    /// sender. `require` = unattended-access allow-list enforced.
    struct Harness {
        sent: std::sync::Arc<std::sync::Mutex<Vec<proto::Envelope>>>,
        clipboard: crate::clipboard::ClipboardSync,
        files: crate::filexfer::FileTransfers,
        video: FakeVideo,
        access: AccessControl,
        authorized: std::sync::atomic::AtomicBool,
        binding: [u8; 32],
        host_id: DeviceIdentity,
        throttle: super::PasswordThrottle,
        zoom: std::sync::Mutex<crate::codec::CropRect>,
        viewport_hint: std::sync::Mutex<Option<proto::ViewportHint>>,
        stream_quality: std::sync::Mutex<super::StreamQuality>,
        max_bitrate_updates: std::sync::Arc<std::sync::Mutex<Vec<Option<u32>>>>,
        view_only: bool,
        injector: Option<Box<dyn rmd_input::Injector>>,
        password: Option<&'static str>,
        diagnostics_json: Option<String>,
    }

    impl Harness {
        fn new(authorized_ids: HashSet<String>, require: bool) -> Self {
            let sent = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let (ev_tx, _ev_rx) = std::sync::mpsc::channel();
            let files = crate::filexfer::FileTransfers::new(
                std::sync::Arc::new(|_| {}),
                ev_tx,
                crate::filexfer::FileTransferConfig {
                    download_dir: std::env::temp_dir(),
                    ..Default::default()
                },
            );
            Self {
                sent,
                clipboard: crate::clipboard::ClipboardSync::noop(),
                files,
                video: FakeVideo::default(),
                access: AccessControl {
                    require,
                    authorized: authorized_ids,
                },
                authorized: std::sync::atomic::AtomicBool::new(false),
                binding: session_binding(FP_V, FP_H),
                host_id: DeviceIdentity::generate().unwrap(),
                throttle: super::PasswordThrottle::new(),
                zoom: std::sync::Mutex::new(crate::codec::CropRect::FULL),
                viewport_hint: std::sync::Mutex::new(None),
                stream_quality: std::sync::Mutex::new(super::StreamQuality::default()),
                max_bitrate_updates: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
                view_only: false,
                injector: None,
                password: None,
                diagnostics_json: Some(
                    r#"{"schema":"rtci-access-host-diagnostics-v1","scrubbed":true}"#.into(),
                ),
            }
        }

        fn feed(&mut self, env: &proto::Envelope) -> super::ControlOutcome {
            let sent = self.sent.clone();
            let send = move |e: proto::Envelope| sent.lock().unwrap().push(e);
            let br_updates = self.max_bitrate_updates.clone();
            let set_max_bitrate = move |cap: Option<u32>| br_updates.lock().unwrap().push(cap);
            let diag = self.diagnostics_json.clone();
            let export_diagnostics = move || diag.clone();
            super::handle_control(
                &proto::encode(env),
                &send,
                &set_max_bitrate,
                &export_diagnostics,
                &mut self.injector,
                &self.clipboard,
                &mut self.files,
                &mut self.video,
                &self.access,
                &self.authorized,
                Some(&self.binding),
                "SHA-256 AA:BB:CC",
                Some(&self.host_id),
                "host",
                proto::VideoCodec::H264,
                8_000_000,
                30,
                self.password,
                &mut self.throttle,
                &self.zoom,
                &self.viewport_hint,
                &self.stream_quality,
                &mut self.view_only,
            )
        }

        fn sent_payloads(&self) -> Vec<Payload> {
            self.sent
                .lock()
                .unwrap()
                .iter()
                .filter_map(|e| e.payload.clone())
                .collect()
        }
    }

    fn viewer_hello_env(id: &DeviceIdentity, binding: &[u8; 32]) -> proto::Envelope {
        proto::hello_authenticated(
            "viewer",
            proto::Role::Viewer,
            0,
            id.public_key_bytes().to_vec(),
            id.access_proof(ProofRole::Viewer, binding).to_vec(),
        )
    }

    /// H4: a `Hello` from a device that is not on the allow-list is answered with a
    /// signed reject and reported `Rejected`, which the session loop turns into a
    /// dropped peer connection; the peer never becomes authorized and nothing but
    /// the reject ack is sent to it.
    #[test]
    fn rejected_hello_is_reported_for_dropping_and_sends_only_the_reject() {
        let intruder = DeviceIdentity::generate().unwrap();
        let mut h = Harness::new(HashSet::new(), true);
        let binding = h.binding;
        let outcome = h.feed(&viewer_hello_env(&intruder, &binding));
        assert_eq!(outcome, super::ControlOutcome::Rejected);
        assert!(!h.authorized.load(std::sync::atomic::Ordering::Relaxed));
        assert!(!h.video.resumed, "no capture for a rejected peer");
        let sent = h.sent_payloads();
        assert_eq!(sent.len(), 1, "exactly the reject ack: {sent:?}");
        match &sent[0] {
            Payload::HelloAck(a) => {
                assert!(!a.accepted);
                assert!(!a.password_required);
                assert!(!a.host_proof.is_empty(), "the reject is signed (H1)");
            }
            other => panic!("expected a HelloAck, got {other:?}"),
        }
    }

    /// An accepted `Hello` authorizes the peer, starts the video plane, and sends
    /// the signed ack plus the display list; a wrong password keeps the peer
    /// unauthorized and pending (retry allowed, bounded by the session loop).
    #[test]
    fn accepted_hello_authorizes_and_password_dialogue_stays_pending() {
        let viewer = DeviceIdentity::generate().unwrap();
        let mut allowed = HashSet::new();
        allowed.insert(viewer.device_id());
        let mut h = Harness::new(allowed, true);
        h.password = Some("taco");
        let binding = h.binding;

        // No password yet: pending, signed password_required, still unauthorized.
        let outcome = h.feed(&viewer_hello_env(&viewer, &binding));
        assert_eq!(outcome, super::ControlOutcome::PasswordPending);
        assert!(!h.authorized.load(std::sync::atomic::Ordering::Relaxed));
        match h.sent_payloads().last() {
            Some(Payload::HelloAck(a)) => {
                assert!(a.password_required);
                assert!(!a.host_proof.is_empty(), "password_required is signed (H1)");
            }
            other => panic!("expected a HelloAck, got {other:?}"),
        }

        // Right password: accepted, authorized, ack + display list.
        let with_pw = proto::with_password(viewer_hello_env(&viewer, &binding), "taco");
        let outcome = h.feed(&with_pw);
        assert_eq!(outcome, super::ControlOutcome::Accepted);
        assert!(h.authorized.load(std::sync::atomic::Ordering::Relaxed));
        assert!(h.video.resumed);
        let sent = h.sent_payloads();
        assert!(matches!(sent[sent.len() - 2], Payload::HelloAck(ref a) if a.accepted));
        assert!(matches!(sent[sent.len() - 1], Payload::DisplayList(_)));
    }

    /// H4: before authorization, inbound control messages other than `Hello` get
    /// no reply at all — not even a `Pong` — and host-originated sends behind
    /// `gate_on` are dropped until the peer is authorized.
    #[test]
    fn nothing_is_sent_to_an_unauthorized_peer() {
        let mut h = Harness::new(HashSet::new(), true);
        assert_eq!(h.feed(&proto::ping(7)), super::ControlOutcome::Other);
        assert_eq!(
            h.feed(&proto::request_keyframe()),
            super::ControlOutcome::Other
        );
        assert!(
            h.sent_payloads().is_empty(),
            "no reply before authorization"
        );

        let authorized = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let gated = {
            let out = out.clone();
            super::gate_on(authorized.clone(), move |env: proto::Envelope| {
                out.lock().unwrap().push(env)
            })
        };
        gated(proto::clipboard_text("secret from the password manager", 1));
        assert!(
            out.lock().unwrap().is_empty(),
            "clipboard held back pre-auth"
        );
        authorized.store(true, std::sync::atomic::Ordering::Relaxed);
        gated(proto::clipboard_text("now", 2));
        assert_eq!(out.lock().unwrap().len(), 1);
        authorized.store(false, std::sync::atomic::Ordering::Relaxed);
        gated(proto::clipboard_text("after disconnect", 3));
        assert_eq!(out.lock().unwrap().len(), 1, "gate closes again");
    }

    /// A synthetic BGRA frame with a moving gradient (mirrors `tests/pipeline.rs`).
    fn synthetic_bgra(w: u32, h: u32, seq: u64) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        let o = (seq as u32).wrapping_mul(7);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                buf[i] = ((x + o) % 256) as u8;
                buf[i + 1] = ((y + o) % 256) as u8;
                buf[i + 2] = ((x + y + o) % 256) as u8;
                buf[i + 3] = 255;
            }
        }
        buf
    }

    /// The stream half of the authorization gate: the real `spawn_encode_thread`
    /// must send NO video to a connected-but-unauthorized peer, and start streaming
    /// only once `authorized` flips true. Runs the actual encoder over a real
    /// loopback WebRTC transport (no screen/OS permissions needed).
    #[test]
    fn encode_thread_streams_no_video_until_authorized() {
        use super::{HostConfig, spawn_encode_thread};
        use crate::codec;
        use rmd_transport::{Transport, TransportConfig, TransportEvent, TransportRole};
        use rtci_capture::{Frame, PixelFormat};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::mpsc;
        use std::time::{Duration, Instant};

        fn drain(t: &Transport) -> Vec<TransportEvent> {
            let mut out = Vec::new();
            while let Some(ev) = t.try_event() {
                out.push(ev);
            }
            out
        }
        // Bridge signaling both ways and tally any video the viewer receives.
        fn pump(
            host: &Transport,
            viewer: &Transport,
            hc: &mut bool,
            vc: &mut bool,
            video: &mut usize,
        ) {
            for ev in drain(host) {
                match ev {
                    TransportEvent::LocalSignal(s) => viewer.feed_signal(s),
                    TransportEvent::Connected { .. } => *hc = true,
                    _ => {}
                }
            }
            for ev in drain(viewer) {
                match ev {
                    TransportEvent::LocalSignal(s) => host.feed_signal(s),
                    TransportEvent::Connected { .. } => *vc = true,
                    TransportEvent::Video { .. } => *video += 1,
                    _ => {}
                }
            }
        }

        let (w, h) = (320u32, 240u32);
        let mk = |role| {
            Transport::spawn(TransportConfig {
                role,
                ice_servers: Vec::new(),
                bind_addr: "127.0.0.1:0".parse().unwrap(),
                video_bitrate_bps: 1_500_000,
                video_codec: Default::default(),
                require_post_quantum: matches!(role, TransportRole::Viewer),
            })
            .expect("transport")
        };
        let host = mk(TransportRole::Host);
        let viewer = mk(TransportRole::Viewer);

        let (mut hc, mut vc, mut video) = (false, false, 0usize);
        let connect_deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < connect_deadline && !(hc && vc) {
            pump(&host, &viewer, &mut hc, &mut vc, &mut video);
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(hc && vc, "peers did not connect");

        // Spawn the REAL encode thread, initially unauthorized.
        let cfg = HostConfig {
            width: w,
            height: h,
            fps: 30,
            ..Default::default()
        };
        let authorized = Arc::new(AtomicBool::new(false));
        let force_keyframe = Arc::new(AtomicBool::new(true));
        let (frame_tx, frame_rx) = mpsc::channel::<Frame>();
        spawn_encode_thread(
            &cfg,
            host.sender(),
            force_keyframe,
            authorized.clone(),
            frame_rx,
            std::sync::Arc::new(std::sync::Mutex::new(codec::CropRect::FULL)),
            std::sync::Arc::new(std::sync::Mutex::new(None)),
            std::sync::Arc::new(std::sync::Mutex::new(super::StreamQuality::default())),
            Instant::now(),
        )
        .expect("encode thread");

        let mk_frame = |seq: u64| Frame {
            width: w,
            height: h,
            bytes_per_row: w * 4,
            format: PixelFormat::Bgra,
            data: synthetic_bgra(w, h, seq).into(),
            capture_ts_micros: seq * 33_000,
        };

        // Phase 1 — UNAUTHORIZED: feed frames for ~2s; the peer must get zero video.
        let mut seq = 0u64;
        let unauth_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < unauth_deadline {
            frame_tx.send(mk_frame(seq)).unwrap();
            seq += 1;
            pump(&host, &viewer, &mut hc, &mut vc, &mut video);
            std::thread::sleep(Duration::from_millis(33));
        }
        assert_eq!(video, 0, "video leaked to an UNAUTHORIZED peer");

        // Phase 2 — AUTHORIZE: the same encoder must now stream to the peer.
        authorized.store(true, Ordering::Relaxed);
        let auth_deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < auth_deadline && video == 0 {
            frame_tx.send(mk_frame(seq)).unwrap();
            seq += 1;
            pump(&host, &viewer, &mut hc, &mut vc, &mut video);
            std::thread::sleep(Duration::from_millis(33));
        }
        assert!(video > 0, "authorized peer never received video");
    }

    fn hello_with_codecs(codecs: Vec<i32>) -> proto::Hello {
        let mut h = match proto::hello("v", proto::Role::Viewer, 0).payload.unwrap() {
            proto::pb::envelope::Payload::Hello(h) => h,
            _ => unreachable!(),
        };
        h.supported_video_codecs = codecs;
        h
    }

    #[test]
    fn codec_negotiation_matches_intersection() {
        use proto::VideoCodec;
        // A native viewer (H.264 only) ↔ H.264 host: accepted.
        let native = hello_with_codecs(vec![VideoCodec::H264 as i32]);
        assert!(check_codec_compatible(&native, VideoCodec::H264).is_ok());
        // Native viewer ↔ AV1 host: rejected (it can't decode AV1).
        assert!(check_codec_compatible(&native, VideoCodec::Av1).is_err());
        // A browser viewer advertising [AV1, H264] ↔ AV1 host: accepted.
        let browser = hello_with_codecs(vec![VideoCodec::Av1 as i32, VideoCodec::H264 as i32]);
        assert!(check_codec_compatible(&browser, VideoCodec::Av1).is_ok());
        assert!(check_codec_compatible(&browser, VideoCodec::H264).is_ok());
        // A legacy MINOR<5 peer (empty list) is treated as H.264-only.
        let legacy = hello_with_codecs(vec![]);
        assert!(check_codec_compatible(&legacy, VideoCodec::H264).is_ok());
        assert!(check_codec_compatible(&legacy, VideoCodec::Av1).is_err());
        // H.265 host offers H.264 as automatic SDP fallback, so both H.265 and
        // H.264-only (native/legacy/Firefox) viewers are accepted cleanly.
        assert!(check_codec_compatible(&native, VideoCodec::H265).is_ok());
        assert!(check_codec_compatible(&legacy, VideoCodec::H265).is_ok());
        let hevc_browser =
            hello_with_codecs(vec![VideoCodec::H265 as i32, VideoCodec::H264 as i32]);
        assert!(check_codec_compatible(&hevc_browser, VideoCodec::H265).is_ok());
    }

    #[test]
    fn viewport_hint_requires_auth_and_works_in_view_only() {
        let viewer = DeviceIdentity::generate().unwrap();
        let mut allowed = HashSet::new();
        allowed.insert(viewer.device_id());
        let mut h = Harness::new(allowed, true);
        let binding = h.binding;

        // Pre-auth: ViewportHint is ignored.
        h.feed(&proto::viewport_hint(0.1, 0.2, 0.3, 0.4, 800, 600, 1));
        assert!(h.viewport_hint.lock().unwrap().is_none());

        // Authorize + turn on view_only.
        assert_eq!(
            h.feed(&viewer_hello_env(&viewer, &binding)),
            super::ControlOutcome::Accepted
        );
        h.feed(&proto::view_only(true));
        assert!(h.view_only);

        // Authorized + view_only: ViewportHint IS stored.
        h.feed(&proto::viewport_hint(0.1, 0.2, 0.3, 0.4, 800, 600, 2));
        let stored = (*h.viewport_hint.lock().unwrap()).expect("stored");
        assert_eq!(stored.seq, 2);
        assert_eq!(stored.max_width, 800);
    }

    #[test]
    fn set_quality_requires_auth_clamps_and_updates_bitrate() {
        let viewer = DeviceIdentity::generate().unwrap();
        let mut allowed = HashSet::new();
        allowed.insert(viewer.device_id());
        let mut h = Harness::new(allowed, true);
        let binding = h.binding;

        // Pre-auth: SetQuality is ignored.
        h.feed(&proto::set_quality(
            1_500_000,
            20,
            proto::QualityMode::Responsive,
        ));
        assert_eq!(
            *h.stream_quality.lock().unwrap(),
            super::StreamQuality::default()
        );
        assert!(h.max_bitrate_updates.lock().unwrap().is_empty());

        // Authorize + turn on view_only.
        assert_eq!(
            h.feed(&viewer_hello_env(&viewer, &binding)),
            super::ControlOutcome::Accepted
        );
        h.feed(&proto::view_only(true));

        // Authorized + view_only: SetQuality applies and clamps to host bounds.
        h.feed(&proto::set_quality_with_color(
            1_500_000,
            20,
            proto::QualityMode::Responsive,
            proto::ChromaMode::Yuv444,
            true,
        ));
        assert_eq!(
            *h.stream_quality.lock().unwrap(),
            super::StreamQuality {
                max_bitrate_bps: Some(1_500_000),
                max_fps: Some(20),
                mode: proto::QualityMode::Responsive,
                chroma: proto::ChromaMode::Yuv444,
                hdr10: true,
            }
        );
        assert_eq!(
            *h.max_bitrate_updates.lock().unwrap(),
            vec![Some(1_500_000)]
        );

        // Zero values restore host defaults.
        h.feed(&proto::set_quality(0, 0, proto::QualityMode::Crisp));
        assert_eq!(
            *h.stream_quality.lock().unwrap(),
            super::StreamQuality {
                max_bitrate_bps: None,
                max_fps: None,
                mode: proto::QualityMode::Crisp,
                chroma: proto::ChromaMode::Yuv420,
                hdr10: false,
            }
        );
        assert_eq!(
            *h.max_bitrate_updates.lock().unwrap(),
            vec![Some(1_500_000), None]
        );
    }

    #[test]
    fn request_diagnostics_requires_auth_and_chunks_large_payloads() {
        let viewer = DeviceIdentity::generate().unwrap();
        let mut allowed = HashSet::new();
        allowed.insert(viewer.device_id());
        let mut h = Harness::new(allowed, true);
        let binding = h.binding;

        // Pre-auth: RequestDiagnostics must be dropped.
        h.feed(&proto::request_diagnostics(7));
        assert!(h.sent_payloads().is_empty());

        // Authorize + enable view_only (diagnostics remain available in view-only).
        assert_eq!(
            h.feed(&viewer_hello_env(&viewer, &binding)),
            super::ControlOutcome::Accepted
        );
        h.feed(&proto::view_only(true));
        h.sent.lock().unwrap().clear();

        // Large payload (> 16 KiB) must be split across multiple DiagnosticsChunk envelopes.
        let big = format!(r#"{{"pad":"{}"}}"#, "x".repeat(40_000));
        h.diagnostics_json = Some(big.clone());
        h.feed(&proto::request_diagnostics(99));

        let chunks: Vec<proto::DiagnosticsChunk> = h
            .sent_payloads()
            .into_iter()
            .filter_map(|p| match p {
                Payload::DiagnosticsChunk(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(
            chunks.len(),
            3,
            "40 KB JSON should split into 3 <=16 KiB chunks"
        );
        let mut reassembled = Vec::new();
        for (i, c) in chunks.iter().enumerate() {
            assert_eq!(c.request_id, 99);
            assert_eq!(c.chunk_index, i as u32);
            assert_eq!(c.total_chunks, 3);
            assert!(c.data.len() <= super::DIAGNOSTICS_CHUNK_BYTES);
            reassembled.extend_from_slice(&c.data);
        }
        assert_eq!(String::from_utf8(reassembled).unwrap(), big);

        // Unavailable export returns a single empty total_chunks=0 marker.
        h.sent.lock().unwrap().clear();
        h.diagnostics_json = None;
        h.feed(&proto::request_diagnostics(100));
        let empty: Vec<proto::DiagnosticsChunk> = h
            .sent_payloads()
            .into_iter()
            .filter_map(|p| match p {
                Payload::DiagnosticsChunk(c) => Some(c),
                _ => None,
            })
            .collect();
        assert_eq!(empty.len(), 1);
        assert_eq!(empty[0].request_id, 100);
        assert_eq!(empty[0].total_chunks, 0);
        assert!(empty[0].data.is_empty());
    }

    #[test]
    fn coalesce_mouse_moves_keeps_latest_and_preserves_click_barriers() {
        use proto::input_event::Event;
        let mv = |x: f64| {
            rmd_transport::TransportEvent::Data(bytes::Bytes::from(proto::encode(&proto::input(
                Event::MouseMove(proto::MouseMove { x, y: 0.5 }),
            ))))
        };
        let click = || {
            rmd_transport::TransportEvent::Data(bytes::Bytes::from(proto::encode(&proto::input(
                Event::MouseButton(proto::MouseButton {
                    button: 1,
                    pressed: true,
                    x: 0.3,
                    y: 0.5,
                }),
            ))))
        };

        let burst = vec![mv(0.1), mv(0.2), mv(0.3), click(), mv(0.4), mv(0.5)];
        let out = super::coalesce_mouse_moves(burst);
        assert_eq!(out.len(), 3);

        let decode_x = |ev: &rmd_transport::TransportEvent| match ev {
            rmd_transport::TransportEvent::Data(b) => match proto::decode(b).unwrap().payload {
                Some(Payload::Input(proto::InputEvent {
                    event: Some(Event::MouseMove(m)),
                })) => Some(m.x),
                _ => None,
            },
            _ => None,
        };
        assert_eq!(decode_x(&out[0]), Some(0.3));
        assert_eq!(decode_x(&out[1]), None); // click barrier preserved
        assert_eq!(decode_x(&out[2]), Some(0.5));
    }

    #[test]
    fn resolution_cap_for_mode_only_scales_responsive() {
        assert_eq!(
            super::resolution_cap_for_mode(proto::QualityMode::Responsive),
            Some((1280, 720))
        );
        assert_eq!(
            super::resolution_cap_for_mode(proto::QualityMode::Balanced),
            None
        );
        assert_eq!(
            super::resolution_cap_for_mode(proto::QualityMode::Crisp),
            None
        );
    }

    #[test]
    fn adaptive_resolution_steps_down_and_recovers_with_hysteresis() {
        use super::AdaptiveResolution;
        use std::time::Instant;
        let t0 = Instant::now();
        let mut ar = AdaptiveResolution::new();
        // Prime mode switch to Responsive (resets to base 720p).
        assert_eq!(
            ar.update(proto::QualityMode::Responsive, 2_000_000, t0),
            None
        );
        assert_eq!(
            ar.current_cap(proto::QualityMode::Responsive),
            Some((1280, 720))
        );
        // Transient dip (< 2s) does not step down.
        assert_eq!(
            ar.update(
                proto::QualityMode::Responsive,
                500_000,
                t0 + Duration::from_millis(100)
            ),
            None
        );
        assert_eq!(
            ar.update(
                proto::QualityMode::Responsive,
                500_000,
                t0 + Duration::from_secs(1)
            ),
            None
        );
        // Sustained 2s dip steps down 720p -> 540p.
        assert_eq!(
            ar.update(
                proto::QualityMode::Responsive,
                500_000,
                t0 + Duration::from_millis(2_100)
            ),
            Some(Some((960, 540)))
        );
        // Another 2s below 600 kbps steps 540p -> 360p.
        assert_eq!(
            ar.update(
                proto::QualityMode::Responsive,
                500_000,
                t0 + Duration::from_secs(3)
            ),
            None
        );
        assert_eq!(
            ar.update(
                proto::QualityMode::Responsive,
                500_000,
                t0 + Duration::from_secs(5)
            ),
            Some(Some((640, 360)))
        );
        // Recovery needs 4s at >= 900 kbps to step back up 360p -> 540p.
        assert_eq!(
            ar.update(
                proto::QualityMode::Responsive,
                1_000_000,
                t0 + Duration::from_secs(6)
            ),
            None
        );
        assert_eq!(
            ar.update(
                proto::QualityMode::Responsive,
                1_000_000,
                t0 + Duration::from_secs(10)
            ),
            Some(Some((960, 540)))
        );
        // Switching to Crisp resets tier to 0 and never downscales.
        assert_eq!(
            ar.update(
                proto::QualityMode::Crisp,
                200_000,
                t0 + Duration::from_secs(11)
            ),
            None
        );
        assert_eq!(ar.current_cap(proto::QualityMode::Crisp), None);
    }
}
