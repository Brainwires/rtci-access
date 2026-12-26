//! Tests of the driver loop: the bind-address mapping, and whole sessions on
//! `rtci-stream-driver`'s `MockRuntime` (virtual clock, in-memory network: no
//! socket, and every run is the same), plus one live check of
//! [`crate::release_turn_allocations`] on real loopback sockets.

use super::*;
use rtci_stream_driver::runtime::mock::LinkConfig;
use rtci_stream_driver::runtime::{LocalInterface, MockRuntime};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::mpsc;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

const HOST_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1));
const VIEWER_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2));
const TURN_IP: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 0, 9));
/// How long the test script waits between two looks at the transports' events
/// (virtual time).
const TICK: Duration = Duration::from_millis(5);

// --- bind address -> driver addresses ----------------------------------------

#[test]
fn a_wildcard_bind_selects_every_interface_and_leaves_restarts_to_rmd() {
    let config = driver_config("0.0.0.0:0".parse().unwrap()).unwrap();
    let selection = config
        .address_selection
        .as_ref()
        .expect("a wildcard bind selects from the interfaces");
    // RFC 8828 Mode 1: every interface (RMD's host is reached over VPN / second
    // LAN interfaces too), never loopback (RFC 8445 section 5.1.1.1).
    assert!(selection.user_consent);
    assert!(!selection.filter.include_loopback);
    assert!(!selection.loopback_when_alone);
    // RMD rebuilds sessions itself; the driver's monitor would restart ICE, which
    // neither role answers.
    assert_eq!(config.interface_check_interval, None);
    assert!(config.addresses.is_empty());
    assert!(config.udp_port_range.is_none(), "port 0: any free port");

    let v6 = driver_config("[::]:0".parse().unwrap()).unwrap();
    assert!(v6.address_selection.is_some());
}

#[test]
fn a_concrete_bind_gathers_on_that_address_only() {
    let config = driver_config("127.0.0.1:0".parse().unwrap()).unwrap();
    assert_eq!(config.addresses, vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]);
    assert!(config.address_selection.is_none());
    assert!(config.udp_port_range.is_none());
}

#[test]
fn a_bind_port_pins_every_socket_to_it() {
    let config = driver_config("0.0.0.0:40000".parse().unwrap()).unwrap();
    let range = config.udp_port_range.expect("a pinned port");
    assert_eq!((range.min, range.max), (40000, 40000));
    let config = driver_config("192.168.1.5:40001".parse().unwrap()).unwrap();
    let range = config.udp_port_range.expect("a pinned port");
    assert_eq!((range.min, range.max), (40001, 40001));
}

// --- the host's offer as browsers read it -------------------------------------

/// Under `max-bundle` the host's initial offer marks every section after the
/// first `a=bundle-only`. Browsers refuse such an offer unless the bundle-only
/// sections carry ICE credentials (rtci's interop cells: every browser refuses the
/// RFC 9143 form; rtci `with_bundle_only_sections_in_browser_form`), so the web
/// viewer could not connect. Every section of the host's offer must therefore
/// carry `a=ice-ufrag`.
#[test]
fn the_hosts_offer_writes_its_bundle_only_sections_in_the_form_browsers_accept() {
    let config = TransportConfig {
        role: TransportRole::Host,
        ice_servers: vec![],
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        video_bitrate_bps: 1_500_000,
        video_codec: VideoCodec::H264,
        require_post_quantum: false,
    };
    let bitrate = Arc::new(AtomicU32::new(config.video_bitrate_bps));
    let high_profile = Arc::new(AtomicBool::new(false));
    let video_codec = Arc::new(AtomicU8::new(config.video_codec.to_u8()));
    let pacer_paused = Arc::new(AtomicBool::new(false));
    let (mut pc, _state) = host_session(
        &config,
        &bitrate,
        &high_profile,
        &video_codec,
        &pacer_paused,
        Instant::now(),
    )
    .unwrap();
    let offer = pc.create_offer(None).unwrap();

    let sections: Vec<&str> = offer.sdp.split("\r\nm=").skip(1).collect();
    assert!(
        sections.len() >= 2,
        "video and data sections:\n{}",
        offer.sdp
    );
    assert!(
        sections[1..].iter().all(|s| s.contains("a=bundle-only")),
        "max-bundle: every section after the first is bundle-only:\n{}",
        offer.sdp
    );
    for section in &sections {
        assert!(
            section.contains("a=ice-ufrag:"),
            "a section without ICE credentials, which browsers refuse:\nm={section}"
        );
    }
}

/// For H.264 the host offers High Profile (PT 102, `640032`) first and
/// Constrained Baseline (PT 103, `42e01f`) second; AV1 remains single-codec.
#[test]
fn the_hosts_offer_advertises_h264_high_and_baseline_profiles() {
    let mk = |video_codec| {
        let config = TransportConfig {
            role: TransportRole::Host,
            ice_servers: vec![],
            bind_addr: "127.0.0.1:0".parse().unwrap(),
            video_bitrate_bps: 1_500_000,
            video_codec,
            require_post_quantum: false,
        };
        let bitrate = Arc::new(AtomicU32::new(config.video_bitrate_bps));
        let high_profile = Arc::new(AtomicBool::new(false));
        let negotiated_codec = Arc::new(AtomicU8::new(config.video_codec.to_u8()));
        let pacer_paused = Arc::new(AtomicBool::new(false));
        let (mut pc, _state) = host_session(
            &config,
            &bitrate,
            &high_profile,
            &negotiated_codec,
            &pacer_paused,
            Instant::now(),
        )
        .unwrap();
        pc.create_offer(None).unwrap().sdp
    };

    let h264_sdp = mk(VideoCodec::H264);
    assert!(
        h264_sdp.contains(
            "a=fmtp:102 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=640032"
        ),
        "expected H.264 High Profile on PT 102:\n{h264_sdp}"
    );
    assert!(
        h264_sdp.contains(
            "a=fmtp:103 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
        ),
        "expected H.264 Constrained Baseline on PT 103:\n{h264_sdp}"
    );
    let m_video = h264_sdp
        .lines()
        .find(|l| l.starts_with("m=video "))
        .expect("m=video line");
    let pos_102 = m_video.find(" 102").expect("PT 102 in m=video");
    let pos_103 = m_video.find(" 103").expect("PT 103 in m=video");
    assert!(
        pos_102 < pos_103,
        "High Profile (102) must be offered ahead of Baseline (103): {m_video}"
    );

    let av1_sdp = mk(VideoCodec::Av1);
    assert!(
        av1_sdp.contains("a=rtpmap:41 AV1/90000"),
        "expected AV1 on PT 41:\n{av1_sdp}"
    );
    assert!(
        !av1_sdp.contains("H264/90000"),
        "AV1 offer must not list H.264:\n{av1_sdp}"
    );

    let hevc_sdp = mk(VideoCodec::H265);
    assert!(
        hevc_sdp.contains("a=rtpmap:104 H265/90000"),
        "expected H.265 on PT 104:\n{hevc_sdp}"
    );
    assert!(
        hevc_sdp.contains("a=rtpmap:102 H264/90000"),
        "expected H.264 High fallback on PT 102:\n{hevc_sdp}"
    );
    assert!(
        hevc_sdp.contains(PLAYOUT_DELAY_URI),
        "expected playout-delay RTP header extension in offer:\n{hevc_sdp}"
    );
    let m_video_hevc = hevc_sdp
        .lines()
        .find(|l| l.starts_with("m=video "))
        .expect("m=video line");
    let pos_104 = m_video_hevc.find(" 104").expect("PT 104 in m=video");
    let pos_102 = m_video_hevc.find(" 102").expect("PT 102 in m=video");
    assert!(
        pos_104 < pos_102,
        "H.265 (104) must be offered ahead of H.264 High (102): {m_video_hevc}"
    );
}

