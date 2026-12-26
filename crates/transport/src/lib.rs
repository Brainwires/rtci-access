//! ReachMyDevice transport — WebRTC over the sans-IO `rtci` engine (ADR-0003).
//!
//! The `rtci` `RTCPeerConnection` is `&mut self`-driven, so it lives on a
//! dedicated OS thread that runs `rtci-stream-driver`'s `PeerDriver` (sockets,
//! timers, STUN/TURN gathering) on a current-thread tokio runtime ([`driver`]).
//! The rest of the app talks to it through this `Send` [`Transport`] handle:
//! commands go in over a channel, [`TransportEvent`]s come out over another.
//!
//! Signaling is transport-agnostic: the driver surfaces local SDP/ICE as
//! [`TransportEvent::LocalSignal`] for the app to deliver to the peer, and the
//! app feeds the peer's signaling back via [`Transport::feed_signal`]. For the
//! spike the app carries these over `signal-dev`; in Phase 2 over the rendezvous
//! WebSocket. Media/data are always end-to-end encrypted (DTLS-SRTP) — the
//! relay only sees ciphertext.

use bytes::Bytes;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

pub mod driver;

/// Which end of the session this peer is.
///
/// The **host** offers and sends the video track; the **viewer** answers and
/// receives it. Both ends use the (bidirectional) data channel — the host
/// creates it, the viewer sends input over it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportRole {
    Host,
    Viewer,
}

/// Video codec for the RTP send track (host side).
///
/// A transport-local mirror of `rmd_codec::VideoCodec`, kept here so the
/// transport doesn't link the (C) codec crate. The host registers the matching
/// SDP codec(s); when `H265` is selected, H.265 is offered first with H.264
/// High and Constrained Baseline as automatic SDP fallbacks so HEVC-capable
/// browsers negotiate hardware H.265 while H.264-only viewers fall back
/// seamlessly. The native viewer's receive path is always H.264.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum VideoCodec {
    #[default]
    H264,
    Av1,
    H265,
}

impl VideoCodec {
    pub(crate) const fn to_u8(self) -> u8 {
        match self {
            Self::H264 => 1,
            Self::Av1 => 2,
            Self::H265 => 3,
        }
    }

    pub(crate) const fn from_u8(v: u8) -> Self {
        match v {
            2 => Self::Av1,
            3 => Self::H265,
            _ => Self::H264,
        }
    }
}

/// A single ICE server: one or more URLs sharing an optional credential.
///
/// STUN servers carry no credential; a TURN server carries the `username` /
/// `credential` pair (for coturn's `--use-auth-secret` these are the ephemeral
/// `<expiry>:<id>` username and its HMAC). Mirrors the browser's `RTCIceServer`
/// and the rendezvous `/api/ice` JSON, so the same shape flows everywhere.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct IceServer {
    pub urls: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

impl IceServer {
    /// A credential-less server (STUN, or a URL-only manual entry).
    pub fn urls(urls: Vec<String>) -> Self {
        Self {
            urls,
            username: None,
            credential: None,
        }
    }
}

/// Transport setup.
#[derive(Clone, Debug)]
pub struct TransportConfig {
    pub role: TransportRole,
    /// ICE servers (STUN + optional credentialed TURN). See [`IceServer`].
    pub ice_servers: Vec<IceServer>,
    /// Local UDP bind address. A wildcard IP (`0.0.0.0`, the default) gathers on
    /// every interface's addresses, both families, loopback excluded; a concrete
    /// IP gathers on that address only. Port 0 lets the OS choose a fresh port
    /// per session; a non-zero port pins every socket to it.
    pub bind_addr: SocketAddr,
    /// Initial encoder bitrate target (bits/sec); GCC adjusts from here.
    pub video_bitrate_bps: u32,
    /// Codec the host advertises + packetizes for its send track. Ignored by the
    /// viewer (which always receives H.264). Defaults to H.264.
    pub video_codec: VideoCodec,
    /// Viewer only: accept nothing but a post-quantum hybrid DTLS key exchange
    /// (DTLS 1.3 with SecP384r1MLKEM1024 or X25519MLKEM768; rtci
    /// `with_require_post_quantum_key_exchange`). As the DTLS server the native
    /// viewer then refuses a host that offers no hybrid group, or only DTLS 1.2,
    /// with `insufficient_security`. Every host a native viewer can reach
    /// (0.10.x) offers the hybrids. Ignored by the host: its peer connection is
    /// built before it knows whether the viewer is native or the browser web
    /// viewer, and browsers are DTLS 1.2 without the hybrids.
    pub require_post_quantum: bool,
}

