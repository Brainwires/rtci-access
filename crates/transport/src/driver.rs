//! Sans-IO WebRTC driver loop (runs on the transport thread).
//!
//! Each session is an `rtci` `RTCPeerConnection` inside `rtci-stream-driver`'s
//! [`PeerDriver`], which owns the sockets: one UDP socket per local address, the
//! datagram read/write loop, the engine's timers, and gathering. The engine
//! gathers server-reflexive (STUN) and relayed (TURN over UDP or TCP) candidates
//! itself from the configured ICE servers, and the driver's
//! [`PeerDriver::shutdown`] waits for the TURN allocations to be released
//! (RFC 8656 section 8), so the next process or session is not refused with 437.
//!
//! This module keeps what is RMD's own: the H.264/AV1 RTP packetizer, the H.264
//! depacketizer, the `control` data channel, the roles and the session rebuilds.
//! Each pass it drains `DriverCmd`s, turns the connection's events and reads
//! into [`TransportEvent`]s, publishes the GCC target, and steps the driver
//! (which waits for a datagram, a timer, or the next command).
//!
//! On the transport thread the loop runs on a current-thread tokio runtime
//! (`run`); tests run the same loop (`run_on`) on `rtci-stream-driver`'s
//! `MockRuntime` (virtual clock, in-memory network).
//!
//! # Roles
//!
//! - **Host** = offerer + video sender. Adds an H.264 send track and the
//!   reliable/ordered `control` data channel, creates the offer, and runs the
//!   default interceptor set (GCC congestion control + pacer + circuit breaker,
//!   fed by TWCC / RFC 8888 feedback).
//! - **Viewer** = answerer + video receiver. Adds a `recvonly` H.264
//!   transceiver, answers the offer, reassembles the incoming track into
//!   Annex-B access units, and uses the default interceptors (which include the
//!   TWCC *receiver* that feeds the host's GCC).
//!
//! Both roles use `rtci`'s default interceptor set, and `RTCPeerConnection` is
//! not generic over its chain, so each role builds its own `pc` and hands it to
//! the one shared `event_loop`.

use crate::{
    DriverCmd, IceServer, SignalMsg, TransportConfig, TransportEvent, TransportRole, VideoCodec,
};
use anyhow::Context;
use bytes::{Bytes, BytesMut};
use std::collections::VecDeque;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::Sender;
use std::task::Poll;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::mpsc::error::TryRecvError;

use rtci::data_channel::{RTCDataChannelId, RTCDataChannelInit};
use rtci::ice::mdns::MulticastDnsMode;
use rtci::interceptor::{
    CongestionControlHandle, DelayEstimator, LossBasedEstimator, PacerBuilder, PacerQueueOverflow,
    PerRtpSession, Registry, Slot,
};
use rtci::media::io::sample_builder::SampleBuilder;
use rtci::media_stream::MediaStreamTrack;
use rtci::observability::{
    ApiCallKind, FlightRecorder, FlightRecorderConfig, FlightReplayer, FlightRole, RTCEventLog,
    RTCEventLogRecord, SessionHeader, WebRtcInternalsConfig, WebRtcInternalsExporter,
};
use rtci::peer_connection::configuration::interceptor_registry::{
    DefaultInterceptorOptions, register_default_interceptors_with_handles,
    register_default_interceptors_with_options,
};
use rtci::peer_connection::configuration::media_engine::{
    MIME_TYPE_AV1, MIME_TYPE_H264, MIME_TYPE_HEVC, MediaEngine,
};
use rtci::peer_connection::configuration::setting_engine::SettingEngineBuilder;
use rtci::peer_connection::configuration::{RTCBundlePolicy, RTCConfigurationBuilder};
use rtci::peer_connection::event::{RTCDataChannelEvent, RTCPeerConnectionEvent};
use rtci::peer_connection::message::RTCMessage;
use rtci::peer_connection::message::TaggedRTCMessage;
use rtci::peer_connection::sdp::RTCSessionDescription;
use rtci::peer_connection::state::RTCPeerConnectionState;
use rtci::peer_connection::transport::{RTCDtlsRole, RTCIceCandidateInit, RTCIceServer};
use rtci::peer_connection::{RTCPeerConnection, RTCPeerConnectionBuilder};
use rtci::rtcp::payload_feedbacks::full_intra_request::FullIntraRequest;
use rtci::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtci::rtp::codec::h264::H264Packet;
use rtci::rtp::extension::color_space_extension::{ColorSpaceExtension, HdrMetadata};
use rtci::rtp::extension::playout_delay_extension::PlayoutDelayExtension;
use rtci::rtp::packetizer::{Packetizer, new_packetizer};
use rtci::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
    RTCRtpHeaderExtensionCapability, RtpCodecKind,
};
use rtci::rtp_transceiver::{RTCRtpSenderId, RTCRtpTransceiverInit, SSRC};
use rtci::sansio::Protocol;
use rtci::sdp::extmap::{COLOR_SPACE_URI, PLAYOUT_DELAY_URI};
use rtci::shared::marshal::Marshal;
use rtci::statistics::StatsSelector;
use rtci::statistics::report::{RTCStatsReport, RTCStatsReportEntry};
use rtci_stream_driver::peer::{PeerDriver, PeerDriverConfig};
use rtci_stream_driver::runtime::{Runtime, TokioRuntime};
use rtci_stream_driver::sockets::{AddressSelection, PortRange};

/// Video RTP clock rate (Hz) — timestamps advance at 90 kHz for H.264 and AV1.
const VIDEO_CLOCK_RATE: u32 = 90_000;
/// H.265 (HEVC) dynamic payload type (offered ahead of H.264 when host has
/// hardware HEVC, with automatic SDP fallback to H.264 High/Baseline).
const H265_PAYLOAD_TYPE: u8 = 104;
/// H.265 `sdp_fmtp_line` matching browser WebRTC HEVC offers (RFC 7798 §7.1:
/// Main profile, main tier, single-session SRST).
const H265_FMTP: &str = "level-id=93;profile-id=1;tier-flag=0;tx-mode=SRST";
/// H.264 High Profile dynamic payload type (preferred when peer supports it).
const H264_HIGH_PAYLOAD_TYPE: u8 = 102;
/// H.264 Constrained Baseline dynamic payload type (fallback for older peers).
const H264_BASELINE_PAYLOAD_TYPE: u8 = 103;
/// AV1 dynamic payload type used on the wire.
const AV1_PAYLOAD_TYPE: u8 = 41;
/// AV1 `sdp_fmtp_line` (main profile, level auto).
const AV1_FMTP: &str = "profile-id=0";
/// How often the connected host refreshes ICE candidate-pair RTT to adapt the
/// `playout-delay` RTP header extension.
const RTT_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Default LAN/direct GCC start bitrate cap when no ICE servers are configured
/// so 4K60 / 1440p120 bursts cross LAN/Tailscale immediately without slow ramp.
const LAN_START_BITRATE_CAP: f64 = 30_000_000.0;
/// Outbound RTP MTU (bytes) for the packetizer, leaving headroom under 1500.
const RTP_OUTBOUND_MTU: usize = 1200;
/// `SampleBuilder` reorder window, in RTP sequence numbers.
const SAMPLE_BUILDER_MAX_LATE: u16 = 128;
/// The longest one driver step waits when nothing happens. The step wakes earlier
/// for a datagram, an engine timer, or a command, so this only bounds how stale
/// the published GCC target can get on an idle session.
const MAX_STEP_WAIT: Duration = Duration::from_millis(20);
/// `sdp_fmtp_line` announcing H.264 High Profile (level 5.0), packetization-mode 1.
const H264_HIGH_FMTP: &str =
    "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032";
/// `sdp_fmtp_line` announcing H.264 Constrained Baseline (level 3.1), packetization-mode 1.
const H264_BASELINE_FMTP: &str =
    "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f";
/// How long ending a session (or the transport) waits for the engine's TURN
/// allocations to be released before its sockets close (RFC 8656 section 8).
const RELEASE_LINGER: Duration = Duration::from_secs(1);
/// Maximum time a video packet may sit in `rtci`'s outbound pacer before being
/// discarded (down from libwebrtc's 2 s default so interactive remote desktop
/// never builds a multi-second pacer backlog; `PacerPause` triggers at half
/// this limit, 200 ms).
const PACER_QUEUE_TIME_LIMIT: Duration = Duration::from_millis(400);
/// Minimum interval between host recovery keyframes triggered by pacer discards.
const PACER_DISCARD_KF_COOLDOWN: Duration = Duration::from_secs(2);
/// Bounded memory budget for the host's scrubbed `FlightRecorder` ring buffer.
const FLIGHT_RECORDER_MAX_BYTES: usize = 512 * 1024;
/// Maximum `RTCEventLogRecord` entries retained in memory for diagnostics export.
const MAX_EVENT_LOG_RECORDS: usize = 1024;
/// Maximum rolling `RTCStatsReport` snapshots retained for `webrtc-internals` export (1 Hz).
const MAX_STATS_SNAPSHOTS: usize = 60;
/// Interval between periodic `RTCStatsReport` snapshots for diagnostics export.
const STATS_SNAPSHOT_INTERVAL: Duration = Duration::from_secs(1);

/// Current wall-clock time in Unix milliseconds (best effort; 0 if clock precedes epoch).
fn wall_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// Standard HDR10 1000-nit RTP `color-space` header extension (BT.2020 primaries,
/// SMPTE ST 2084 PQ transfer, BT.2020 NCL matrix, limited range, 1000-nit mastering display).
fn hdr10_color_space_extension() -> ColorSpaceExtension {
    ColorSpaceExtension {
        primaries: 9, // BT.2020
        transfer: 16, // SMPTE ST 2084 (PQ / HDR10)
        matrix: 9,    // BT.2020 NCL
        range: 1,     // Limited (studio swing)
        chroma_siting_horizontal: 0,
        chroma_siting_vertical: 0,
        hdr_metadata: Some(HdrMetadata {
            primary_r_x: 34_000,
            primary_r_y: 16_000,
            primary_g_x: 13_250,
            primary_g_y: 34_500,
            primary_b_x: 7_500,
            primary_b_y: 3_000,
            white_point_x: 15_635,
            white_point_y: 16_450,
            luminance_max: 1_000,
            luminance_min: 50,
            max_content_light_level: 1_000,
            max_frame_average_light_level: 400,
        }),
    }
}