#[test]
fn playout_delay_adapts_to_rtt_with_zero_on_lan() {
    assert_eq!(
        playout_delay_for_rtt_ms(None),
        PlayoutDelayExtension {
            min_delay: 0,
            max_delay: 0
        }
    );
    assert_eq!(
        playout_delay_for_rtt_ms(Some(1.2)),
        PlayoutDelayExtension {
            min_delay: 0,
            max_delay: 0
        }
    );
    assert_eq!(
        playout_delay_for_rtt_ms(Some(8.0)),
        PlayoutDelayExtension {
            min_delay: 0,
            max_delay: 2
        }
    );
    assert_eq!(
        playout_delay_for_rtt_ms(Some(35.0)),
        PlayoutDelayExtension {
            min_delay: 0,
            max_delay: 10
        }
    );
}

#[test]
fn hevc_host_negotiates_hevc_with_hevc_viewer_and_falls_back_to_h264() {
    let now = Instant::now();
    let host_cfg = TransportConfig {
        role: TransportRole::Host,
        ice_servers: vec![],
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        video_bitrate_bps: 8_000_000,
        video_codec: VideoCodec::H265,
        require_post_quantum: false,
    };

    // 1. H.264-only native viewer -> host falls back to H.264 High (PT 102) and
    //    swaps its packetizer + negotiated_video_codec to H264.
    {
        let h_br = Arc::new(AtomicU32::new(host_cfg.video_bitrate_bps));
        let h_hp = Arc::new(AtomicBool::new(false));
        let h_vc = Arc::new(AtomicU8::new(VideoCodec::H265.to_u8()));
        let h_pp = Arc::new(AtomicBool::new(false));
        let (mut hpc, mut hstate) =
            host_session(&host_cfg, &h_br, &h_hp, &h_vc, &h_pp, now).unwrap();
        let offer = hpc.create_offer(None).unwrap();
        hpc.set_local_description(now, offer.clone()).unwrap();

        let viewer_cfg = TransportConfig {
            role: TransportRole::Viewer,
            video_codec: VideoCodec::H264,
            ..host_cfg.clone()
        };
        let v_br = Arc::new(AtomicU32::new(viewer_cfg.video_bitrate_bps));
        let v_hp = Arc::new(AtomicBool::new(false));
        let v_vc = Arc::new(AtomicU8::new(VideoCodec::H264.to_u8()));
        let v_pp = Arc::new(AtomicBool::new(false));
        let (mut vpc, _vstate) =
            viewer_session(&viewer_cfg, &v_br, &v_hp, &v_vc, &v_pp, now).unwrap();
        vpc.set_remote_description(now, offer).unwrap();
        let answer = vpc.create_answer(None).unwrap();
        vpc.set_local_description(now, answer.clone()).unwrap();

        let (tx, _rx) = mpsc::channel();
        apply_signal(
            &mut hpc,
            now,
            &tx,
            &mut hstate,
            SignalMsg::Answer(serde_json::to_string(&answer).unwrap()),
        )
        .unwrap();

        assert_eq!(
            VideoCodec::from_u8(h_vc.load(Ordering::Relaxed)),
            VideoCodec::H264
        );
        assert!(h_hp.load(Ordering::Relaxed));
        assert_eq!(hstate.video.as_ref().unwrap().codec, VideoCodec::H264);
        assert_eq!(
            hstate.video.as_ref().unwrap().payload_type,
            H264_HIGH_PAYLOAD_TYPE
        );
    }

    // 2. HEVC-capable browser viewer -> host negotiates H.265 (PT 104).
    {
        let h_br = Arc::new(AtomicU32::new(host_cfg.video_bitrate_bps));
        let h_hp = Arc::new(AtomicBool::new(false));
        let h_vc = Arc::new(AtomicU8::new(VideoCodec::H265.to_u8()));
        let h_pp = Arc::new(AtomicBool::new(false));
        let (mut hpc, mut hstate) =
            host_session(&host_cfg, &h_br, &h_hp, &h_vc, &h_pp, now).unwrap();
        let offer = hpc.create_offer(None).unwrap();
        hpc.set_local_description(now, offer.clone()).unwrap();

        let mut v_me = MediaEngine::default();
        for c in video_codecs(VideoCodec::H265) {
            v_me.register_codec(c, RtpCodecKind::Video).unwrap();
        }
        v_me.register_header_extension(
            RTCRtpHeaderExtensionCapability {
                uri: PLAYOUT_DELAY_URI.to_owned(),
            },
            RtpCodecKind::Video,
            None,
        )
        .unwrap();
        let (reg, _) =
            register_default_interceptors_with_handles(Registry::new(), &mut v_me).unwrap();
        let mut vpc = RTCPeerConnectionBuilder::new()
            .with_configuration(
                RTCConfigurationBuilder::new()
                    .with_bundle_policy(BUNDLE_POLICY)
                    .build(),
            )
            .with_setting_engine(app_engine_policy(SettingEngineBuilder::new()).build())
            .with_media_engine(v_me)
            .with_interceptor_registry(reg)
            .build(now)
            .unwrap();
        vpc.add_transceiver_from_kind(RtpCodecKind::Video, Some(RTCRtpTransceiverInit::recvonly()))
            .unwrap();
        vpc.set_remote_description(now, offer).unwrap();
        let answer = vpc.create_answer(None).unwrap();
        assert!(
            answer.sdp.contains(PLAYOUT_DELAY_URI),
            "answer must negotiate playout-delay extension:\n{}",
            answer.sdp
        );
        vpc.set_local_description(now, answer.clone()).unwrap();

        let (tx, _rx) = mpsc::channel();
        apply_signal(
            &mut hpc,
            now,
            &tx,
            &mut hstate,
            SignalMsg::Answer(serde_json::to_string(&answer).unwrap()),
        )
        .unwrap();

        assert_eq!(
            VideoCodec::from_u8(h_vc.load(Ordering::Relaxed)),
            VideoCodec::H265
        );
        assert!(!h_hp.load(Ordering::Relaxed));
        assert_eq!(hstate.video.as_ref().unwrap().codec, VideoCodec::H265);
        assert_eq!(
            hstate.video.as_ref().unwrap().payload_type,
            H265_PAYLOAD_TYPE
        );
    }
}