/// A signaling message exchanged with the peer (opaque to the relay).
///
/// Serialized as a single JSON line: `{"type":"offer","data":"<sdp>"}` etc.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "lowercase")]
pub enum SignalMsg {
    Offer(String),
    Answer(String),
    Candidate(String),
}

/// Something the driver produced for the app to act on.
#[derive(Debug)]
pub enum TransportEvent {
    /// Local SDP/ICE to deliver to the peer via signaling.
    LocalSignal(SignalMsg),
    /// ICE connected and DTLS established (media/data can flow), with the DTLS
    /// certificate fingerprints of this session in RFC 8122 form
    /// (`"SHA-256 AB:CD:…"`, upper case): `local_fingerprint` is our own
    /// certificate's, as the engine wrote it into our local description;
    /// `remote_fingerprint` is computed from the peer certificate the DTLS
    /// handshake **verified** (not from the peer's SDP, which is unauthenticated
    /// signaling). The access proofs are bound to both (`rmd_session::identity`).
    Connected {
        local_fingerprint: String,
        remote_fingerprint: String,
    },
    /// The peer connection dropped, or the driver is about to rebuild it (a
    /// second answer/offer after negotiation, a requested restart): the session
    /// that was `Connected` is over, and everything the app derived from it (its
    /// fingerprints, its authorization) is void. Emitted once per `Connected`.
    Disconnected,
    /// A reassembled H.264 access unit from the remote track (viewer side).
    Video { annexb: Bytes, ts_hint: u64 },
    /// A data-channel message (control / input).
    Data(Bytes),
    /// The remote peer requested a keyframe via RTCP (PLI/FIR) — typically after
    /// packet loss left it unable to decode. The host should force an IDR so the
    /// viewer recovers immediately instead of waiting for the next periodic
    /// keyframe (~2s), which is what leaves the "last update" stale after a loss.
    KeyframeRequested,
}

/// Commands from the [`Transport`] handle to the driver thread.
pub(crate) enum DriverCmd {
    /// Encoded H.264 access unit to send on the video track (host side).
    Video {
        annexb: Bytes,
        is_keyframe: bool,
        ts_micros: u64,
    },
    /// Bytes to send on the data channel.
    Data(Bytes),
    /// Signaling received from the peer.
    Signal(SignalMsg),
    /// Request a session rebuild (host only): a fresh peer connection and offer, to
    /// recover the connection after a network change or a viewer switch.
    IceRestart,
    /// Update the host's maximum video bitrate ceiling (bits/sec) live.
    /// `Some(bps)` caps GCC and the published target at `bps` (clamped to the
    /// host's configured ceiling); `None` restores the host's configured ceiling.
    SetMaxBitrate(Option<u32>),
    /// Enable or disable HDR10 (BT.2020 PQ + 1000-nit mastering display)
    /// RTP `color-space` header extensions on outbound video keyframes (host).
    SetHdrColorSpace(bool),
    /// Export a scrubbed host-side `FlightRecorder` + `chrome://webrtc-internals`
    /// JSON diagnostics snapshot for the active peer connection.
    ExportDiagnostics(mpsc::Sender<String>),
    /// End the session in order (the driver's shutdown: the engine's TURN
    /// allocations are released, RFC 8656 section 8) and exit the driver loop,
    /// then ack on the sender, if any.
    Shutdown(Option<mpsc::Sender<()>>),
    /// Test only: report the transport stats' negotiated DTLS version
    /// (`RTCTransportStats::tls_version`, hex: "FEFC" is DTLS 1.3, "FEFD" 1.2)
    /// and key exchange group (`RTCStatsReport::tls_group`, by its IANA name,
    /// such as "SecP384r1MLKEM1024"); each empty before the handshake.
    #[cfg(test)]
    TlsParams(mpsc::Sender<(String, String)>),
}