/// Build a scrubbed `FlightRecorder` for a new peer connection session.
fn new_flight_recorder(is_host: bool, created_unix_ms: u64) -> FlightRecorder {
    let config = FlightRecorderConfig::new(FLIGHT_RECORDER_MAX_BYTES).with_scrub_payloads(true);
    let header = SessionHeader {
        seed: 0,
        role: if is_host {
            FlightRole::Offerer
        } else {
            FlightRole::Answerer
        },
        created_unix_ms,
        profile: format!("rtci-access/{}", env!("CARGO_PKG_VERSION")),
    };
    FlightRecorder::with_header(config, header)
}

/// Run the driver loop on this (the transport) thread until [`DriverCmd::Shutdown`]
/// or until the command channel closes: a current-thread tokio runtime, the
/// driver's sockets and timers on it.
pub(crate) fn run(
    config: TransportConfig,
    cmd_rx: UnboundedReceiver<DriverCmd>,
    event_tx: Sender<TransportEvent>,
    bitrate_bps: Arc<AtomicU32>,
    negotiated_high_profile: Arc<AtomicBool>,
    negotiated_video_codec: Arc<AtomicU8>,
    pacer_paused: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build the transport thread's runtime")?;
    rt.block_on(async move {
        let runtime: Arc<dyn Runtime> = Arc::new(TokioRuntime::new());
        run_on(
            runtime,
            config,
            cmd_rx,
            event_tx,
            bitrate_bps,
            negotiated_high_profile,
            negotiated_video_codec,
            pacer_paused,
        )
        .await
    })
}

/// The driver loop on `runtime`: one peer connection per session, rebuilt when a
/// session ends (see [`LoopOutcome`]). Every time handed to the engine is the
/// runtime's ([`Runtime::now`]), so the loop also runs on a virtual clock.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_on(
    runtime: Arc<dyn Runtime>,
    config: TransportConfig,
    mut cmd_rx: UnboundedReceiver<DriverCmd>,
    event_tx: Sender<TransportEvent>,
    bitrate_bps: Arc<AtomicU32>,
    negotiated_high_profile: Arc<AtomicBool>,
    negotiated_video_codec: Arc<AtomicU8>,
    pacer_paused: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let driver_config = driver_config(config.bind_addr)?;
    // An offer to apply on the freshly-built PC after a viewer-side rebuild
    // (`None` on the first pass and when we rebuild to await the host's offer).
    let mut pending: Option<SignalMsg> = None;

    // One iteration per session: build a fresh peer connection, serve it, and
    // rebuild from scratch when it drops so a reconnecting/reloaded peer always
    // gets clean DTLS + a new data channel.
    loop {
        let now = runtime.now();
        negotiated_high_profile.store(false, Ordering::Relaxed);
        negotiated_video_codec.store(config.video_codec.to_u8(), Ordering::Relaxed);
        pacer_paused.store(false, Ordering::Relaxed);
        let (pc, mut state) = match config.role {
            TransportRole::Host => host_session(
                &config,
                &bitrate_bps,
                &negotiated_high_profile,
                &negotiated_video_codec,
                &pacer_paused,
                now,
            )?,
            TransportRole::Viewer => viewer_session(
                &config,
                &bitrate_bps,
                &negotiated_high_profile,
                &negotiated_video_codec,
                &pacer_paused,
                now,
            )?,
        };
        let mut driver = PeerDriver::with_runtime(runtime.clone(), pc, driver_config.clone());

        // Host: create + apply the offer and surface it at once, so the peer can
        // start negotiating while we gather. Setting the local description starts
        // the driver's gathering; candidates trickle as `OnIceCandidateEvent`s.
        if config.role == TransportRole::Host {
            let now = driver.runtime().now();
            let ts_us = state.elapsed_us(now);
            state
                .flight_recorder
                .record_api_call(ts_us, ApiCallKind::CreateOffer);
            let offer = driver.pc_mut().create_offer(None).context("create offer")?;
            driver
                .pc_mut()
                .set_local_description(now, offer.clone())
                .context("set local offer")?;
            state
                .flight_recorder
                .record_api_call(ts_us, ApiCallKind::SetLocalDescription(offer.sdp.clone()));
            log_video_codecs("local offer", &offer.sdp);
            emit_session(&event_tx, &offer)?;
        }

        let outcome = event_loop(
            &mut driver,
            &mut cmd_rx,
            &event_tx,
            &mut state,
            pending.take(),
        )
        .await;
        // Every session ends in order: the engine's TURN allocations are released
        // (a Refresh of lifetime 0, answered or `RELEASE_LINGER` spent) before the
        // sockets close, so a later Allocate is never refused with 437.
        if let Err(e) = driver.shutdown(RELEASE_LINGER).await {
            tracing::debug!("transport: driver shutdown: {e}");
        }
        match outcome? {
            LoopOutcome::Shutdown(done) => {
                if let Some(done) = done {
                    let _ = done.send(());
                }
                return Ok(());
            }
            LoopOutcome::Reconnect(offer) => {
                match config.role {
                    TransportRole::Host => {
                        tracing::info!("transport(host): connection dropped; rebuilding session")
                    }
                    TransportRole::Viewer => {
                        tracing::info!("transport(viewer): session ended; rebuilding")
                    }
                }
                pending = offer.map(SignalMsg::Offer);
                // Let the runtime drop the closed sockets' readers, so a fixed
                // `RMD_BIND` port is free again for the next session's bind.
                rtci_stream_driver::runtime::yield_now().await;
            }
        }
    }
}

/// Both roles bundle every m= section on one transport (`max-bundle`, which rtci
/// takes as RFC 9429 section 4.1.1 `must-bundle`; RFC 8843 / RFC 9143 BUNDLE): the
/// video and data sections share one ICE transport from the initial offer on. Under
/// the default `balanced` the initial offer gives the video and the data section a
/// transport each, so the driver opens one socket per address *per transport*,
/// which a pinned `RMD_BIND` port cannot hold (the second bind finds the port
/// taken); it also gathers and allocates TURN twice, and our signalling carries
/// candidates without a section (all applied to index 0).
const BUNDLE_POLICY: RTCBundlePolicy = RTCBundlePolicy::MaxBundle;

/// The driver's addresses for the configured bind address.
///
/// - A wildcard (`0.0.0.0` / `::`, the default): every interface's addresses,
///   both families, chosen again at each session (RFC 8445 section 5.1.1.1:
///   no loopback, no deprecated or site-local forms). This is RFC 8828 Mode 1,
///   which needs the user's consent: running a host or viewer with the default
///   bind is that consent, and RMD needs it, since a viewer often reaches a host
///   over a second interface (a VPN such as a tailnet, a second LAN) that Mode 2
///   (the default route's interface only) would leave out. The driver's interface
///   monitor stays off: RMD rebuilds the session itself on a network change
///   ([`DriverCmd::IceRestart`]), and neither role answers a renegotiation.
/// - A concrete address (tests bind `127.0.0.1`): that address only, loopback
///   included (an explicit address is the application's choice).
/// - A non-zero port pins every socket to it (a firewalled host opens that port).
fn driver_config(bind: SocketAddr) -> anyhow::Result<PeerDriverConfig> {
    let config = if bind.ip().is_unspecified() {
        PeerDriverConfig::on_interfaces(AddressSelection::new().with_user_consent(true))
            .with_interface_check_interval(None)
    } else {
        PeerDriverConfig::on(vec![bind.ip()])
    };
    Ok(match bind.port() {
        0 => config,
        port => {
            config.with_udp_port_range(PortRange::new(port, port).context("transport bind port")?)
        }
    })
}

/// Build one `RTCRtpCodecParameters` entry at the 90 kHz video clock.
fn video_codec_param(
    mime_type: &str,
    sdp_fmtp_line: &str,
    payload_type: u8,
) -> RTCRtpCodecParameters {
    RTCRtpCodecParameters {
        rtp_codec: RTCRtpCodec {
            mime_type: mime_type.to_owned(),
            clock_rate: VIDEO_CLOCK_RATE,
            channels: 0,
            sdp_fmtp_line: sdp_fmtp_line.to_owned(),
            rtcp_feedback: vec![],
        },
        payload_type,
    }
}

/// The codec parameters registered on the media engine in preference order.
///
/// - `H265`: advertises HEVC (PT 104) first, H.264 High Profile (PT 102) second,
///   and Constrained Baseline (PT 103) third so Safari/Chrome negotiate hardware
///   HEVC while Firefox and native H.264 viewers seamlessly fall back to H.264.
/// - `H264`: advertises High Profile (PT 102, `640032`) first and Constrained
///   Baseline (PT 103, `42e01f`) second.
/// - `Av1`: single-codec AV1 (PT 41).
fn video_codecs(codec: VideoCodec) -> Vec<RTCRtpCodecParameters> {
    match codec {
        VideoCodec::H265 => vec![
            video_codec_param(MIME_TYPE_HEVC, H265_FMTP, H265_PAYLOAD_TYPE),
            video_codec_param(MIME_TYPE_H264, H264_HIGH_FMTP, H264_HIGH_PAYLOAD_TYPE),
            video_codec_param(
                MIME_TYPE_H264,
                H264_BASELINE_FMTP,
                H264_BASELINE_PAYLOAD_TYPE,
            ),
        ],
        VideoCodec::H264 => vec![
            video_codec_param(MIME_TYPE_H264, H264_HIGH_FMTP, H264_HIGH_PAYLOAD_TYPE),
            video_codec_param(
                MIME_TYPE_H264,
                H264_BASELINE_FMTP,
                H264_BASELINE_PAYLOAD_TYPE,
            ),
        ],
        VideoCodec::Av1 => vec![video_codec_param(MIME_TYPE_AV1, AV1_FMTP, AV1_PAYLOAD_TYPE)],
    }
}

/// Map a negotiated SDP video MIME type back to [`VideoCodec`].
fn video_codec_from_mime(mime_type: &str) -> VideoCodec {
    if mime_type.eq_ignore_ascii_case(MIME_TYPE_HEVC) {
        VideoCodec::H265
    } else if mime_type.eq_ignore_ascii_case(MIME_TYPE_AV1) {
        VideoCodec::Av1
    } else {
        VideoCodec::H264
    }
}

/// RTT-adaptive `playout-delay` RTP header extension (`10 ms` units).
///
/// Tells Chromium/Safari's WebRTC jitter buffer to render immediately (`0/0` ms)
/// on LAN / Tailscale links (`< 3 ms` RTT), give a tight `0..20 ms` budget on
/// fast Wi-Fi / regional links (`< 15 ms`), and relax to `0..100 ms` on WAN /
/// cellular links so jitter never causes stutter.
fn playout_delay_for_rtt_ms(rtt_ms: Option<f64>) -> PlayoutDelayExtension {
    match rtt_ms {
        None => PlayoutDelayExtension {
            min_delay: 0,
            max_delay: 0,
        },
        Some(ms) if ms < 3.0 => PlayoutDelayExtension {
            min_delay: 0,
            max_delay: 0,
        },
        Some(ms) if ms < 15.0 => PlayoutDelayExtension {
            min_delay: 0,
            max_delay: 2,
        },
        Some(_) => PlayoutDelayExtension {
            min_delay: 0,
            max_delay: 10,
        },
    }
}