/// Build a legacy Baseline-only viewer peer connection (pre-High-Profile viewer
/// registering only `42e01f` on PT 102) for interoperability testing.
fn legacy_baseline_viewer_session(
    bitrate_bps: &Arc<AtomicU32>,
    negotiated_high_profile: &Arc<AtomicBool>,
    now: Instant,
) -> anyhow::Result<(RTCPeerConnection, RoleState)> {
    let mut media_engine = MediaEngine::default();
    media_engine
        .register_codec(
            video_codec_param(MIME_TYPE_H264, H264_BASELINE_FMTP, 102),
            RtpCodecKind::Video,
        )
        .context("register legacy baseline H264 codec")?;
    let (registry, _handles) =
        register_default_interceptors_with_handles(Registry::new(), &mut media_engine)
            .context("default interceptors")?;
    let setting_engine = app_engine_policy(SettingEngineBuilder::new())
        .dtls(|d| {
            d.with_answering_role(RTCDtlsRole::Server)
                .with_require_post_quantum_key_exchange(true)
        })
        .build();
    let mut pc = RTCPeerConnectionBuilder::new()
        .with_configuration(
            RTCConfigurationBuilder::new()
                .with_bundle_policy(BUNDLE_POLICY)
                .build(),
        )
        .with_setting_engine(setting_engine)
        .with_media_engine(media_engine)
        .with_interceptor_registry(registry)
        .build(now)
        .context("build legacy viewer peer connection")?;
    pc.add_transceiver_from_kind(RtpCodecKind::Video, Some(RTCRtpTransceiverInit::recvonly()))
        .context("add recvonly video transceiver")?;
    let sample_builder = SampleBuilder::new(
        SAMPLE_BUILDER_MAX_LATE,
        H264Packet::default(),
        VIDEO_CLOCK_RATE,
    );
    let state = RoleState {
        gcc: None,
        pli_sender_ssrc: rand::random::<u32>().max(1),
        video: None,
        sample_builder: Some(sample_builder),
        remote_video_ssrc: None,
        data_channel_id: None,
        pending_data: Vec::new(),
        remote_description_set: false,
        pending_remote_candidates: Vec::new(),
        bitrate_bps: bitrate_bps.clone(),
        default_bitrate_bps: bitrate_bps.load(Ordering::Relaxed),
        max_bitrate_bps: bitrate_bps.load(Ordering::Relaxed),
        negotiated_high_profile: negotiated_high_profile.clone(),
        negotiated_video_codec: Arc::new(AtomicU8::new(VideoCodec::H264.to_u8())),
        pacer_paused: Arc::new(AtomicBool::new(false)),
        playout_delay: playout_delay_for_rtt_ms(None),
        hdr_color_space: false,
        last_rtt_poll: None,
        last_stats_poll: None,
        last_pacer_discard_kf: None,
        session_start: now,
        session_start_unix_us: 0,
        flight_recorder: new_flight_recorder(false, 0),
        event_log_records: VecDeque::new(),
        stats_snapshots: VecDeque::new(),
        is_host: false,
        negotiated_once: false,
        rebuild: false,
        pending_offer: None,
    };
    Ok((pc, state))
}

/// Host negotiates High Profile (PT 102) with a High-capable viewer and falls
/// back cleanly to Constrained Baseline (PT 103) — updating its outbound RTP
/// payload type with zero PT rewrites — when answering a legacy Baseline-only
/// viewer, delivering video in both cases.
#[test]
fn host_negotiates_high_with_modern_viewer_and_falls_back_to_baseline_with_legacy_viewer() {
    // 1. Direct SDP negotiation check: High-capable viewer selects High (PT 102).
    let now = Instant::now();
    let host_cfg = TransportConfig {
        role: TransportRole::Host,
        ice_servers: vec![],
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        video_bitrate_bps: 1_500_000,
        video_codec: VideoCodec::H264,
        require_post_quantum: false,
    };
    let viewer_cfg = TransportConfig {
        role: TransportRole::Viewer,
        require_post_quantum: true,
        ..host_cfg.clone()
    };
    {
        let h_br = Arc::new(AtomicU32::new(host_cfg.video_bitrate_bps));
        let h_hp = Arc::new(AtomicBool::new(false));
        let h_vc = Arc::new(AtomicU8::new(host_cfg.video_codec.to_u8()));
        let h_pp = Arc::new(AtomicBool::new(false));
        let (mut hpc, mut hstate) =
            host_session(&host_cfg, &h_br, &h_hp, &h_vc, &h_pp, now).unwrap();
        let offer = hpc.create_offer(None).unwrap();
        hpc.set_local_description(now, offer.clone()).unwrap();

        let v_br = Arc::new(AtomicU32::new(viewer_cfg.video_bitrate_bps));
        let v_hp = Arc::new(AtomicBool::new(false));
        let v_vc = Arc::new(AtomicU8::new(viewer_cfg.video_codec.to_u8()));
        let v_pp = Arc::new(AtomicBool::new(false));
        let (mut vpc, _vstate) =
            viewer_session(&viewer_cfg, &v_br, &v_hp, &v_vc, &v_pp, now).unwrap();
        vpc.set_remote_description(now, offer).unwrap();
        let answer = vpc.create_answer(None).unwrap();
        vpc.set_local_description(now, answer.clone()).unwrap();

        let (tx, _rx) = mpsc::channel();
        let answer_json = serde_json::to_string(&answer).unwrap();
        apply_signal(
            &mut hpc,
            now,
            &tx,
            &mut hstate,
            SignalMsg::Answer(answer_json),
        )
        .unwrap();

        assert!(
            h_hp.load(Ordering::Relaxed),
            "High-capable viewer should negotiate High Profile"
        );
        assert_eq!(
            hstate.video.as_ref().unwrap().payload_type,
            H264_HIGH_PAYLOAD_TYPE
        );
    }

    // 2. Full virtual-time session against a legacy Baseline-only viewer:
    //    host must fall back to Baseline (PT 103), stamp PT 103 with zero
    //    rewrites, and deliver video frames cleanly.
    let runtime = MockRuntime::new();
    runtime.net().set_links(
        HOST_IP,
        VIEWER_IP,
        LinkConfig::new().with_delay(Duration::from_millis(10)),
    );
    let (host, host_hp, host_loop) = peer_with_high_flag(
        &runtime,
        TransportRole::Host,
        SocketAddr::new(HOST_IP, 0),
        vec![],
    );
    let (v_cmd, mut v_cmd_rx) = unbounded_channel();
    let (v_ev_tx, v_events) = mpsc::channel();
    let viewer = Peer {
        cmd: v_cmd,
        events: v_events,
    };
    let viewer_runtime = runtime.clone();
    let viewer_loop = async move {
        let shared: Arc<dyn Runtime> = Arc::new(viewer_runtime);
        let dcfg = driver_config(SocketAddr::new(VIEWER_IP, 0))?;
        let br = Arc::new(AtomicU32::new(1_500_000));
        let hp = Arc::new(AtomicBool::new(false));
        let (pc, mut state) = legacy_baseline_viewer_session(&br, &hp, shared.now())?;
        let mut driver = PeerDriver::with_runtime(shared, pc, dcfg);
        let outcome = event_loop(&mut driver, &mut v_cmd_rx, &v_ev_tx, &mut state, None).await;
        let _ = driver.shutdown(RELEASE_LINGER).await;
        if let Ok(LoopOutcome::Shutdown(Some(ref done))) = outcome {
            let _ = done.send(());
        }
        outcome.map(|_| ())
    };

    let script = async {
        let mut bridge = Bridge::default();
        for _ in 0..2_000 {
            bridge.pump(&host, Some(&viewer));
            if bridge.connected() {
                break;
            }
            tick(&runtime).await;
        }
        let frame = synthetic_keyframe();
        let mut ts_micros = 0;
        for _ in 0..200 {
            if bridge.video.is_some() || !bridge.connected() {
                break;
            }
            let _ = host.cmd.send(DriverCmd::Video {
                annexb: frame.clone(),
                is_keyframe: true,
                ts_micros,
            });
            ts_micros += 33_000;
            for _ in 0..7 {
                bridge.pump(&host, Some(&viewer));
                tick(&runtime).await;
            }
        }
        let host_done = shut_down(&host);
        let viewer_done = shut_down(&viewer);
        confirmed(&runtime, &host_done, 1_000).await;
        confirmed(&runtime, &viewer_done, 1_000).await;
        bridge
    };
    let (bridge, host_result, viewer_result) =
        runtime.run(async { tokio::join!(script, host_loop, viewer_loop) });
    host_result.expect("host loop");
    viewer_result.expect("legacy viewer loop");

    assert!(bridge.connected(), "host and legacy viewer connect");
    assert!(
        !host_hp.load(Ordering::Relaxed),
        "legacy Baseline-only viewer must not report High Profile"
    );
    let answer = bridge
        .viewer_answer
        .as_deref()
        .expect("legacy viewer answered");
    assert!(
        answer.contains("profile-level-id=42e01f") && !answer.contains("profile-level-id=640032"),
        "legacy viewer answer must select Baseline only: {answer}"
    );
    let video = bridge
        .video
        .as_ref()
        .expect("legacy Baseline-only viewer must receive reassembled H.264 video");
    assert!(video.starts_with(&[0x00, 0x00, 0x00, 0x01]));
    assert!(video.windows(8).any(|w| w == [0xAB; 8]));
}