/// Command senders of every live driver, so [`release_turn_allocations`] can
/// reach them from anywhere in the process. Keyed by a per-driver id; a driver
/// removes itself when its thread exits.
static DRIVERS: Mutex<Vec<(u64, UnboundedSender<DriverCmd>)>> = Mutex::new(Vec::new());
/// Source of [`DRIVERS`] ids.
static NEXT_DRIVER_ID: AtomicU64 = AtomicU64::new(0);

/// End every live transport in order and block until all of them confirm or
/// `timeout` passes (best effort; never hangs longer).
///
/// Each driver shuts its peer connection down: the engine deletes its TURN
/// allocations (a Refresh with lifetime 0, RFC 8656 section 8) and the driver
/// waits up to 1 s for the answers before it closes its sockets. Call this before
/// the process exits or `exec`s itself (no destructors run on an `exec`), so
/// coturn drops the allocations now instead of holding them for their full
/// lifetime. The transports are stopped afterwards: the process is about to go.
pub fn release_turn_allocations(timeout: Duration) {
    let deadline = Instant::now() + timeout;
    let senders: Vec<UnboundedSender<DriverCmd>> = match DRIVERS.lock() {
        Ok(drivers) => drivers.iter().map(|(_, tx)| tx.clone()).collect(),
        Err(poisoned) => poisoned
            .into_inner()
            .iter()
            .map(|(_, tx)| tx.clone())
            .collect(),
    };
    let (ack_tx, ack_rx) = mpsc::channel();
    let pending = senders
        .iter()
        .filter(|tx| tx.send(DriverCmd::Shutdown(Some(ack_tx.clone()))).is_ok())
        .count();
    drop(ack_tx);
    for _ in 0..pending {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || ack_rx.recv_timeout(left).is_err() {
            tracing::debug!("transport: TURN release did not confirm before the timeout");
            return;
        }
    }
}

/// Add a driver's command sender to [`DRIVERS`]; returns its id.
fn register_driver(tx: UnboundedSender<DriverCmd>) -> u64 {
    let id = NEXT_DRIVER_ID.fetch_add(1, Ordering::Relaxed);
    match DRIVERS.lock() {
        Ok(mut drivers) => drivers.push((id, tx)),
        Err(poisoned) => poisoned.into_inner().push((id, tx)),
    }
    id
}

/// Remove a driver from [`DRIVERS`] (its thread is exiting).
fn unregister_driver(id: u64) {
    match DRIVERS.lock() {
        Ok(mut drivers) => drivers.retain(|(i, _)| *i != id),
        Err(poisoned) => poisoned.into_inner().retain(|(i, _)| *i != id),
    }
}

/// Cloneable command side of the transport.
///
/// Holds only `Send` senders, so it can be cloned to any thread (the encode
/// thread, the UI thread) that needs to push video/data/signaling or read the
/// GCC bitrate. The event *consumer* side lives on a single [`Transport`].
#[derive(Clone)]
pub struct TransportSender {
    cmd_tx: UnboundedSender<DriverCmd>,
    bitrate_bps: Arc<AtomicU32>,
    negotiated_high_profile: Arc<AtomicBool>,
    negotiated_video_codec: Arc<AtomicU8>,
    pacer_paused: Arc<AtomicBool>,
}

impl TransportSender {
    /// Queue an encoded H.264 access unit for sending (host).
    pub fn send_video(&self, annexb: Bytes, is_keyframe: bool, ts_micros: u64) {
        let _ = self.cmd_tx.send(DriverCmd::Video {
            annexb,
            is_keyframe,
            ts_micros,
        });
    }

    /// Queue bytes for the data channel (both roles).
    pub fn send_data(&self, data: Bytes) {
        let _ = self.cmd_tx.send(DriverCmd::Data(data));
    }

    /// Feed a signaling message received from the peer.
    pub fn feed_signal(&self, msg: SignalMsg) {
        let _ = self.cmd_tx.send(DriverCmd::Signal(msg));
    }

    /// Request a session rebuild (host only) to recover the connection after a
    /// network change. No-op on the viewer, which recovers via the host's offer.
    pub fn request_ice_restart(&self) {
        let _ = self.cmd_tx.send(DriverCmd::IceRestart);
    }