/// Latest STUN connectivity-check RTT (ms) on the active ICE candidate pair.
fn active_candidate_pair_rtt_ms(pc: &mut RTCPeerConnection, now: Instant) -> Option<f64> {
    let report = pc.get_stats(now, StatsSelector::None);
    let mut fallback: Option<f64> = None;
    for entry in report.iter() {
        if let RTCStatsReportEntry::IceCandidatePair(pair) = entry
            && let Some(rtt_secs) = pair.current_round_trip_time
            && rtt_secs.is_finite()
            && rtt_secs >= 0.0
        {
            let ms = rtt_secs * 1000.0;
            if pair.nominated {
                return Some(ms);
            }
            if fallback.is_none() {
                fallback = Some(ms);
            }
        }
    }
    fallback
}

/// Whether an H.264 `a=fmtp` line carries a High Profile `profile-level-id`
/// (`profile_idc == 0x64`).
fn is_h264_high_profile(fmtp: &str) -> bool {
    fmtp.split(';').any(|part| {
        let part = part.trim();
        let Some((k, v)) = part.split_once('=') else {
            return false;
        };
        k.trim().eq_ignore_ascii_case("profile-level-id")
            && v.trim().len() >= 2
            && v.trim()[..2].eq_ignore_ascii_case("64")
    })
}

/// Translate the app's ICE servers into `rtci`'s config type. The engine gathers
/// from them itself: `stun:` for server-reflexive candidates, `turn:` (UDP or
/// TCP) for relayed ones.
fn ice_servers(servers: &[IceServer]) -> Vec<RTCIceServer> {
    servers
        .iter()
        .filter(|s| !s.urls.is_empty())
        .map(|s| RTCIceServer {
            urls: s.urls.clone(),
            username: s.username.clone().unwrap_or_default(),
            credential: s.credential.clone().unwrap_or_default(),
        })
        .collect()
}

/// Host: offerer + video sender, with sender-side GCC + TWCC. Builds the peer
/// connection with its send track and `control` data channel (the offer is made
/// once the driver owns it).
fn host_session(
    config: &TransportConfig,
    bitrate_bps: &Arc<AtomicU32>,
    negotiated_high_profile: &Arc<AtomicBool>,
    negotiated_video_codec: &Arc<AtomicU8>,
    pacer_paused: &Arc<AtomicBool>,
    now: Instant,
) -> anyhow::Result<(RTCPeerConnection, RoleState)> {
    // Media engine: register the configured send codec(s) in preference order
    // (H.265 + H.264 High + Baseline, H.264 High + Baseline, or AV1), plus the
    // `playout-delay` RTP header extension so browsers drop their default
    // 50–100 ms jitter buffer to 0 ms on LAN/Tailscale.
    let mut media_engine = MediaEngine::default();
    let codecs = video_codecs(config.video_codec);
    for codec in &codecs {
        media_engine
            .register_codec(codec.clone(), RtpCodecKind::Video)
            .context("register video codec")?;
    }
    media_engine
        .register_header_extension(
            RTCRtpHeaderExtensionCapability {
                uri: PLAYOUT_DELAY_URI.to_owned(),
            },
            RtpCodecKind::Video,
            None,
        )
        .context("register playout-delay header extension")?;
    media_engine
        .register_header_extension(
            RTCRtpHeaderExtensionCapability {
                uri: COLOR_SPACE_URI.to_owned(),
            },
            RtpCodecKind::Video,
            None,
        )
        .context("register color-space header extension")?;
    let primary_codec = codecs[0].clone();

    // Interceptor chain: default SDP/codec set (keeps Safari-compatible H.264
    // offer without RED/ULPFEC `rrtr` mismatches) upgraded with Chrome's GCC
    // estimators (Trendline delay + LossBasedBweV2 + one-decrease-per-RTT) so
    // Wi-Fi/TURN jitter spikes don't collapse the target bitrate to 100 kbps,
    // plus `recovery_probing = true` and a tight 400 ms `QueueOverflow::Drop`
    // pacer bound so interactive latency stays pinned near live.
    // On pure LAN/direct sessions (no ICE servers configured), start with a
    // higher burst ceiling so 4K60 / 1440p120 keyframes cross immediately.
    let max_bps = f64::from(config.video_bitrate_bps).max(300_000.0);
    let start_cap = if config.ice_servers.is_empty() {
        LAN_START_BITRATE_CAP
    } else {
        1_500_000.0
    };
    let start_bps = max_bps.min(start_cap);
    let mut options = DefaultInterceptorOptions::default();
    options.congestion_start_bitrate = start_bps;
    options.congestion_max_bitrate = max_bps;
    options.gcc_delay_estimator = DelayEstimator::Trendline;
    options.gcc_loss_based_estimator = LossBasedEstimator::LossBasedBweV2;
    options.gcc_one_decrease_per_round_trip = true;
    options.pacer_queue_overflow = PacerQueueOverflow::Drop;
    options.recovery_probing = true;
    let (registry, handles) =
        register_default_interceptors_with_options(Registry::new(), &mut media_engine, &options)
            .context("default interceptors")?;
    let registry = registry.with_per_rtp_session_lazy(Slot::Pacer, true, move || {
        PerRtpSession::lazy(move || {
            PacerBuilder::new()
                .with_target_bitrate(start_bps)
                .with_immediate_release(true)
                .with_queue_overflow(PacerQueueOverflow::Drop)
                .with_queue_time_limit(Some(PACER_QUEUE_TIME_LIMIT))
                .build()
        })
        .with_idle_until_called(true)
    });
    let gcc = handles.congestion_control;
    // Cap GCC at the host's configured bitrate (the estimator's own ceiling is far
    // higher), exactly as the fork's `with_max_bitrate` did: GCC still backs off
    // toward its floor on congestion; this only bounds it to what we asked for.
    gcc.set_session_bitrate_limit(Some(f64::from(config.video_bitrate_bps)));
    // Match the encoder's initial target to the pacer's start rate until GCC
    // processes feedback and probes upward (prevents blasting 8 Mbps into a
    // 1.5 Mbps initial pacer bucket on connect).
    bitrate_bps.store(start_bps as u32, Ordering::Relaxed);

    let mut pc = RTCPeerConnectionBuilder::new()
        .with_configuration(
            RTCConfigurationBuilder::new()
                .with_ice_servers(ice_servers(&config.ice_servers))
                .with_bundle_policy(BUNDLE_POLICY)
                .build(),
        )
        .with_setting_engine(app_engine_policy(SettingEngineBuilder::new()).build())
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .build(now)
        .context("build host peer connection")?;
    pc.enable_event_log(now, MAX_EVENT_LOG_RECORDS);
    let created_unix_ms = wall_unix_ms();

    // Add the video send track (its SSRC drives the packetizer) and the reliable
    // ordered control data channel *before* creating the offer, so both are
    // negotiated in the initial SDP. Leave `encoding.codec` unset (default) so
    // `add_track` offers EVERY registered codec on the media engine (High first,
    // Baseline fallback) rather than pinning codec preferences to only one.
    let video_ssrc: SSRC = rand::random();
    let track = MediaStreamTrack::new(
        "rmd-video".to_owned(),
        "rmd-video-track".to_owned(),
        "rmd-video-label".to_owned(),
        RtpCodecKind::Video,
        vec![RTCRtpEncodingParameters {
            rtp_coding_parameters: RTCRtpCodingParameters {
                ssrc: Some(video_ssrc),
                ..Default::default()
            },
            ..Default::default()
        }],
    );
    let video_sender_id = pc.add_track(track).context("add video track")?;

    let _ = pc
        .create_data_channel(
            "control",
            Some(RTCDataChannelInit::new().with_ordered(true)), // reliable + ordered (no lifetime/retransmit limits)
        )
        .context("create control data channel")?;

    // Packetizer for outbound encoded frames. The payloader is selected from the
    // codec's MIME type (H264Payloader or Av1Payloader) by the fork; the actual
    // wire payload type is refreshed from `sender.send_codec("")` once the remote
    // answer is applied.
    let packetizer: Box<dyn Packetizer> = Box::new(new_packetizer(
        now,
        RTP_OUTBOUND_MTU,
        primary_codec.payload_type,
        video_ssrc,
        primary_codec
            .rtp_codec
            .payloader()
            .context("video payloader")?,
        Box::new(rtci::rtp::sequence::new_random_sequencer()),
        VIDEO_CLOCK_RATE,
    ));

    let state = RoleState {
        gcc: Some(gcc),
        pli_sender_ssrc: 0,
        video: Some(VideoSend {
            sender_id: video_sender_id,
            ssrc: video_ssrc,
            payload_type: primary_codec.payload_type,
            codec: config.video_codec,
            packetizer,
            base_ts_micros: None,
            last_rtp_offset: 0,
        }),
        sample_builder: None,
        remote_video_ssrc: None,
        data_channel_id: None,
        pending_data: Vec::new(),
        remote_description_set: false,
        pending_remote_candidates: Vec::new(),
        bitrate_bps: bitrate_bps.clone(),
        default_bitrate_bps: config.video_bitrate_bps,
        max_bitrate_bps: config.video_bitrate_bps,
        negotiated_high_profile: negotiated_high_profile.clone(),
        negotiated_video_codec: negotiated_video_codec.clone(),
        pacer_paused: pacer_paused.clone(),
        playout_delay: playout_delay_for_rtt_ms(None),
        hdr_color_space: false,
        last_rtt_poll: None,
        last_stats_poll: None,
        last_pacer_discard_kf: None,
        session_start: now,
        session_start_unix_us: created_unix_ms.saturating_mul(1_000),
        flight_recorder: new_flight_recorder(true, created_unix_ms),
        event_log_records: VecDeque::with_capacity(128),
        stats_snapshots: VecDeque::with_capacity(MAX_STATS_SNAPSHOTS),
        is_host: true,
        negotiated_once: false,
        rebuild: false,
        pending_offer: None,
    };
    Ok((pc, state))
}