// --- sessions on virtual time -------------------------------------------------

/// One transport's ends, as `Transport` holds them, with its loop as a future
/// for the test to poll.
struct Peer {
    cmd: UnboundedSender<DriverCmd>,
    events: mpsc::Receiver<TransportEvent>,
}

fn peer(
    runtime: &MockRuntime,
    role: TransportRole,
    bind_addr: SocketAddr,
    ice_servers: Vec<IceServer>,
) -> (Peer, impl Future<Output = anyhow::Result<()>>) {
    let (p, _hp, fut) = peer_with_high_flag(runtime, role, bind_addr, ice_servers);
    (p, fut)
}

fn peer_with_high_flag(
    runtime: &MockRuntime,
    role: TransportRole,
    bind_addr: SocketAddr,
    ice_servers: Vec<IceServer>,
) -> (
    Peer,
    Arc<AtomicBool>,
    impl Future<Output = anyhow::Result<()>>,
) {
    let (cmd, cmd_rx) = unbounded_channel();
    let (event_tx, events) = mpsc::channel();
    let shared: Arc<dyn Runtime> = Arc::new(runtime.clone());
    let config = TransportConfig {
        role,
        ice_servers,
        bind_addr,
        video_bitrate_bps: 1_500_000,
        video_codec: VideoCodec::H264,
        require_post_quantum: matches!(role, TransportRole::Viewer),
    };
    let bitrate = Arc::new(AtomicU32::new(config.video_bitrate_bps));
    let high_profile = Arc::new(AtomicBool::new(false));
    let video_codec = Arc::new(AtomicU8::new(config.video_codec.to_u8()));
    let pacer_paused = Arc::new(AtomicBool::new(false));
    (
        Peer { cmd, events },
        high_profile.clone(),
        run_on(
            shared,
            config,
            cmd_rx,
            event_tx,
            bitrate,
            high_profile,
            video_codec,
            pacer_paused,
        ),
    )
}

/// Ask `peer` to end in order; the receiver confirms once its driver shut down.
fn shut_down(peer: &Peer) -> mpsc::Receiver<()> {
    let (tx, rx) = mpsc::channel();
    let _ = peer.cmd.send(DriverCmd::Shutdown(Some(tx)));
    rx
}

async fn tick(runtime: &MockRuntime) {
    runtime.sleep_until(runtime.now() + TICK).await;
}

/// Everything the script saw, the signaling relayed between the two transports.
#[derive(Default)]
struct Bridge {
    host_connected: bool,
    viewer_connected: bool,
    host_candidates: Vec<String>,
    video: Option<Bytes>,
    host_data: Vec<Bytes>,
    viewer_data: Vec<Bytes>,
    /// `(local, remote)` fingerprints each side reported on `Connected`.
    host_fingerprints: Option<(String, String)>,
    viewer_fingerprints: Option<(String, String)>,
    /// The host's connection events in order: `true` = Connected, `false` =
    /// Disconnected.
    host_log: Vec<bool>,
    /// Offers the host emitted (one per peer connection it built).
    host_offers: usize,
    /// The viewer's last answer, as relayed (replayed by the second-answer test).
    viewer_answer: Option<String>,
}

impl Bridge {
    fn pump(&mut self, host: &Peer, viewer: Option<&Peer>) {
        while let Ok(event) = host.events.try_recv() {
            match event {
                TransportEvent::LocalSignal(msg) => {
                    if let SignalMsg::Candidate(c) = &msg {
                        self.host_candidates.push(c.clone());
                    }
                    if let SignalMsg::Offer(_) = &msg {
                        self.host_offers += 1;
                    }
                    if let Some(viewer) = viewer {
                        let _ = viewer.cmd.send(DriverCmd::Signal(msg));
                    }
                }
                TransportEvent::Connected {
                    local_fingerprint,
                    remote_fingerprint,
                } => {
                    self.host_connected = true;
                    self.host_log.push(true);
                    self.host_fingerprints = Some((local_fingerprint, remote_fingerprint));
                }
                TransportEvent::Disconnected => {
                    self.host_connected = false;
                    self.host_log.push(false);
                }
                TransportEvent::Data(d) => self.host_data.push(d),
                _ => {}
            }
        }
        let Some(viewer) = viewer else {
            return;
        };
        while let Ok(event) = viewer.events.try_recv() {
            match event {
                TransportEvent::LocalSignal(msg) => {
                    if let SignalMsg::Answer(a) = &msg {
                        self.viewer_answer = Some(a.clone());
                    }
                    let _ = host.cmd.send(DriverCmd::Signal(msg));
                }
                TransportEvent::Connected {
                    local_fingerprint,
                    remote_fingerprint,
                } => {
                    self.viewer_connected = true;
                    self.viewer_fingerprints = Some((local_fingerprint, remote_fingerprint));
                }
                TransportEvent::Disconnected => self.viewer_connected = false,
                TransportEvent::Video { annexb, .. } => {
                    self.video.get_or_insert(annexb);
                }
                TransportEvent::Data(d) => self.viewer_data.push(d),
                _ => {}
            }
        }
    }

    fn connected(&self) -> bool {
        self.host_connected && self.viewer_connected
    }
}

/// An SPS, a PPS and an IDR slice larger than the MTU (so FU-A fragmentation and
/// reassembly run), as `tests/loopback.rs` sends.
fn synthetic_keyframe() -> Bytes {
    const START: [u8; 4] = [0x00, 0x00, 0x00, 0x01];
    let mut au = Vec::new();
    au.extend_from_slice(&START);
    au.extend_from_slice(&[0x67, 0x42, 0xe0, 0x1f, 0x8c, 0x8d, 0x40]);
    au.extend_from_slice(&START);
    au.extend_from_slice(&[0x68, 0xce, 0x3c, 0x80]);
    au.extend_from_slice(&START);
    au.push(0x65);
    au.extend(std::iter::repeat_n(0xAB, 3000));
    Bytes::from(au)
}

/// Waits (virtual time, at most `ticks` ticks) until `peer`'s shutdown confirms.
async fn confirmed(runtime: &MockRuntime, done: &mpsc::Receiver<()>, ticks: usize) -> bool {
    for _ in 0..ticks {
        if done.try_recv().is_ok() {
            return true;
        }
        tick(runtime).await;
    }
    false
}