    /// Cap the host's GCC ceiling & published video bitrate live (`None` restores
    /// the host's configured default). No-op on the viewer.
    pub fn set_max_bitrate_bps(&self, max_bps: Option<u32>) {
        let _ = self.cmd_tx.send(DriverCmd::SetMaxBitrate(max_bps));
    }

    /// Enable or disable HDR10 (`BT.2020 PQ`) RTP `color-space` header
    /// extensions on outbound video keyframes (host only).
    pub fn set_hdr_color_space(&self, enabled: bool) {
        let _ = self.cmd_tx.send(DriverCmd::SetHdrColorSpace(enabled));
    }

    /// Capture a scrubbed `FlightRecorder` + Chrome `chrome://webrtc-internals`
    /// JSON diagnostics snapshot from the live transport driver, bounded by
    /// `timeout`. Returns `None` if the driver has exited or timed out.
    pub fn export_diagnostics(&self, timeout: Duration) -> Option<String> {
        let (tx, rx) = mpsc::channel();
        self.cmd_tx.send(DriverCmd::ExportDiagnostics(tx)).ok()?;
        rx.recv_timeout(timeout).ok()
    }

    /// Latest GCC target bitrate (bits/sec) — feed this to the encoder.
    pub fn target_bitrate_bps(&self) -> u32 {
        self.bitrate_bps.load(Ordering::Relaxed)
    }

    /// Whether the active SDP negotiation selected H.264 High Profile
    /// (`profile-level-id=64…`) rather than Constrained Baseline (`42e01f`).
    /// Host-side: `false` until a remote answer accepts High Profile, and reset
    /// to `false` whenever the peer connection rebuilds.
    pub fn negotiated_h264_high_profile(&self) -> bool {
        self.negotiated_high_profile.load(Ordering::Relaxed)
    }

    /// The video codec actually negotiated with the remote peer in SDP
    /// (host-side). When the host offered `H265` with H.264 fallback, this
    /// resolves to `H265` for HEVC-capable browsers and `H264` for H.264-only
    /// peers as soon as the remote Answer is applied.
    pub fn negotiated_video_codec(&self) -> VideoCodec {
        VideoCodec::from_u8(self.negotiated_video_codec.load(Ordering::Relaxed))
    }

    /// Whether `rtci`'s pacer has paused the video source because its outbound
    /// queue exceeds half its queue time limit (`RTCRtpSender::target_bitrates`
    /// returned `0.0`). While `true`, the host encoder should hold off encoding
    /// new frames (keeping only the freshest raw capture frame) until the queue
    /// drains so latency never builds up into multi-second lag.
    pub fn is_pacer_paused(&self) -> bool {
        self.pacer_paused.load(Ordering::Relaxed)
    }
}

/// Owning handle to the transport driver thread and its event stream.
///
/// The event receiver is single-consumer, so `Transport` is not shared across
/// threads — keep it on one thread and hand [`TransportSender`] clones (via
/// [`Transport::sender`]) to the others. Convenience command methods delegate to
/// the inner sender for the owning thread's use.
pub struct Transport {
    sender: TransportSender,
    event_rx: mpsc::Receiver<TransportEvent>,
    handle: Option<JoinHandle<()>>,
}