/// Viewer: answerer + video receiver, default interceptors (incl. TWCC receiver).
fn viewer_session(
    config: &TransportConfig,
    bitrate_bps: &Arc<AtomicU32>,
    negotiated_high_profile: &Arc<AtomicBool>,
    negotiated_video_codec: &Arc<AtomicU8>,
    pacer_paused: &Arc<AtomicBool>,
    now: Instant,
) -> anyhow::Result<(RTCPeerConnection, RoleState)> {
    // The viewer receives H.264 (its SampleBuilder uses the H.264 depacketizer;
    // AV1 has no pure-Rust decoder and is consumed only by the browser viewer).
    // Register both High Profile and Constrained Baseline so we accept either.
    let mut media_engine = MediaEngine::default();
    for codec in video_codecs(VideoCodec::H264) {
        media_engine
            .register_codec(codec, RtpCodecKind::Video)
            .context("register H264 codec")?;
    }
    media_engine
        .register_header_extension(
            RTCRtpHeaderExtensionCapability {
                uri: PLAYOUT_DELAY_URI.to_owned(),
            },
            RtpCodecKind::Video,
            None,
        )
        .context("register playout-delay header extension")?;

    // Default interceptors give us NACK, RTCP reports, and — crucially for the
    // host's GCC — the TWCC *receiver* that generates congestion feedback.
    // (The congestion-control handles only matter to a sender; the viewer
    // drops them.)
    let (registry, _handles) =
        register_default_interceptors_with_handles(Registry::new(), &mut media_engine)
            .context("default interceptors")?;

    // As the answerer we take the DTLS server role (host becomes the client).
    // `require_post_quantum` (the native viewer's default): refuse a host whose
    // ClientHello has no hybrid group, so the session's DTLS-SRTP and data-channel
    // keys are post-quantum or there is no session. Only here: the host also
    // serves browsers, which are DTLS 1.2 without the hybrids.
    let setting_engine = app_engine_policy(SettingEngineBuilder::new())
        .dtls(|d| {
            d.with_answering_role(RTCDtlsRole::Server)
                .with_require_post_quantum_key_exchange(config.require_post_quantum)
        })
        .build();

    let mut pc = RTCPeerConnectionBuilder::new()
        .with_configuration(
            RTCConfigurationBuilder::new()
                .with_ice_servers(ice_servers(&config.ice_servers))
                .with_bundle_policy(BUNDLE_POLICY)
                .build(),
        )
        .with_setting_engine(setting_engine)
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .build(now)
        .context("build viewer peer connection")?;
    pc.enable_event_log(now, MAX_EVENT_LOG_RECORDS);
    let created_unix_ms = wall_unix_ms();

    // Receive one video track.
    pc.add_transceiver_from_kind(RtpCodecKind::Video, Some(RTCRtpTransceiverInit::recvonly()))
        .context("add recvonly video transceiver")?;

    // H.264 depacketizer + sample builder reassemble RTP into Annex-B access
    // units. `H264Packet` defaults to `is_avc = false`, so it emits NAL units
    // delimited by the 0x00000001 Annex-B start code — exactly what a decoder
    // (e.g. openh264) expects.
    let sample_builder = SampleBuilder::new(
        SAMPLE_BUILDER_MAX_LATE,
        H264Packet::default(),
        VIDEO_CLOCK_RATE,
    );

    let state = RoleState {
        gcc: None,
        // Our RTCP sender SSRC for PLIs. Never 0: the host treats a 0-sender PLI
        // as its own pacer's discard, not a viewer request.
        pli_sender_ssrc: rand::random::<u32>().max(1),
        video: None,
        sample_builder: Some(sample_builder),
        remote_video_ssrc: None,
        data_channel_id: None,
        pending_data: Vec::new(),
        remote_description_set: false,
        pending_remote_candidates: Vec::new(),
        bitrate_bps: bitrate_bps.clone(),
        default_bitrate_bps: config.video_bitrate_bps,
        max_bitrate_bps: config.video_bitrate_bps,
        negotiated_high_profile: negotiated_high_profile.clone(),
        negotiated_video_codec: negotiated_video_codec.clone(),
        pacer_paused: pacer_paused.clone(),
        playout_delay: playout_delay_for_rtt_ms(None),
        hdr_color_space: false,
        last_rtt_poll: None,
        last_stats_poll: None,
        last_pacer_discard_kf: None,
        session_start: now,
        session_start_unix_us: created_unix_ms.saturating_mul(1_000),
        flight_recorder: new_flight_recorder(false, created_unix_ms),
        event_log_records: VecDeque::with_capacity(128),
        stats_snapshots: VecDeque::with_capacity(MAX_STATS_SNAPSHOTS),
        is_host: false,
        negotiated_once: false,
        rebuild: false,
        pending_offer: None,
    };
    Ok((pc, state))
}

/// Engine settings this transport sets on both roles.
///
/// - mDNS query-only: resolve a browser viewer's obfuscated `<uuid>.local` host
///   candidates to their real LAN IPs so same-Wi-Fi sessions connect directly
///   over LAN (~2–5 ms RTT, full Wi-Fi bandwidth) instead of hairpinning through
///   TURN. Local host candidates still advertise plain IPs, and `rtci-stream-driver`
///   only opens port-5353 sockets lazily when a `.local` candidate arrives — if
///   the OS denies multicast access, the driver marks mDNS unavailable and falls
///   back to STUN/TURN cleanly without failing the session.
/// - ICE "failed" without end-of-candidates: since rtci 0.3.0 a transport whose
///   checks failed (or whose consent expired) is "disconnected", never "failed",
///   until both sides have signalled end-of-candidates (W3C webrtc-pc 5.6.4).
///   Our signaling never carries end-of-candidates, and `drain_events` rebuilds a
///   session that never connected only on `Failed`, so without this a host whose
///   viewer's checks all failed would park on a dead peer connection. `true` is
///   libwebrtc's behaviour: "failed" once the RFC 8863 PAC timer (39.5 s) expires.
/// - Data-channel congestion coupling: since rtci 0.5.0 the data channels' send
///   rate is held to their share of the media congestion controller's target,
///   which would throttle file transfers to a fraction of the video bitrate.
///   `false` keeps SCTP's own congestion control in charge, as before.
/// - Bundle-only sections in the browser form: under [`BUNDLE_POLICY`] the host's
///   initial offer marks the data section `a=bundle-only`. rtci's default writes it
///   in the RFC 9143 form (no a=rtcp-mux, no ICE credentials), and Chromium,
///   Firefox and WebKit all refuse such an offer (rtci's interop cell "max-bundle:
///   Rust offers ... in the RFC 9143 form (default profile)", na-browser on all
///   three; the setting's own docs). `true` writes the form browsers accept, which
///   the cells "max-bundle: Rust offers ... (Chrome profile)" pass on all three.
///
/// - Post-quantum 1024: as the DTLS 1.3 client, offer SecP384r1MLKEM1024 (RFC
///   10024: P-384 ECDH and ML-KEM-1024) first, with X25519MLKEM768's key share
///   second. A DTLS 1.3 server takes the first of the client's groups it holds a
///   share for. The host offers and a native viewer answers as the DTLS server
///   (`with_answering_dtls_role`), so the host is the client and the pair keys
///   with SecP384r1MLKEM1024. A browser viewer answers as the DTLS client (its
///   default `a=setup:active`) and offers X25519MLKEM768, which the host lists and
///   takes with no HelloRetryRequest. The cost is a ClientHello 1600 bytes larger
///   (three datagrams at the default MTU instead of two), once per session.
///
/// STUN and TURN gathering are the engine's defaults (`Engine`): it gathers from
/// the configured servers through the driver's sockets.
fn app_engine_policy(builder: SettingEngineBuilder) -> SettingEngineBuilder {
    builder
        .mdns(|m| m.with_mode(MulticastDnsMode::QueryOnly))
        .ice(|ice| ice.with_failed_without_end_of_candidates(true))
        .congestion(|c| c.with_data_channel_congestion_coupling(false))
        .sdp(|s| s.with_bundle_only_sections_in_browser_form(true))
        .dtls(|d| d.with_prefer_post_quantum_1024(true))
}

/// Log the video m-section's payload types (m=, rtpmap, fmtp) of a description,
/// so a viewer that gets packets but shows no picture can be matched against
/// what each side negotiated.
fn log_video_codecs(what: &str, sdp: &str) {
    let mut in_video = false;
    let mut lines = Vec::new();
    for line in sdp.lines() {
        if line.starts_with("m=") {
            in_video = line.starts_with("m=video");
        }
        if in_video
            && (line.starts_with("m=")
                || line.starts_with("a=rtpmap:")
                || line.starts_with("a=fmtp:"))
        {
            lines.push(line.trim_end());
        }
    }
    tracing::info!(video = %lines.join(" | "), "transport: {what} video codecs");
}

/// Outbound video send state (host only).
struct VideoSend {
    sender_id: RTCRtpSenderId,
    ssrc: SSRC,
    /// Negotiated wire RTP payload type (updated from `send_codec("")` once the
    /// remote answer is applied, e.g. 104 for H.265, 102 for H.264 High, 103
    /// for H.264 Baseline).
    payload_type: u8,
    /// Negotiated video codec currently configured on `packetizer`.
    codec: VideoCodec,
    packetizer: Box<dyn Packetizer>,
    /// Capture timestamp (µs) of the first access unit sent on this stream,
    /// anchored so the 90 kHz RTP clock advances with zero cumulative rounding
    /// drift across variable frame rates and static-screen idle pauses.
    base_ts_micros: Option<u64>,
    /// Last 90 kHz RTP timestamp offset applied relative to `base_ts_micros`.
    last_rtp_offset: u64,
}