/// The `tests/loopback.rs` session on the `PeerDriver` loop, in virtual time: a
/// host and a viewer connect over the mock network (10 ms each way), an H.264
/// keyframe crosses host → viewer through FU-A, the data channel carries a
/// message each way, and both end in order.
#[test]
fn host_and_viewer_carry_video_and_data_on_virtual_time() {
    let runtime = MockRuntime::new();
    runtime.net().set_links(
        HOST_IP,
        VIEWER_IP,
        LinkConfig::new().with_delay(Duration::from_millis(10)),
    );
    let (host, host_loop) = peer(
        &runtime,
        TransportRole::Host,
        SocketAddr::new(HOST_IP, 0),
        vec![],
    );
    let (viewer, viewer_loop) = peer(
        &runtime,
        TransportRole::Viewer,
        SocketAddr::new(VIEWER_IP, 0),
        vec![],
    );
    let script = async {
        let mut bridge = Bridge::default();
        // 1. Both reach Connected.
        for _ in 0..2_000 {
            bridge.pump(&host, Some(&viewer));
            if bridge.connected() {
                break;
            }
            tick(&runtime).await;
        }
        // 2. The host streams the keyframe with an advancing timestamp: the
        //    sample builder releases a sample once a later timestamp arrives.
        let frame = synthetic_keyframe();
        let mut ts_micros = 0;
        for _ in 0..200 {
            if bridge.video.is_some() || !bridge.connected() {
                break;
            }
            let _ = host.cmd.send(DriverCmd::Video {
                annexb: frame.clone(),
                is_keyframe: true,
                ts_micros,
            });
            ts_micros += 33_000;
            for _ in 0..7 {
                bridge.pump(&host, Some(&viewer));
                tick(&runtime).await;
            }
        }
        // 3. The data channel both ways, resent until it arrives (the viewer's
        //    side of the channel opens a little after ICE connects).
        for (from, word) in [(&viewer, "hello"), (&host, "world")] {
            for round in 0..400 {
                let arrived = |b: &Bridge| {
                    let got = if word == "hello" {
                        &b.host_data
                    } else {
                        &b.viewer_data
                    };
                    got.iter().any(|d| d.as_ref() == word.as_bytes())
                };
                if arrived(&bridge) || !bridge.connected() {
                    break;
                }
                if round % 30 == 0 {
                    let _ = from.cmd.send(DriverCmd::Data(Bytes::from(word)));
                }
                bridge.pump(&host, Some(&viewer));
                tick(&runtime).await;
            }
        }
        // 4. Both end in order.
        let host_done = shut_down(&host);
        let viewer_done = shut_down(&viewer);
        let ended = (
            confirmed(&runtime, &host_done, 1_000).await,
            confirmed(&runtime, &viewer_done, 1_000).await,
        );
        (bridge, ended)
    };
    let ((bridge, ended), host_result, viewer_result) =
        runtime.run(async { tokio::join!(script, host_loop, viewer_loop) });
    host_result.expect("host loop");
    viewer_result.expect("viewer loop");

    assert!(
        bridge.connected(),
        "both peers connect (host={}, viewer={})",
        bridge.host_connected,
        bridge.viewer_connected
    );
    let video = bridge
        .video
        .as_ref()
        .expect("the viewer reassembles an H.264 access unit");
    assert!(
        video.starts_with(&[0x00, 0x00, 0x00, 0x01]),
        "Annex-B start code: {:02x?}",
        &video[..video.len().min(8)]
    );
    assert!(
        video.windows(8).any(|w| w == [0xAB; 8]),
        "the IDR payload survives FU-A"
    );
    assert!(
        bridge.host_data.iter().any(|d| d.as_ref() == b"hello"),
        "viewer -> host data"
    );
    assert!(
        bridge.viewer_data.iter().any(|d| d.as_ref() == b"world"),
        "host -> viewer data"
    );
    assert_eq!(ended, (true, true), "both shut down and confirm");
}

/// `Connected` carries the DTLS fingerprints of the session: each side's remote
/// one is the SHA-256 of the certificate its DTLS handshake verified, and it
/// equals the other side's local one (what the engine wrote into its own
/// description) — so the access proofs bind to the real endpoints, not to
/// whatever the signaling path claimed (H3).
#[test]
fn connected_reports_the_dtls_fingerprints_of_both_certificates() {
    let runtime = MockRuntime::new();
    runtime.net().set_links(
        HOST_IP,
        VIEWER_IP,
        LinkConfig::new().with_delay(Duration::from_millis(10)),
    );
    let (host, host_loop) = peer(
        &runtime,
        TransportRole::Host,
        SocketAddr::new(HOST_IP, 0),
        vec![],
    );
    let (viewer, viewer_loop) = peer(
        &runtime,
        TransportRole::Viewer,
        SocketAddr::new(VIEWER_IP, 0),
        vec![],
    );
    let script = async {
        let mut bridge = Bridge::default();
        for _ in 0..2_000 {
            bridge.pump(&host, Some(&viewer));
            if bridge.connected() {
                break;
            }
            tick(&runtime).await;
        }
        let host_done = shut_down(&host);
        let viewer_done = shut_down(&viewer);
        confirmed(&runtime, &host_done, 1_000).await;
        confirmed(&runtime, &viewer_done, 1_000).await;
        bridge
    };
    let (bridge, host_result, viewer_result) =
        runtime.run(async { tokio::join!(script, host_loop, viewer_loop) });
    host_result.expect("host loop");
    viewer_result.expect("viewer loop");
    assert!(bridge.connected(), "both peers connect");
    let (host_local, host_remote) = bridge.host_fingerprints.expect("host fingerprints");
    let (viewer_local, viewer_remote) = bridge.viewer_fingerprints.expect("viewer fingerprints");
    for fp in [&host_local, &host_remote, &viewer_local, &viewer_remote] {
        assert!(
            fp.starts_with("SHA-256 ") && fp.len() == "SHA-256 ".len() + 95,
            "RFC 8122 SHA-256 form: {fp:?}"
        );
        assert_eq!(fp.as_str(), fp.to_ascii_uppercase(), "upper case: {fp:?}");
    }
    assert_eq!(
        host_remote, viewer_local,
        "the host's verified peer certificate is the viewer's own"
    );
    assert_eq!(
        viewer_remote, host_local,
        "the viewer's verified peer certificate is the host's own"
    );
    assert_ne!(
        host_local, viewer_local,
        "two certificates, two fingerprints"
    );
}

/// A message the app sends the moment it sees `Connected` — the viewer's
/// `Hello` — must arrive even though the data channel opens only after the
/// SCTP association that follows DTLS: the driver queues it and flushes on
/// `OnOpen` (it used to drop it, which left a fast-path viewer without an ack).
#[test]
fn data_sent_on_connected_is_delivered_once_the_channel_opens() {
    let runtime = MockRuntime::new();
    runtime.net().set_links(
        HOST_IP,
        VIEWER_IP,
        LinkConfig::new().with_delay(Duration::from_millis(10)),
    );
    let (host, host_loop) = peer(
        &runtime,
        TransportRole::Host,
        SocketAddr::new(HOST_IP, 0),
        vec![],
    );
    let (viewer, viewer_loop) = peer(
        &runtime,
        TransportRole::Viewer,
        SocketAddr::new(VIEWER_IP, 0),
        vec![],
    );
    let script = async {
        let mut bridge = Bridge::default();
        let mut sent = (false, false);
        for _ in 0..3_000 {
            bridge.pump(&host, Some(&viewer));
            // Send exactly once, immediately on each side's Connected.
            if bridge.viewer_connected && !sent.0 {
                sent.0 = true;
                let _ = viewer.cmd.send(DriverCmd::Data(Bytes::from("hello")));
            }
            if bridge.host_connected && !sent.1 {
                sent.1 = true;
                let _ = host.cmd.send(DriverCmd::Data(Bytes::from("ack")));
            }
            let got = bridge.host_data.iter().any(|d| d.as_ref() == b"hello")
                && bridge.viewer_data.iter().any(|d| d.as_ref() == b"ack");
            if got {
                break;
            }
            tick(&runtime).await;
        }
        let host_done = shut_down(&host);
        let viewer_done = shut_down(&viewer);
        confirmed(&runtime, &host_done, 1_000).await;
        confirmed(&runtime, &viewer_done, 1_000).await;
        bridge
    };
    let (bridge, host_result, viewer_result) =
        runtime.run(async { tokio::join!(script, host_loop, viewer_loop) });
    host_result.expect("host loop");
    viewer_result.expect("viewer loop");
    assert!(bridge.connected(), "both peers connect");
    assert!(
        bridge.host_data.iter().any(|d| d.as_ref() == b"hello"),
        "the viewer's message sent on Connected reaches the host"
    );
    assert!(
        bridge.viewer_data.iter().any(|d| d.as_ref() == b"ack"),
        "the host's message sent on Connected reaches the viewer"
    );
}