impl Transport {
    /// Spawn the driver thread and return the owning handle.
    pub fn spawn(config: TransportConfig) -> anyhow::Result<Self> {
        let (cmd_tx, cmd_rx) = unbounded_channel();
        let (event_tx, event_rx) = mpsc::channel();
        let bitrate_bps = Arc::new(AtomicU32::new(config.video_bitrate_bps));
        let driver_bitrate = bitrate_bps.clone();
        let negotiated_high_profile = Arc::new(AtomicBool::new(false));
        let driver_high_profile = negotiated_high_profile.clone();
        let negotiated_video_codec = Arc::new(AtomicU8::new(config.video_codec.to_u8()));
        let driver_video_codec = negotiated_video_codec.clone();
        let pacer_paused = Arc::new(AtomicBool::new(false));
        let driver_pacer_paused = pacer_paused.clone();
        // Either role may hold TURN allocations (the engine gathers relay
        // candidates from its ICE servers): register every driver so the process can
        // release them before it exits or re-execs (see `release_turn_allocations`).
        let registry_id = register_driver(cmd_tx.clone());

        let spawned = std::thread::Builder::new()
            .name("rmd-transport".into())
            .spawn(move || {
                if let Err(e) = driver::run(
                    config,
                    cmd_rx,
                    event_tx,
                    driver_bitrate,
                    driver_high_profile,
                    driver_video_codec,
                    driver_pacer_paused,
                ) {
                    tracing::error!("transport driver exited with error: {e:?}");
                }
                unregister_driver(registry_id);
            });
        let handle = match spawned {
            Ok(h) => h,
            Err(e) => {
                unregister_driver(registry_id);
                return Err(e.into());
            }
        };

        Ok(Self {
            sender: TransportSender {
                cmd_tx,
                bitrate_bps,
                negotiated_high_profile,
                negotiated_video_codec,
                pacer_paused,
            },
            event_rx,
            handle: Some(handle),
        })
    }

    /// A cloneable command handle for other threads.
    pub fn sender(&self) -> TransportSender {
        self.sender.clone()
    }

    /// Non-blocking event poll.
    pub fn try_event(&self) -> Option<TransportEvent> {
        self.event_rx.try_recv().ok()
    }

    /// Blocking event poll with a timeout.
    pub fn recv_event_timeout(&self, timeout: Duration) -> Option<TransportEvent> {
        self.event_rx.recv_timeout(timeout).ok()
    }

    // Convenience command methods for the owning thread (delegate to the sender).

    /// Queue an encoded H.264 access unit for sending (host).
    pub fn send_video(&self, annexb: Bytes, is_keyframe: bool, ts_micros: u64) {
        self.sender.send_video(annexb, is_keyframe, ts_micros);
    }

    /// Queue bytes for the data channel (both roles).
    pub fn send_data(&self, data: Bytes) {
        self.sender.send_data(data);
    }

    /// Feed a signaling message received from the peer.
    pub fn feed_signal(&self, msg: SignalMsg) {
        self.sender.feed_signal(msg);
    }

    /// Request a session rebuild (host only) to recover after a network change.
    pub fn request_ice_restart(&self) {
        self.sender.request_ice_restart();
    }

    /// Cap the host's GCC ceiling & published video bitrate live (`None` restores
    /// the host's configured default).
    pub fn set_max_bitrate_bps(&self, max_bps: Option<u32>) {
        self.sender.set_max_bitrate_bps(max_bps);
    }

    /// Enable or disable HDR10 (`BT.2020 PQ`) RTP `color-space` header
    /// extensions on outbound video keyframes.
    pub fn set_hdr_color_space(&self, enabled: bool) {
        self.sender.set_hdr_color_space(enabled);
    }

    /// Capture a scrubbed `FlightRecorder` + Chrome `chrome://webrtc-internals`
    /// JSON diagnostics snapshot from the live transport driver.
    pub fn export_diagnostics(&self, timeout: Duration) -> Option<String> {
        self.sender.export_diagnostics(timeout)
    }

    /// Latest GCC target bitrate (bits/sec).
    pub fn target_bitrate_bps(&self) -> u32 {
        self.sender.target_bitrate_bps()
    }

    /// Whether H.264 High Profile was negotiated for the active session.
    pub fn negotiated_h264_high_profile(&self) -> bool {
        self.sender.negotiated_h264_high_profile()
    }

    /// Video codec actually negotiated with the remote peer in SDP (host-side).
    pub fn negotiated_video_codec(&self) -> VideoCodec {
        self.sender.negotiated_video_codec()
    }

    /// Whether `rtci`'s pacer has temporarily paused the video source.
    pub fn is_pacer_paused(&self) -> bool {
        self.sender.is_pacer_paused()
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        let _ = self.sender.cmd_tx.send(DriverCmd::Shutdown(None));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signal_msg_json_roundtrip() {
        let msg = SignalMsg::Offer("v=0...".to_string());
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(json, r#"{"type":"offer","data":"v=0..."}"#);
        let back: SignalMsg = serde_json::from_str(&json).unwrap();
        assert!(matches!(back, SignalMsg::Offer(s) if s == "v=0..."));
    }
}