/// Per-role state threaded through the generic event loop.
struct RoleState {
    /// Congestion-control handle (host only) — polled each pass for the GCC
    /// target bitrate.
    gcc: Option<CongestionControlHandle>,
    /// Sender SSRC of the PLIs we write when the sample builder gives up a gap
    /// (viewer only; non-zero).
    pli_sender_ssrc: SSRC,
    /// Video send path (host only).
    video: Option<VideoSend>,
    /// Video receive reassembly (viewer only).
    sample_builder: Option<SampleBuilder<H264Packet>>,
    /// SSRC of the remote video stream, from its RTP (viewer only) — the media
    /// SSRC of the PLIs we write.
    remote_video_ssrc: Option<SSRC>,
    /// Id of the open `control` data channel, once its `OnOpen` fires.
    data_channel_id: Option<RTCDataChannelId>,
    /// Data queued before the channel opened, sent in order on `OnOpen`.
    /// `Connected` (ICE + DTLS) fires before the SCTP association and the
    /// channel's DCEP handshake complete, so the first messages an app sends on
    /// `Connected` — the viewer's `Hello` — would otherwise be dropped on a fast
    /// path. Bounded by [`MAX_PENDING_DATA`]; a fresh session starts empty.
    pending_data: Vec<Bytes>,
    /// Whether a remote description has been applied yet. `add_remote_candidate`
    /// is only valid afterwards, so candidates that arrive early are buffered.
    remote_description_set: bool,
    /// Remote candidates received before the remote description was set.
    pending_remote_candidates: Vec<String>,
    /// Shared cell the encoder reads for its bitrate target.
    bitrate_bps: Arc<AtomicU32>,
    /// Host's configured default bitrate ceiling (bits/sec).
    default_bitrate_bps: u32,
    /// Active upper bound on GCC & published target bitrate (bits/sec), updated
    /// live via [`DriverCmd::SetMaxBitrate`].
    max_bitrate_bps: u32,
    /// Shared cell recording whether H.264 High Profile was negotiated.
    negotiated_high_profile: Arc<AtomicBool>,
    /// Shared cell recording the negotiated video codec (encoded as `VideoCodec::to_u8`).
    negotiated_video_codec: Arc<AtomicU8>,
    /// Shared cell recording whether `rtci`'s pacer has paused the video source
    /// (`RTCRtpSender::target_bitrates` returned `0.0`).
    pacer_paused: Arc<AtomicBool>,
    /// Current RTT-adaptive `playout-delay` RTP header extension stamped on
    /// outbound video packets (`0/0` ms on LAN/Tailscale).
    playout_delay: PlayoutDelayExtension,
    /// When `true`, stamp BT.2020 PQ HDR10 `color-space` RTP header extensions
    /// on outbound video keyframes (when negotiated in SDP).
    hdr_color_space: bool,
    /// Last virtual/wall instant we polled ICE RTT for `playout_delay` updates.
    last_rtt_poll: Option<Instant>,
    /// Last virtual/wall instant we captured a rolling `RTCStatsReport` snapshot.
    last_stats_poll: Option<Instant>,
    /// Last time a pacer discard triggered a recovery keyframe (rate-limited).
    last_pacer_discard_kf: Option<Instant>,
    /// Session creation instant (monotonic, matching the runtime's clock).
    session_start: Instant,
    /// Session creation wall-clock timestamp in Unix microseconds.
    session_start_unix_us: u64,
    /// Bounded-memory scrubbed `FlightRecorder` ring buffer (`scrub_payloads: true`).
    flight_recorder: FlightRecorder,
    /// Bounded rolling buffer of drained `rtci` event-log records.
    event_log_records: VecDeque<RTCEventLogRecord>,
    /// Bounded rolling buffer of 1 Hz `RTCStatsReport` snapshots `(ts_us, report)`.
    stats_snapshots: VecDeque<(u64, RTCStatsReport)>,

    // --- reconnect bookkeeping --------------------------------------------
    /// True on the host (offerer). The host rebuilds the session on connection
    /// loss; the viewer rebuilds when a fresh offer / loss is seen.
    is_host: bool,
    /// Whether we've completed a negotiation on this peer connection. A *second*
    /// offer (viewer) then means a new session → rebuild, since a browser reload
    /// (or host rebuild) brings fresh DTLS/SCTP that can't graft onto this PC.
    negotiated_once: bool,
    /// Set when the event loop should tear down this peer connection and rebuild
    /// a fresh one (new DTLS + data channel + offer). See [`LoopOutcome`].
    rebuild: bool,
    /// Viewer only: an offer to apply immediately on the rebuilt PC (the offer
    /// that triggered the rebuild). `None` means "wait for the host's new offer".
    pending_offer: Option<String>,
}

impl RoleState {
    fn elapsed_us(&self, now: Instant) -> u64 {
        u64::try_from(
            now.saturating_duration_since(self.session_start)
                .as_micros(),
        )
        .unwrap_or(u64::MAX)
    }

    fn drain_event_log(&mut self, pc: &mut RTCPeerConnection) {
        while let Some(rec) = pc.poll_event_log() {
            if self.event_log_records.len() >= MAX_EVENT_LOG_RECORDS {
                self.event_log_records.pop_front();
            }
            self.event_log_records.push_back(rec);
        }
    }

    fn push_stats_snapshot(&mut self, now: Instant, report: RTCStatsReport) {
        let ts_us = self.elapsed_us(now);
        if self.stats_snapshots.len() >= MAX_STATS_SNAPSHOTS {
            self.stats_snapshots.pop_front();
        }
        self.stats_snapshots.push_back((ts_us, report));
    }

    /// Export a scrubbed diagnostics JSON bundle containing the `FlightRecorder`
    /// summary plus a Chrome `chrome://webrtc-internals` JSON document.
    fn export_diagnostics_json(&mut self, pc: &mut RTCPeerConnection, now: Instant) -> String {
        self.drain_event_log(pc);
        let fresh_report = pc.get_stats(now, StatsSelector::None);
        self.push_stats_snapshot(now, fresh_report);
        let snapshots = self.stats_snapshots.make_contiguous();

        let event_log = RTCEventLog::from_records(
            Some(self.session_start_unix_us),
            self.event_log_records.iter().cloned().collect(),
        );
        let trace = self.flight_recorder.snapshot();
        let summary = FlightReplayer::new(trace.clone()).summary();

        let cfg = WebRtcInternalsConfig {
            peer_connection_id: "1-1".to_owned(),
            url: if self.is_host {
                "rtci-access://host".to_owned()
            } else {
                "rtci-access://viewer".to_owned()
            },
            user_agent: format!("rtci-access/{}", env!("CARGO_PKG_VERSION")),
            start_unix_micros: self.session_start_unix_us,
            pretty: false,
            ..WebRtcInternalsConfig::default()
        };
        let internals_str = WebRtcInternalsExporter::new(cfg).export_json(
            Some(&event_log),
            snapshots,
            Some(&trace),
        );
        let internals_val: serde_json::Value = match serde_json::from_str(&internals_str) {
            Ok(v) => v,
            Err(_) => serde_json::Value::String(internals_str),
        };

        let codec_name =
            match VideoCodec::from_u8(self.negotiated_video_codec.load(Ordering::Relaxed)) {
                VideoCodec::H264 => "h264",
                VideoCodec::Av1 => "av1",
                VideoCodec::H265 => "h265",
            };
        let anomalies: Vec<serde_json::Value> = summary
            .anomalies
            .iter()
            .map(|a| {
                serde_json::json!({
                    "ts_us": a.ts_us,
                    "kind": format!("{:?}", a.kind),
                })
            })
            .collect();

        serde_json::json!({
            "schema": "rtci-access-host-diagnostics-v1",
            "scrubbed": trace.scrubbed(),
            "engine": format!("rtci-access/{}", env!("CARGO_PKG_VERSION")),
            "negotiated": {
                "video_codec": codec_name,
                "h264_high_profile": self.negotiated_high_profile.load(Ordering::Relaxed),
                "hdr10_color_space": self.hdr_color_space,
                "target_bitrate_bps": self.bitrate_bps.load(Ordering::Relaxed),
                "max_bitrate_bps": self.max_bitrate_bps,
                "pacer_paused": self.pacer_paused.load(Ordering::Relaxed),
                "playout_delay_ms": [
                    self.playout_delay.min_delay * 10,
                    self.playout_delay.max_delay * 10,
                ],
            },
            "flight_recorder": {
                "scrubbed": trace.scrubbed(),
                "records": trace.records().len(),
                "pinned_records": trace.pinned_count(),
                "used_bytes": self.flight_recorder.used_bytes(),
                "max_bytes": self.flight_recorder.max_bytes(),
                "evicted_records": trace.evicted_records(),
                "duration_us": summary.duration_us,
                "api_calls": summary.api_calls,
                "anomalies": anomalies,
            },
            "webrtc_internals": internals_val,
        })
        .to_string()
    }
}

/// What the [`event_loop`] returns to its owner ([`run_on`]).
enum LoopOutcome {
    /// The transport handle was dropped or a shutdown was requested — exit, then
    /// confirm on the sender, if any, once the driver has shut down.
    Shutdown(Option<Sender<()>>),
    /// Rebuild a fresh peer connection and resume. The optional payload is an
    /// offer to apply on the fresh PC (viewer, when a new offer triggered it).
    Reconnect(Option<String>),
}

/// Emit a local offer/answer as a JSON-encoded signaling message.
fn emit_session(
    event_tx: &Sender<TransportEvent>,
    desc: &RTCSessionDescription,
) -> anyhow::Result<()> {
    let json = serde_json::to_string(desc).context("serialize session description")?;
    let msg = if desc.sdp_type == rtci::peer_connection::sdp::RTCSdpType::Offer {
        SignalMsg::Offer(json)
    } else {
        SignalMsg::Answer(json)
    };
    let _ = event_tx.send(TransportEvent::LocalSignal(msg));
    Ok(())
}

/// What ended one wait of the [`event_loop`].
enum Woke {
    Stepped(rtci::Result<()>),
    Command(Option<DriverCmd>),
}