/// A second answer after negotiation makes the host rebuild its peer connection
/// (a re-announcing viewer). The session that was up is over at that moment, so
/// `Disconnected` is emitted before the rebuild — and before any later
/// `Connected` — so the app voids the old session's authorization and channel
/// binding (H3: without this, a proof the attacker queued on the old data channel
/// could be judged against a fingerprint from the injected answer).
#[test]
fn a_second_answer_after_negotiation_emits_disconnected_before_the_rebuild() {
    let runtime = MockRuntime::new();
    runtime.net().set_links(
        HOST_IP,
        VIEWER_IP,
        LinkConfig::new().with_delay(Duration::from_millis(10)),
    );
    let (host, host_loop) = peer(
        &runtime,
        TransportRole::Host,
        SocketAddr::new(HOST_IP, 0),
        vec![],
    );
    let (viewer, viewer_loop) = peer(
        &runtime,
        TransportRole::Viewer,
        SocketAddr::new(VIEWER_IP, 0),
        vec![],
    );
    let script = async {
        let mut bridge = Bridge::default();
        for _ in 0..2_000 {
            bridge.pump(&host, Some(&viewer));
            if bridge.connected() {
                break;
            }
            tick(&runtime).await;
        }
        let connected_once = bridge.connected();
        let offers_before = bridge.host_offers;
        let log_before = bridge.host_log.clone();
        // Replay the viewer's answer: the host's PC is stable, so this is the
        // "answer after negotiation" path that rebuilds with a fresh offer.
        let answer = bridge.viewer_answer.clone().expect("the viewer answered");
        let _ = host.cmd.send(DriverCmd::Signal(SignalMsg::Answer(answer)));
        for _ in 0..2_000 {
            bridge.pump(&host, Some(&viewer));
            // Stop once the pair is up again on the rebuilt connection.
            if bridge.host_offers > offers_before && bridge.host_log.len() >= 3 {
                break;
            }
            tick(&runtime).await;
        }
        let host_done = shut_down(&host);
        let viewer_done = shut_down(&viewer);
        confirmed(&runtime, &host_done, 1_000).await;
        confirmed(&runtime, &viewer_done, 1_000).await;
        (connected_once, offers_before, log_before, bridge)
    };
    let ((connected_once, offers_before, log_before, bridge), host_result, viewer_result) =
        runtime.run(async { tokio::join!(script, host_loop, viewer_loop) });
    host_result.expect("host loop");
    viewer_result.expect("viewer loop");
    assert!(connected_once, "the pair connects first");
    assert_eq!(log_before, vec![true], "one Connected before the replay");
    assert!(
        bridge.host_offers > offers_before,
        "the host rebuilt with a fresh offer after the second answer"
    );
    let log = &bridge.host_log;
    assert!(
        log.len() >= 2 && !log[1],
        "Disconnected follows the first Connected, before anything else: {log:?}"
    );
    // Whatever came after is a Connected of the rebuilt session, never a second
    // Connected without a Disconnected in between.
    for pair in log.windows(2) {
        assert_ne!(
            pair,
            [true, true],
            "no Connected without a Disconnected: {log:?}"
        );
    }
}

/// The negotiated DTLS version and key exchange group of `peer`'s transport, as
/// its stats report them.
async fn tls_params(runtime: &MockRuntime, peer: &Peer) -> (String, String) {
    let (tx, rx) = mpsc::channel();
    let _ = peer.cmd.send(DriverCmd::TlsParams(tx));
    for _ in 0..100 {
        if let Ok(params) = rx.try_recv() {
            return params;
        }
        tick(runtime).await;
    }
    (String::new(), String::new())
}

/// Host and native viewer negotiate DTLS 1.3 by default (rtci offers 1.2-1.3
/// and RMD sets no version) and key with the post-quantum hybrid
/// SecP384r1MLKEM1024 (RFC 10024), which `app_engine_policy` has the host offer
/// first as the DTLS client (`with_prefer_post_quantum_1024`). Without that
/// setting the pair would key with X25519MLKEM768, the engine's default first
/// group. The viewer here requires the hybrid (`require_post_quantum`, the native
/// viewer's default), as the app's does.
#[test]
fn host_and_viewer_negotiate_dtls_1_3() {
    let runtime = MockRuntime::new();
    runtime.net().set_links(
        HOST_IP,
        VIEWER_IP,
        LinkConfig::new().with_delay(Duration::from_millis(10)),
    );
    let (host, host_loop) = peer(
        &runtime,
        TransportRole::Host,
        SocketAddr::new(HOST_IP, 0),
        vec![],
    );
    let (viewer, viewer_loop) = peer(
        &runtime,
        TransportRole::Viewer,
        SocketAddr::new(VIEWER_IP, 0),
        vec![],
    );
    let script = async {
        let mut bridge = Bridge::default();
        for _ in 0..2_000 {
            bridge.pump(&host, Some(&viewer));
            if bridge.connected() {
                break;
            }
            tick(&runtime).await;
        }
        let params = (
            tls_params(&runtime, &host).await,
            tls_params(&runtime, &viewer).await,
        );
        let host_done = shut_down(&host);
        let viewer_done = shut_down(&viewer);
        confirmed(&runtime, &host_done, 1_000).await;
        confirmed(&runtime, &viewer_done, 1_000).await;
        (bridge.connected(), params)
    };
    let (
        (connected, ((host_version, host_group), (viewer_version, viewer_group))),
        host_result,
        viewer_result,
    ) = runtime.run(async { tokio::join!(script, host_loop, viewer_loop) });
    host_result.expect("host loop");
    viewer_result.expect("viewer loop");
    assert!(connected, "both peers connect");
    assert_eq!(host_version, "FEFC", "host negotiated DTLS 1.3");
    assert_eq!(viewer_version, "FEFC", "viewer negotiated DTLS 1.3");
    assert_eq!(
        host_group, "SecP384r1MLKEM1024",
        "host keyed with the ML-KEM-1024 hybrid"
    );
    assert_eq!(
        viewer_group, "SecP384r1MLKEM1024",
        "viewer keyed with the ML-KEM-1024 hybrid"
    );
}

/// A wildcard bind offers a host candidate on every interface's address, the
/// pinned port on each, and none on loopback (RFC 8445 section 5.1.1.1).
#[test]
fn a_wildcard_bind_offers_every_interface_but_loopback_on_the_pinned_port() {
    let runtime = MockRuntime::new();
    let tailnet = IpAddr::V4(Ipv4Addr::new(100, 64, 0, 7));
    runtime.net().set_interfaces(vec![
        LocalInterface::new("lo0", IpAddr::V4(Ipv4Addr::LOCALHOST)).with_prefix_len(8),
        LocalInterface::new("en0", HOST_IP).with_prefix_len(24),
        LocalInterface::new("utun3", tailnet).with_prefix_len(10),
    ]);
    runtime.net().set_preferred_source(HOST_IP);
    let (host, host_loop) = peer(
        &runtime,
        TransportRole::Host,
        "0.0.0.0:40000".parse().unwrap(),
        vec![],
    );
    let script = async {
        let mut bridge = Bridge::default();
        for _ in 0..200 {
            bridge.pump(&host, None);
            tick(&runtime).await;
        }
        let done = shut_down(&host);
        let ended = confirmed(&runtime, &done, 1_000).await;
        (bridge, ended)
    };
    let ((bridge, ended), host_result) = runtime.run(async { tokio::join!(script, host_loop) });
    host_result.expect("host loop");
    assert!(ended);
    let has = |needle: &str| bridge.host_candidates.iter().any(|c| c.contains(needle));
    assert!(
        has("10.0.0.1 40000 typ host"),
        "{:?}",
        bridge.host_candidates
    );
    assert!(
        has("100.64.0.7 40000 typ host"),
        "{:?}",
        bridge.host_candidates
    );
    assert!(!has("127.0.0.1"), "{:?}", bridge.host_candidates);
}