/// The per-session pump around the [`PeerDriver`].
///
/// Each pass: apply every queued command, surface the connection's events and
/// reads as [`TransportEvent`]s, publish the GCC estimate, then step the driver
/// (its sockets and timers) until a datagram, a timer, the sample builder's
/// deadline or the next command.
async fn event_loop(
    driver: &mut PeerDriver,
    cmd_rx: &mut UnboundedReceiver<DriverCmd>,
    event_tx: &Sender<TransportEvent>,
    state: &mut RoleState,
    initial_signal: Option<SignalMsg>,
) -> anyhow::Result<LoopOutcome> {
    let mut connected = false;

    // On a viewer rebuild, apply the offer that triggered it to the fresh PC.
    if let Some(msg) = initial_signal {
        let now = driver.runtime().now();
        if let Err(e) = apply_signal(driver.pc_mut(), now, event_tx, state, msg) {
            tracing::warn!("transport: applying rebuild offer failed: {e:?}");
        }
    }

    loop {
        // 1. Drain inbound media/data first so viewer mouse/keyboard input and
        //    RTCP feedback are delivered immediately before we spend time
        //    packetizing outbound video frames.
        drain_reads(driver.pc_mut(), event_tx, state);

        // 2. Apply every queued application command, prioritizing control/data
        //    (input, signaling, bitrate caps) ahead of outbound video frames.
        let mut deferred_video = Vec::new();
        loop {
            match cmd_rx.try_recv() {
                Ok(cmd @ DriverCmd::Video { .. }) => deferred_video.push(cmd),
                Ok(cmd) => {
                    if let CommandOutcome::Shutdown(done) =
                        handle_command(driver, event_tx, state, cmd)
                    {
                        return Ok(LoopOutcome::Shutdown(done));
                    }
                }
                Err(TryRecvError::Empty) => break,
                // The Transport handle was dropped — tear down cleanly.
                Err(TryRecvError::Disconnected) => return Ok(LoopOutcome::Shutdown(None)),
            }
        }
        for cmd in deferred_video {
            if let CommandOutcome::Shutdown(done) = handle_command(driver, event_tx, state, cmd) {
                return Ok(LoopOutcome::Shutdown(done));
            }
        }

        // 3. Hand what the commands produced to the sockets, then surface
        //    connection-state and ICE-candidate events.
        driver.flush().context("driver flush")?;
        drain_events(driver, event_tx, state, &mut connected);

        // 3b. A lost connection (host) or a new-session offer (viewer) asks us to
        //     rebuild a fresh peer connection rather than patch this one. A session
        //     that was up is over now: say so, so the app drops what it derived
        //     from it (authorization, channel binding) before anything from the
        //     next peer connection arrives (H3).
        if state.rebuild {
            if connected {
                let _ = event_tx.send(TransportEvent::Disconnected);
            }
            return Ok(LoopOutcome::Reconnect(state.pending_offer.take()));
        }

        // 4. Drain any inbound media / data surfaced during flush.
        drain_reads(driver.pc_mut(), event_tx, state);

        // 4. Publish the latest GCC estimate and pacer pause state (host only).
        //    Hold off on updating the GCC rate until feedback has been processed
        //    (the estimator's loss figure exists only then), so the encoder keeps
        //    its start rate rather than jumping before feedback arrives.
        if let Some(gcc) = &state.gcc
            && gcc.stats().packet_loss.is_some()
        {
            let bps = (gcc.target_bitrate() as u32)
                .min(state.max_bitrate_bps)
                .max(200_000);
            let prev = state.bitrate_bps.swap(bps, Ordering::Relaxed);
            if prev != bps {
                tracing::debug!("transport: GCC target bitrate -> {bps} bps");
            }
        }
        if let Some(video) = &state.video
            && let Some(sender) = driver.pc_mut().rtp_sender(video.sender_id)
        {
            let targets = sender.target_bitrates();
            let paused = !targets.is_empty() && targets.iter().all(|(_, bps)| *bps <= 0.0);
            let was_paused = state.pacer_paused.swap(paused, Ordering::Relaxed);
            if paused != was_paused {
                tracing::info!(paused, "transport: pacer backpressure state changed");
            }
        }

        // 4b. Adapt outbound `playout-delay` RTP header extension to the active
        //     ICE candidate pair's RTT (0/0 ms on LAN/Tailscale, relaxing only
        //     on higher-RTT WAN/cellular links), record BWE samples in the
        //     FlightRecorder, and capture 1 Hz stats snapshots for diagnostics.
        let now = driver.runtime().now();
        state.drain_event_log(driver.pc_mut());
        if state.is_host
            && connected
            && state
                .last_rtt_poll
                .is_none_or(|t| now.saturating_duration_since(t) >= RTT_POLL_INTERVAL)
        {
            state.last_rtt_poll = Some(now);
            let rtt_ms = active_candidate_pair_rtt_ms(driver.pc_mut(), now);
            let next_pd = playout_delay_for_rtt_ms(rtt_ms);
            if next_pd != state.playout_delay {
                tracing::info!(
                    rtt_ms = ?rtt_ms,
                    min_ms = next_pd.min_delay * 10,
                    max_ms = next_pd.max_delay * 10,
                    "transport(host): updated playout-delay RTP extension"
                );
                state.playout_delay = next_pd;
            }
            let ts_us = state.elapsed_us(now);
            let target_bps = u64::from(state.bitrate_bps.load(Ordering::Relaxed));
            let rtt_us = rtt_ms.map(|ms| (ms * 1000.0) as u64).unwrap_or(0);
            let loss_q8 = state
                .gcc
                .as_ref()
                .and_then(|g| g.stats().packet_loss)
                .map(|loss| (loss.clamp(0.0, 1.0) * 255.0).round() as u8)
                .unwrap_or(0);
            state
                .flight_recorder
                .record_bwe_sample(ts_us, target_bps, rtt_us, loss_q8, 0);
        }
        if connected
            && state
                .last_stats_poll
                .is_none_or(|t| now.saturating_duration_since(t) >= STATS_SNAPSHOT_INTERVAL)
        {
            state.last_stats_poll = Some(now);
            let report = driver.pc_mut().get_stats(now, StatsSelector::None);
            state.push_stats_snapshot(now, report);
        }

        // 5. The viewer's sample builder gives a gap up after its wait bound; drive
        //    its `pop` when that comes due even if no packet arrives.
        if state
            .sample_builder
            .as_ref()
            .and_then(SampleBuilder::poll_timeout)
            .is_some_and(|t| t <= now)
        {
            pop_samples(driver.pc_mut(), event_tx, state, now, None);
        }
        let wait = state
            .sample_builder
            .as_ref()
            .and_then(SampleBuilder::poll_timeout)
            .map(|t| t.saturating_duration_since(now))
            .unwrap_or(MAX_STEP_WAIT)
            .min(MAX_STEP_WAIT)
            // A deadline the pop above could not clear must not spin the loop.
            .max(Duration::from_millis(1));

        // 6. Step the driver until something happens, or take the next command:
        //    poll `step` first so inbound UDP datagrams (viewer mouse/keyboard
        //    input & TWCC ACKs) are never starved by a steady 60 fps stream of
        //    outbound `DriverCmd::Video` frames. A step is cancel-safe.
        let woke = {
            let mut step = std::pin::pin!(driver.step(wait));
            let mut command = std::pin::pin!(cmd_rx.recv());
            std::future::poll_fn(|cx| {
                if let Poll::Ready(res) = step.as_mut().poll(cx) {
                    return Poll::Ready(Woke::Stepped(res));
                }
                command.as_mut().poll(cx).map(Woke::Command)
            })
            .await
        };
        match woke {
            Woke::Stepped(result) => result.context("driver step")?,
            Woke::Command(Some(cmd)) => {
                if let CommandOutcome::Shutdown(done) = handle_command(driver, event_tx, state, cmd)
                {
                    return Ok(LoopOutcome::Shutdown(done));
                }
            }
            Woke::Command(None) => return Ok(LoopOutcome::Shutdown(None)),
        }
    }
}

/// Whether a command asked the loop to keep running or shut down.
enum CommandOutcome {
    Continue,
    Shutdown(Option<Sender<()>>),
}

/// Apply one [`DriverCmd`].
fn handle_command(
    driver: &mut PeerDriver,
    event_tx: &Sender<TransportEvent>,
    state: &mut RoleState,
    cmd: DriverCmd,
) -> CommandOutcome {
    let now = driver.runtime().now();
    match cmd {
        DriverCmd::Video {
            annexb,
            is_keyframe,
            ts_micros,
        } => {
            send_video(driver.pc_mut(), state, &annexb, is_keyframe, ts_micros, now);
        }
        DriverCmd::Data(bytes) => send_data(driver.pc_mut(), state, &bytes, now),
        DriverCmd::Signal(msg) => {
            if let Err(e) = apply_signal(driver.pc_mut(), now, event_tx, state, msg) {
                tracing::warn!("transport: applying peer signal failed: {e:?}");
            }
        }
        DriverCmd::IceRestart => {
            // Host-initiated recovery: rebuild the session with a fresh offer.
            if state.is_host {
                let ts_us = state.elapsed_us(now);
                state
                    .flight_recorder
                    .record_api_call(ts_us, ApiCallKind::RestartIce);
                state.rebuild = true;
                tracing::info!("transport: session rebuild requested");
            }
        }
        DriverCmd::SetMaxBitrate(opt) => {
            if state.is_host {
                let cap = opt
                    .map(|b| b.clamp(200_000, state.default_bitrate_bps.max(200_000)))
                    .unwrap_or(state.default_bitrate_bps);
                state.max_bitrate_bps = cap;
                if let Some(gcc) = &state.gcc {
                    gcc.set_session_bitrate_limit(Some(f64::from(cap)));
                    // Apply immediately so the encoder clamps down on the very next
                    // frame instead of waiting for the next RTCP feedback interval.
                    let cur = if gcc.stats().packet_loss.is_some() {
                        (gcc.target_bitrate() as u32).min(cap).max(200_000)
                    } else {
                        cap
                    };
                    state.bitrate_bps.store(cur, Ordering::Relaxed);
                } else {
                    state.bitrate_bps.store(cap, Ordering::Relaxed);
                }
                tracing::info!(
                    max_bitrate_bps = cap,
                    "transport: updated video bitrate ceiling"
                );
            }
        }
        DriverCmd::SetHdrColorSpace(enabled) => {
            if state.is_host && state.hdr_color_space != enabled {
                state.hdr_color_space = enabled;
                let ts_us = state.elapsed_us(now);
                state.flight_recorder.record_state_marker(
                    ts_us,
                    "colorSpace",
                    if enabled { "hdr10-bt2020-pq" } else { "sdr" },
                );
                tracing::info!(
                    hdr10 = enabled,
                    "transport: updated RTP color-space signaling"
                );
            }
        }
        DriverCmd::ExportDiagnostics(reply) => {
            let json = state.export_diagnostics_json(driver.pc_mut(), now);
            let _ = reply.send(json);
        }
        DriverCmd::Shutdown(done) => return CommandOutcome::Shutdown(done),
        #[cfg(test)]
        DriverCmd::TlsParams(reply) => {
            use rtci::statistics::StatsSelector;
            use rtci::statistics::report::RTCStatsReportEntry;
            let report = driver.pc_mut().get_stats(now, StatsSelector::None);
            let params = report
                .iter()
                .find_map(|entry| match entry {
                    RTCStatsReportEntry::Transport(t) if !t.tls_version.is_empty() => {
                        let group = report.tls_group(&t.stats.id).unwrap_or_default();
                        Some((t.tls_version.clone(), group.to_owned()))
                    }
                    _ => None,
                })
                .unwrap_or_default();
            let _ = reply.send(params);
        }
    }
    CommandOutcome::Continue
}

/// Compute the monotonic 90 kHz RTP timestamp advance for `ts_micros` relative
/// to the first access unit on this stream, without cumulative integer rounding
/// drift.
fn advance_rtp_samples(
    base_ts_micros: &mut Option<u64>,
    last_rtp_offset: &mut u64,
    ts_micros: u64,
) -> u32 {
    let offset = match *base_ts_micros {
        Some(base) => {
            let elapsed = ts_micros.saturating_sub(base);
            ((u128::from(elapsed) * u128::from(VIDEO_CLOCK_RATE)) / 1_000_000) as u64
        }
        None => {
            *base_ts_micros = Some(ts_micros);
            0
        }
    };
    let delta = offset.saturating_sub(*last_rtp_offset);
    if delta > 0 {
        *last_rtp_offset = offset;
    }
    delta.min(u64::from(u32::MAX)) as u32
}