/// The engine allocates a relay on the configured TURN server through the
/// driver's socket and the host advertises it; a session rebuild releases that
/// session's allocation (Refresh with lifetime 0) and the new session allocates
/// its own; the transport's shutdown releases the last one and confirms only
/// after. (Replaces the removed `HostTurn` tests: RMD no longer keeps one
/// allocation across sessions or retries after a 437.)
#[test]
fn each_session_releases_its_turn_allocation_on_virtual_time() {
    let runtime = MockRuntime::new();
    let server = SocketAddr::new(TURN_IP, 3478);
    let counters = Arc::new(fake_turn::Counters::default());
    let socket = runtime.bind_udp(server).expect("bind the fake TURN server");
    let _server = runtime.spawn(Box::pin(fake_turn::serve(socket, counters.clone())));
    let (host, host_loop) = peer(
        &runtime,
        TransportRole::Host,
        SocketAddr::new(HOST_IP, 0),
        fake_turn::ice_servers(server),
    );
    let script = async {
        let mut bridge = Bridge::default();
        let relay = |b: &Bridge| b.host_candidates.iter().any(|c| c.contains("typ relay"));
        for _ in 0..2_000 {
            bridge.pump(&host, None);
            if relay(&bridge) {
                break;
            }
            tick(&runtime).await;
        }
        let first_relay = relay(&bridge);
        // A rebuild (what a viewer switch or network change asks for).
        let _ = host.cmd.send(DriverCmd::IceRestart);
        for _ in 0..2_000 {
            bridge.pump(&host, None);
            if counters.allocated() >= 2 && counters.released() >= 1 {
                break;
            }
            tick(&runtime).await;
        }
        let after_rebuild = (counters.allocated(), counters.released());
        let done = shut_down(&host);
        let ended = confirmed(&runtime, &done, 1_000).await;
        let released_at_confirm = counters.released();
        (
            bridge,
            first_relay,
            after_rebuild,
            ended,
            released_at_confirm,
        )
    };
    let ((bridge, first_relay, after_rebuild, ended, released_at_confirm), host_result) =
        runtime.run(async { tokio::join!(script, host_loop) });
    host_result.expect("host loop");
    assert!(first_relay, "relay candidate: {:?}", bridge.host_candidates);
    assert!(
        bridge.host_candidates.iter().any(|c| c.contains(&format!(
            "{} {}",
            fake_turn::RELAYED.ip(),
            fake_turn::RELAYED.port()
        ))),
        "the relayed address is advertised: {:?}",
        bridge.host_candidates
    );
    assert_eq!(
        after_rebuild,
        (2, 1),
        "the rebuild released the first allocation and made a new one"
    );
    assert!(ended, "the shutdown confirms");
    assert_eq!(
        released_at_confirm, 2,
        "the shutdown confirms only after the last allocation is released"
    );
}

/// [`crate::release_turn_allocations`] reaches a live transport through the
/// process registry, and returns once its driver has released its allocation on
/// the server (real sockets on loopback; the port of the earlier
/// `release_turn_allocations_releases_live_host`).
#[test]
fn release_turn_allocations_releases_live_host() {
    let server = fake_turn::StdTurn::spawn();
    let transport = crate::Transport::spawn(TransportConfig {
        role: TransportRole::Host,
        ice_servers: fake_turn::ice_servers(server.addr),
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        video_bitrate_bps: 1_000_000,
        video_codec: VideoCodec::H264,
        require_post_quantum: false,
    })
    .expect("spawn host transport");
    // The engine allocates once the offer is set; wait for it.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while server.counters.allocated() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(server.counters.allocated(), 1);

    crate::release_turn_allocations(Duration::from_millis(1500));
    assert_eq!(server.counters.released(), 1, "allocation released");
    drop(transport);
}

/// A minimal TURN server (UDP, long-term credential) standing in for coturn: it
/// answers an unsigned Allocate with a 401 nonce challenge, then serves signed
/// Allocate, Refresh (counting releases: LIFETIME 0) and the rest with success.
mod fake_turn {
    use super::*;
    use rtci::stun::attributes::{ATTR_MESSAGE_INTEGRITY, ATTR_NONCE, ATTR_REALM};
    use rtci::stun::error_code::{CODE_UNAUTHORIZED, ErrorCodeAttribute};
    use rtci::stun::fingerprint::FINGERPRINT;
    use rtci::stun::integrity::MessageIntegrity;
    use rtci::stun::message::{
        CLASS_ERROR_RESPONSE, CLASS_REQUEST, CLASS_SUCCESS_RESPONSE, Getter, METHOD_ALLOCATE,
        METHOD_REFRESH, Message, MessageClass, MessageType, Setter,
    };
    use rtci::stun::textattrs::{Nonce, Realm};
    use rtci::stun::xoraddr::XorMappedAddress;
    use rtci::turn::proto::lifetime::Lifetime;
    use rtci::turn::proto::relayaddr::RelayedAddress;
    use rtci_stream_driver::runtime::AsyncUdpSocket;
    use std::net::UdpSocket;
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    const USERNAME: &str = "user";
    const PASSWORD: &str = "pass";
    const REALM: &str = "rmd-test";
    /// The relayed address the fake hands out (TEST-NET-1; never routed).
    pub(super) const RELAYED: SocketAddr =
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 15)), 50000);

    #[derive(Default)]
    pub(super) struct Counters {
        allocated: AtomicUsize,
        released: AtomicUsize,
    }

    impl Counters {
        /// Signed Allocates granted so far.
        pub(super) fn allocated(&self) -> usize {
            self.allocated.load(Ordering::Relaxed)
        }
        /// Refreshes with LIFETIME 0 (releases) so far.
        pub(super) fn released(&self) -> usize {
            self.released.load(Ordering::Relaxed)
        }
    }

    /// ICE config pointing at a server at `addr` with its credential.
    pub(super) fn ice_servers(addr: SocketAddr) -> Vec<IceServer> {
        vec![IceServer {
            urls: vec![format!("turn:{addr}?transport=udp")],
            username: Some(USERNAME.to_owned()),
            credential: Some(PASSWORD.to_owned()),
        }]
    }

    /// The server's reply to one datagram from `from`, if any.
    fn answer(datagram: &[u8], from: SocketAddr, counters: &Counters) -> Option<Vec<u8>> {
        let mut req = Message::new();
        if req.write(datagram).is_err() || req.typ.class != CLASS_REQUEST {
            return None; // indications / ChannelData / junk
        }
        let provider = rtci::crypto::default_provider().expect("crypto provider");
        let key = MessageIntegrity::long_term_integrity_key(
            USERNAME.to_owned(),
            REALM.to_owned(),
            PASSWORD.to_owned(),
            provider.crypto(),
        )
        .expect("long-term key");
        let signed = req.contains(ATTR_MESSAGE_INTEGRITY);
        let (class, attrs, sign): (MessageClass, Vec<Box<dyn Setter>>, bool) =
            if req.typ.method == METHOD_ALLOCATE && !signed {
                (
                    CLASS_ERROR_RESPONSE,
                    vec![
                        Box::new(ErrorCodeAttribute {
                            code: CODE_UNAUTHORIZED,
                            reason: b"test".to_vec(),
                        }),
                        Box::new(Nonce::new(ATTR_NONCE, "nonce".to_owned())),
                        Box::new(Realm::new(ATTR_REALM, REALM.to_owned())),
                    ],
                    false,
                )
            } else if req.typ.method == METHOD_ALLOCATE {
                counters.allocated.fetch_add(1, Ordering::Relaxed);
                (
                    CLASS_SUCCESS_RESPONSE,
                    vec![
                        Box::new(RelayedAddress {
                            ip: RELAYED.ip(),
                            port: RELAYED.port(),
                        }),
                        Box::new(XorMappedAddress {
                            ip: from.ip(),
                            port: from.port(),
                        }),
                        Box::new(Lifetime(Duration::from_secs(600))),
                    ],
                    true,
                )
            } else if req.typ.method == METHOD_REFRESH {
                let mut lifetime = Lifetime::default();
                let _ = lifetime.get_from(&req);
                if lifetime.0.is_zero() {
                    counters.released.fetch_add(1, Ordering::Relaxed);
                }
                (CLASS_SUCCESS_RESPONSE, vec![Box::new(lifetime)], true)
            } else {
                (CLASS_SUCCESS_RESPONSE, vec![], true) // CreatePermission etc.
            };
        let mut setters: Vec<Box<dyn Setter + '_>> = vec![
            Box::new(req.transaction_id),
            Box::new(MessageType::new(req.typ.method, class)),
        ];
        setters.extend(attrs);
        if sign {
            setters.push(Box::new(MessageIntegrity::new_raw_integrity_with_provider(
                key,
                provider.crypto(),
            )));
        }
        setters.push(Box::new(FINGERPRINT));
        let mut reply = Message::new();
        reply.build(&setters).ok()?;
        Some(reply.raw)
    }

    /// The server on a runtime's socket (the mock network's), until the socket
    /// fails.
    pub(super) async fn serve(socket: Arc<dyn AsyncUdpSocket>, counters: Arc<Counters>) {
        let mut buf = vec![0u8; 2048];
        while let Ok((n, from)) = socket.recv_from(&mut buf).await {
            if let Some(reply) = answer(&buf[..n], from, &counters) {
                let _ = socket.send_to(&reply, from).await;
            }
        }
    }

    /// The server on a real loopback UDP socket, on a thread of its own.
    pub(super) struct StdTurn {
        pub(super) addr: SocketAddr,
        pub(super) counters: Arc<Counters>,
        stop: Arc<AtomicBool>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    impl StdTurn {
        pub(super) fn spawn() -> Self {
            let socket = UdpSocket::bind("127.0.0.1:0").expect("bind fake TURN");
            socket
                .set_read_timeout(Some(Duration::from_millis(20)))
                .expect("read timeout");
            let addr = socket.local_addr().expect("fake TURN addr");
            let counters = Arc::new(Counters::default());
            let stop = Arc::new(AtomicBool::new(false));
            let (c, st) = (counters.clone(), stop.clone());
            let thread = std::thread::spawn(move || {
                let mut buf = vec![0u8; 2048];
                while !st.load(Ordering::Relaxed) {
                    let Ok((n, from)) = socket.recv_from(&mut buf) else {
                        continue;
                    };
                    if let Some(reply) = answer(&buf[..n], from, &c) {
                        let _ = socket.send_to(&reply, from);
                    }
                }
            });
            Self {
                addr,
                counters,
                stop,
                thread: Some(thread),
            }
        }
    }

    impl Drop for StdTurn {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }
}