/// Packetize and send one Annex-B access unit on the video track (host).
fn send_video(
    pc: &mut RTCPeerConnection,
    state: &mut RoleState,
    annexb: &Bytes,
    is_keyframe: bool,
    ts_micros: u64,
    now: Instant,
) {
    let Some(video) = state.video.as_mut() else {
        return;
    };

    // `Packetizer::packetize(now, payload, samples)` stamps the CURRENT frame
    // with its existing timestamp and adds `samples` *afterwards* (for the next
    // frame). Passing the elapsed gap there shifted every static-screen pause
    // onto the *following* frame — causing a multi-second synthetic jitter spike
    // on the browser decoder every time motion resumed. Advance BEFORE
    // packetizing via `skip_samples`, then pass `0` to `packetize`.
    let samples = advance_rtp_samples(
        &mut video.base_ts_micros,
        &mut video.last_rtp_offset,
        ts_micros,
    );
    if samples > 0 {
        video.packetizer.skip_samples(samples);
    }

    let packets = match video.packetizer.packetize(now, annexb, 0) {
        Ok(p) => p,
        Err(e) => {
            tracing::debug!("transport: packetize failed: {e}");
            return;
        }
    };

    let ssrc = video.ssrc;
    let payload_type = video.payload_type;
    let sender_id = video.sender_id;
    let playout_delay = state.playout_delay;
    let hdr_ext: Option<(u8, Bytes)> = if state.hdr_color_space && is_keyframe {
        pc.rtp_sender(sender_id)
            .and_then(|mut s| {
                s.get_parameters()
                    .rtp_parameters
                    .header_extensions
                    .iter()
                    .find(|e| e.uri == COLOR_SPACE_URI)
                    .and_then(|e| u8::try_from(e.id).ok())
            })
            .and_then(|id| {
                hdr10_color_space_extension()
                    .marshal()
                    .ok()
                    .map(|raw| (id, raw.freeze()))
            })
    } else {
        None
    };
    for (idx, mut packet) in packets.into_iter().enumerate() {
        packet.header.ssrc = ssrc;
        packet.header.payload_type = payload_type;
        // Attach the HDR10 `color-space` header extension on the first packet
        // of keyframes (matching libwebrtc/WebRTC convention).
        if idx == 0
            && let Some((ext_id, ref raw)) = hdr_ext
        {
            let _ = packet.header.set_extension_upgrading(ext_id, raw.clone());
        }
        if let Some(mut sender) = pc.rtp_sender(sender_id)
            && let Err(e) = sender.write_rtp_with_playout_delay(now, packet, playout_delay)
        {
            // Common before negotiation completes; not fatal.
            tracing::trace!("transport: write_rtp dropped: {e}");
        }
    }
}

/// Messages held for the control channel before it opens; beyond this the
/// oldest is dropped (control traffic before open is a Hello or two).
const MAX_PENDING_DATA: usize = 64;

/// Send bytes on the control data channel (either role). Before the channel is
/// open the message is queued and goes out, in order, when `OnOpen` fires.
fn send_data(pc: &mut RTCPeerConnection, state: &mut RoleState, bytes: &Bytes, now: Instant) {
    let Some(id) = state.data_channel_id else {
        if state.pending_data.len() >= MAX_PENDING_DATA {
            tracing::warn!(
                "transport: data channel not open yet; dropping the oldest queued message"
            );
            state.pending_data.remove(0);
        }
        tracing::debug!("transport: data channel not open yet; queueing send");
        state.pending_data.push(bytes.clone());
        return;
    };
    if let Some(mut dc) = pc.data_channel(id)
        && let Err(e) = dc.send(now, BytesMut::from(bytes.as_ref()))
    {
        tracing::warn!("transport: data channel send error: {e}");
    }
}

/// Apply a peer signaling message (offer/answer/candidate).
fn apply_signal(
    pc: &mut RTCPeerConnection,
    now: Instant,
    event_tx: &Sender<TransportEvent>,
    state: &mut RoleState,
    msg: SignalMsg,
) -> anyhow::Result<()> {
    match msg {
        SignalMsg::Offer(json) => {
            // A second offer on an already-negotiated viewer PC is a *new* session
            // (the host rebuilt, or the browser reloaded): its fresh DTLS can't be
            // applied to this PC. Defer it to a fresh peer connection via rebuild.
            if state.negotiated_once {
                state.rebuild = true;
                state.pending_offer = Some(json);
                return Ok(());
            }

            // Viewer path: apply the remote offer and answer it. Setting the local
            // answer starts the driver's gathering; our candidates trickle as
            // `OnIceCandidateEvent`s.
            let ts_us = state.elapsed_us(now);
            let offer: RTCSessionDescription =
                serde_json::from_str(&json).context("parse remote offer")?;
            let offer_sdp = offer.sdp.clone();
            pc.set_remote_description(now, offer)
                .context("set remote offer")?;
            state
                .flight_recorder
                .record_api_call(ts_us, ApiCallKind::SetRemoteDescription(offer_sdp));
            state.remote_description_set = true;

            state
                .flight_recorder
                .record_api_call(ts_us, ApiCallKind::CreateAnswer);
            let answer = pc.create_answer(None).context("create answer")?;
            pc.set_local_description(now, answer.clone())
                .context("set local answer")?;
            state
                .flight_recorder
                .record_api_call(ts_us, ApiCallKind::SetLocalDescription(answer.sdp.clone()));
            emit_session(event_tx, &answer)?;

            state.negotiated_once = true;
            flush_remote_candidates(pc, state);
        }
        SignalMsg::Answer(json) => {
            // A second answer on an already-negotiated host PC means the viewer
            // re-announced (its browser PC was rebuilt after idle) and answered a
            // replayed offer. Our PC is already past have-local-offer ("stable"), so
            // this answer can't be applied — it errors with "from stable applying
            // false answer" and the session stalls forever. Rebuild with a fresh
            // offer (new ICE credentials) instead, mirroring the viewer's second-
            // offer path above; the fresh offer is replayed to the viewer and the
            // handshake completes cleanly.
            if state.negotiated_once {
                state.rebuild = true;
                state.pending_offer = None; // the host makes its own fresh offer
                tracing::info!(
                    "transport(host): answer after negotiation (viewer re-announce); \
                     rebuilding with a fresh offer"
                );
                return Ok(());
            }

            // Host path: apply the remote answer.
            let ts_us = state.elapsed_us(now);
            let answer: RTCSessionDescription =
                serde_json::from_str(&json).context("parse remote answer")?;
            log_video_codecs("remote answer", &answer.sdp);
            let answer_sdp = answer.sdp.clone();
            pc.set_remote_description(now, answer)
                .context("set remote answer")?;
            state
                .flight_recorder
                .record_api_call(ts_us, ApiCallKind::SetRemoteDescription(answer_sdp));
            if let Some(video) = state.video.as_mut()
                && let Some(negotiated) = pc
                    .rtp_sender(video.sender_id)
                    .and_then(|mut s| s.send_codec(""))
            {
                video.payload_type = negotiated.payload_type;
                let negotiated_codec = video_codec_from_mime(&negotiated.rtp_codec.mime_type);
                if negotiated_codec != video.codec {
                    match negotiated.rtp_codec.payloader() {
                        Ok(payloader) => {
                            video.packetizer = Box::new(new_packetizer(
                                now,
                                RTP_OUTBOUND_MTU,
                                negotiated.payload_type,
                                video.ssrc,
                                payloader,
                                Box::new(rtci::rtp::sequence::new_random_sequencer()),
                                VIDEO_CLOCK_RATE,
                            ));
                            video.codec = negotiated_codec;
                        }
                        Err(e) => {
                            tracing::warn!(
                                mime = %negotiated.rtp_codec.mime_type,
                                error = %e,
                                "transport(host): could not build payloader for negotiated codec"
                            );
                        }
                    }
                }
                state
                    .negotiated_video_codec
                    .store(negotiated_codec.to_u8(), Ordering::Relaxed);
                let high = negotiated_codec == VideoCodec::H264
                    && is_h264_high_profile(&negotiated.rtp_codec.sdp_fmtp_line);
                state.negotiated_high_profile.store(high, Ordering::Relaxed);
                tracing::info!(
                    mime = %negotiated.rtp_codec.mime_type,
                    codec = ?negotiated_codec,
                    payload_type = negotiated.payload_type,
                    fmtp = %negotiated.rtp_codec.sdp_fmtp_line,
                    high_profile = high,
                    "transport(host): negotiated outbound video codec"
                );
                state.flight_recorder.record_state_marker(
                    ts_us,
                    "videoCodec",
                    format!(
                        "{:?} pt={} high={} fmtp={}",
                        negotiated_codec,
                        negotiated.payload_type,
                        high,
                        negotiated.rtp_codec.sdp_fmtp_line
                    ),
                );
            }
            state.remote_description_set = true;
            state.negotiated_once = true;
            flush_remote_candidates(pc, state);
        }
        SignalMsg::Candidate(candidate) => {
            // `add_remote_candidate` requires the remote description to be set.
            // If it hasn't arrived yet, buffer and replay after it does.
            let ts_us = state.elapsed_us(now);
            state
                .flight_recorder
                .record_api_call(ts_us, ApiCallKind::AddIceCandidate(candidate.clone()));
            if state.remote_description_set {
                if let Err(e) = pc.add_remote_candidate(RTCIceCandidateInit {
                    candidate,
                    // Signaling carries only the candidate line; rtci (W3C
                    // addIceCandidate) needs a section. Index 0 is the BUNDLE transport.
                    sdp_mline_index: Some(0),
                    ..Default::default()
                }) {
                    tracing::debug!("transport: add_remote_candidate failed: {e}");
                }
            } else {
                state.pending_remote_candidates.push(candidate);
            }
        }
    }
    Ok(())
}

/// Replay any remote candidates buffered before the remote description existed.
fn flush_remote_candidates(pc: &mut RTCPeerConnection, state: &mut RoleState) {
    for candidate in state.pending_remote_candidates.drain(..) {
        if let Err(e) = pc.add_remote_candidate(RTCIceCandidateInit {
            candidate,
            // Signaling carries only the candidate line; rtci (W3C
            // addIceCandidate) needs a section. Index 0 is the BUNDLE transport.
            sdp_mline_index: Some(0),
            ..Default::default()
        }) {
            tracing::debug!("transport: buffered add_remote_candidate failed: {e}");
        }
    }
}