/// Advancing the packetizer with `skip_samples` BEFORE `packetize(..., 0)` puts
/// an idle-screen gap on the waking frame itself, NOT shifted onto the next
/// frame (which previously created a +5 s synthetic jitter spike on every wake).
#[test]
fn rtp_timestamp_advances_before_packetize_without_shift_or_drift() {
    let now = Instant::now();
    let mut packetizer: Box<dyn Packetizer> = Box::new(new_packetizer(
        now,
        RTP_OUTBOUND_MTU,
        H264_HIGH_PAYLOAD_TYPE,
        0x1234_5678,
        Box::new(rtci::rtp::codec::h264::H264Payloader::default()),
        Box::new(rtci::rtp::sequence::new_random_sequencer()),
        VIDEO_CLOCK_RATE,
    ));
    let nal = Bytes::from_static(&[0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84]);
    let mut base = None;
    let mut offset = 0u64;

    let mut send_at = |ts_micros: u64| -> u32 {
        let delta = advance_rtp_samples(&mut base, &mut offset, ts_micros);
        if delta > 0 {
            packetizer.skip_samples(delta);
        }
        let pkts = packetizer.packetize(now, &nal, 0).expect("packetize");
        assert!(!pkts.is_empty());
        pkts[0].header.timestamp
    };

    // Frame 0 at t = 1.000 s.
    let ts0 = send_at(1_000_000);
    // 5-second static screen pause -> Frame 1 at t = 6.000 s gets +450_000 immediately.
    let ts1 = send_at(6_000_000);
    assert_eq!(ts1.wrapping_sub(ts0), 450_000);
    // Frame 2 arrives 33.333 ms later -> exact 3000-tick delta (NOT 450_000!).
    let ts2 = send_at(6_033_333);
    assert_eq!(ts2.wrapping_sub(ts1), 2_999);
    // Out-of-order / backward timestamp never rewinds the RTP clock.
    let ts_back = send_at(5_500_000);
    assert_eq!(ts_back, ts2);
    // Zero cumulative rounding drift across 600 frames (10.000 s at 60 fps).
    let mut ts_last = ts2;
    for i in 1..=600u64 {
        let t = 6_033_333 + (i * 1_000_000) / 60;
        ts_last = send_at(t);
    }
    assert_eq!(ts_last.wrapping_sub(ts2), 900_000);
}

#[test]
fn host_flight_recorder_exports_scrubbed_webrtc_internals_json() {
    let config = TransportConfig {
        role: TransportRole::Host,
        ice_servers: vec![],
        bind_addr: "127.0.0.1:0".parse().unwrap(),
        video_bitrate_bps: 4_000_000,
        video_codec: VideoCodec::H264,
        require_post_quantum: false,
    };
    let bitrate = Arc::new(AtomicU32::new(config.video_bitrate_bps));
    let high_profile = Arc::new(AtomicBool::new(true));
    let video_codec = Arc::new(AtomicU8::new(config.video_codec.to_u8()));
    let pacer_paused = Arc::new(AtomicBool::new(false));
    let now = Instant::now();
    let (mut pc, mut state) = host_session(
        &config,
        &bitrate,
        &high_profile,
        &video_codec,
        &pacer_paused,
        now,
    )
    .unwrap();

    // Create + apply local offer (verifies COLOR_SPACE_URI extmap is advertised too).
    let offer = pc.create_offer(None).unwrap();
    assert!(
        offer.sdp.contains(COLOR_SPACE_URI),
        "host offer should advertise color-space RTP header extension:\n{}",
        offer.sdp
    );
    pc.set_local_description(now, offer.clone()).unwrap();
    state
        .flight_recorder
        .record_api_call(0, ApiCallKind::CreateOffer);
    state
        .flight_recorder
        .record_api_call(100, ApiCallKind::SetLocalDescription(offer.sdp));
    state
        .flight_recorder
        .record_bwe_sample(500_000, 3_200_000, 8_000, 0, 0);
    state.hdr_color_space = true;

    let raw = state.export_diagnostics_json(&mut pc, now + Duration::from_millis(600));
    let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid diagnostics JSON");
    assert_eq!(parsed["schema"], "rtci-access-host-diagnostics-v1");
    assert_eq!(parsed["scrubbed"], true);
    assert_eq!(parsed["flight_recorder"]["scrubbed"], true);
    assert!(
        parsed["flight_recorder"]["records"].as_u64().unwrap_or(0) >= 3,
        "expected session header + API calls + BWE sample in flight recorder: {parsed}"
    );
    assert_eq!(parsed["negotiated"]["hdr10_color_space"], true);
    assert!(
        parsed["webrtc_internals"]["PeerConnections"]["1-1"].is_object(),
        "expected Chrome webrtc-internals PeerConnections['1-1']: {parsed}"
    );
    assert!(
        parsed["webrtc_internals"]["PeerConnections"]["1-1"]["updateLog"].is_array(),
        "expected Chrome webrtc-internals updateLog array"
    );
    assert!(
        parsed["webrtc_internals"]["PeerConnections"]["1-1"]["stats"].is_object(),
        "expected Chrome webrtc-internals stats map"
    );
}