/// Drain the connection's events (which the driver has already acted on:
/// gathering, socket retirement) and its own, into transport events.
fn drain_events(
    driver: &mut PeerDriver,
    event_tx: &Sender<TransportEvent>,
    state: &mut RoleState,
    connected: &mut bool,
) {
    while let Some(event) = driver.poll_driver_event() {
        tracing::debug!(?event, "transport: driver event");
    }
    while let Some(event) = driver.poll_event() {
        let now = driver.runtime().now();
        match event {
            RTCPeerConnectionEvent::OnConnectionStateChangeEvent(s) => {
                let ts_us = state.elapsed_us(now);
                state.flight_recorder.record_state_marker(
                    ts_us,
                    "connectionState",
                    format!("{s:?}"),
                );
                match s {
                    RTCPeerConnectionState::Connected => {
                        if !*connected {
                            *connected = true;
                            let (local_fingerprint, remote_fingerprint) =
                                session_fingerprints(driver.pc_mut());
                            let _ = event_tx.send(TransportEvent::Connected {
                                local_fingerprint,
                                remote_fingerprint,
                            });
                        }
                    }
                    // Connection lost. A browser reload (or any reconnect) brings a
                    // fresh DTLS/SCTP association that can't be grafted onto this peer
                    // connection, so we tear it down and rebuild rather than ICE-
                    // restart. The host emits a fresh offer immediately; the viewer
                    // rebuilds and waits for it.
                    //
                    // `Failed` is terminal (dead ICE), so we rebuild even when the
                    // session never reached `Connected` — otherwise a host waiting
                    // with no viewer would park on a dead peer connection.
                    // `Closed` only happens when the session was shut down, so rebuild
                    // once a session was live.
                    //
                    // Do NOT tear down immediately on `Disconnected`: RFC 7675 consent
                    // marks a pair `Disconnected` after 5 s of missed STUN responses,
                    // which can recover on its own (and the browser viewer also waits
                    // for `Failed` before reconnecting). Killing the host PC on
                    // `Disconnected` broke self-healing and stranded the browser on a
                    // dead connection until its own ICE timed out to `Failed`.
                    RTCPeerConnectionState::Disconnected if *connected => {
                        tracing::warn!(
                            "transport: ICE temporarily disconnected; waiting for self-heal or Failed"
                        );
                    }
                    RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed
                        if *connected || matches!(s, RTCPeerConnectionState::Failed) =>
                    {
                        let was_connected = *connected;
                        *connected = false;
                        if was_connected {
                            let _ = event_tx.send(TransportEvent::Disconnected);
                        }
                        state.rebuild = true;
                        tracing::warn!(state = ?s, "transport: session torn down; rebuilding");
                    }
                    _ => {}
                }
            }
            RTCPeerConnectionEvent::OnIceCandidateEvent(ice) => {
                // `None` = gathering complete; we never signal end-of-candidates.
                let Some(candidate) = ice.candidate else {
                    continue;
                };
                if let Ok(init) = candidate.to_json()
                    && !init.candidate.is_empty()
                {
                    let _ = event_tx.send(TransportEvent::LocalSignal(SignalMsg::Candidate(
                        init.candidate,
                    )));
                }
            }
            RTCPeerConnectionEvent::OnDataChannel(RTCDataChannelEvent::OnOpen(id)) => {
                state.data_channel_id = Some(id);
                // Flush what the app sent on `Connected`, in order.
                let now = driver.runtime().now();
                let queued: Vec<Bytes> = state.pending_data.drain(..).collect();
                for bytes in queued {
                    send_data(driver.pc_mut(), state, &bytes, now);
                }
            }
            // Which path the session runs on (host/srflx/relay) — the first thing
            // to know when a remote session is slow or drops.
            RTCPeerConnectionEvent::OnSelectedCandidatePairChange(pair) => {
                let ts_us = state.elapsed_us(now);
                state
                    .flight_recorder
                    .record_state_marker(ts_us, "candidatePair", pair.to_string());
                tracing::info!(%pair, "transport: selected candidate pair");
            }
            RTCPeerConnectionEvent::OnPacerDiscard {
                frames,
                packets,
                octets,
                target_bitrate,
                ..
            } => {
                if state.is_host {
                    let ts_us = state.elapsed_us(now);
                    state.flight_recorder.record_state_marker(
                        ts_us,
                        "pacerDiscard",
                        format!(
                            "frames={frames} packets={packets} octets={octets} target_bps={target_bitrate:.0}"
                        ),
                    );
                    if target_bitrate.is_finite() && target_bitrate > 0.0 {
                        let bps = (target_bitrate.min(f64::from(u32::MAX)) as u32)
                            .min(state.max_bitrate_bps)
                            .max(200_000);
                        state.bitrate_bps.store(bps, Ordering::Relaxed);
                    }
                    // The pacer dropped whole queued video frames to stay inside
                    // its latency bound, breaking the H.264 P-frame reference
                    // chain. Request an IDR recovery keyframe (rate-limited so a
                    // transient burst doesn't storm IDRs) instead of letting the
                    // viewer freeze until the next periodic 5 s keyframe.
                    let now = driver.runtime().now();
                    if state.last_pacer_discard_kf.is_none_or(|t| {
                        now.saturating_duration_since(t) >= PACER_DISCARD_KF_COOLDOWN
                    }) {
                        state.last_pacer_discard_kf = Some(now);
                        let _ = event_tx.send(TransportEvent::KeyframeRequested);
                        tracing::warn!(
                            frames,
                            packets,
                            octets,
                            target_kbps = (target_bitrate / 1000.0) as u32,
                            "transport: pacer discarded queued video — requesting recovery keyframe"
                        );
                    } else {
                        tracing::debug!(
                            frames,
                            packets,
                            octets,
                            target_bitrate,
                            "transport: pacer discarded queued video"
                        );
                    }
                }
            }
            _ => {}
        }
    }
}

/// The DTLS certificate fingerprints of a connected session, RFC 8122 form
/// (`"SHA-256 AB:CD:…"`, upper case): ours from the local description the engine
/// wrote from our own certificate, the peer's as the SHA-256 of the DER
/// certificate its DTLS handshake verified (`get_remote_certificates`, empty
/// until the handshake completes, so only read once the connection is up). The
/// peer's `a=fingerprint` SDP line is never used: it is unauthenticated signaling
/// that a relay rewrites at will.
fn session_fingerprints(pc: &RTCPeerConnection) -> (String, String) {
    use rmd_protocol::proof::{certificate_fingerprint, fingerprint_from_sdp};
    let local = pc
        .local_description()
        .and_then(|d| fingerprint_from_sdp(&d.sdp))
        .unwrap_or_default();
    let remote = pc
        .dtls_transports()
        .first()
        .and_then(|t| t.get_remote_certificates().first().cloned())
        .map(|der| certificate_fingerprint(&der))
        .unwrap_or_default();
    if local.is_empty() || remote.is_empty() {
        tracing::warn!(
            local = local.is_empty(),
            remote = remote.is_empty(),
            "transport: a DTLS fingerprint is unavailable on Connected"
        );
    }
    (local, remote)
}

/// Drain inbound RTP (→ reassembled video) and data-channel messages.
fn drain_reads(
    pc: &mut RTCPeerConnection,
    event_tx: &Sender<TransportEvent>,
    state: &mut RoleState,
) {
    while let Some(TaggedRTCMessage { now, message }) = pc.poll_read() {
        match message {
            RTCMessage::RtpPacket(_track_id, packet) => {
                if let Some(sb) = state.sample_builder.as_mut() {
                    let ts = packet.header.timestamp;
                    state.remote_video_ssrc = Some(packet.header.ssrc);
                    sb.push(now, packet);
                    // Drain any completed access units.
                    pop_samples(pc, event_tx, state, now, Some(ts));
                }
            }
            RTCMessage::DataChannelMessage(_id, msg) => {
                let _ = event_tx.send(TransportEvent::Data(msg.data.freeze()));
            }
            RTCMessage::RtcpPacket(_, packets) => {
                // Most RTCP (RR/SR/NACK/TWCC) is consumed by interceptors. But a
                // Picture Loss Indication / Full Intra Request is the viewer asking
                // for a fresh keyframe after it lost packets it can't recover via
                // NACK — surface it so the host forces an IDR right away instead of
                // leaving the last frame stale until the ~2s periodic keyframe.
                //
                // rtci's pacer also injects a PLI with sender SSRC 0 when it discards
                // queued video; that is our own over-budget signal, not the viewer
                // asking, so it is skipped here (see `OnPacerDiscard`).
                let wants_keyframe = packets.iter().any(|p| {
                    let any = p.as_any();
                    if let Some(pli) = any.downcast_ref::<PictureLossIndication>() {
                        // Logged so live tests can confirm no browser sends PLI
                        // with sender SSRC 0 (which this filter would drop).
                        tracing::debug!(
                            sender_ssrc = pli.sender_ssrc,
                            media_ssrc = pli.media_ssrc,
                            "transport: PLI received"
                        );
                        return pli.sender_ssrc != 0;
                    }
                    any.is::<FullIntraRequest>()
                });
                if wants_keyframe {
                    let _ = event_tx.send(TransportEvent::KeyframeRequested);
                }
            }
            _ => {}
        }
    }
}

/// Emit every access unit the viewer's sample builder can release at `now`, then,
/// if it gave a gap up (lost packets past its wait bound), ask the host for a key
/// frame with a PLI. `pushed_ts` is the RTP timestamp of the packet just pushed
/// (the `ts_hint` used for samples released by a push); a timer-driven pop uses
/// each sample's own packet timestamp.
fn pop_samples(
    pc: &mut RTCPeerConnection,
    event_tx: &Sender<TransportEvent>,
    state: &mut RoleState,
    now: Instant,
    pushed_ts: Option<u32>,
) {
    let Some(sb) = state.sample_builder.as_mut() else {
        return;
    };
    while let Some(sample) = sb.pop(now) {
        let ts = pushed_ts.unwrap_or(sample.packet_timestamp);
        let _ = event_tx.send(TransportEvent::Video {
            annexb: sample.data,
            ts_hint: u64::from(ts),
        });
    }
    if sb.take_key_frame_request() {
        request_key_frame(pc, state, now);
    }
}

/// Write a PLI for the remote video stream on the (single) receiver.
fn request_key_frame(pc: &mut RTCPeerConnection, state: &RoleState, now: Instant) {
    let Some(media_ssrc) = state.remote_video_ssrc else {
        return;
    };
    let receivers: Vec<_> = pc.get_receivers().collect();
    for id in receivers {
        if let Some(mut receiver) = pc.rtp_receiver(id) {
            let pli = PictureLossIndication {
                sender_ssrc: state.pli_sender_ssrc,
                media_ssrc,
            };
            match receiver.write_rtcp(now, vec![Box::new(pli)]) {
                Ok(()) => tracing::debug!("transport: gap given up; requested a key frame"),
                Err(e) => tracing::debug!("transport: key-frame request failed: {e}"),
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests;
