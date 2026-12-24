//! Zero-account Direct LAN / Tailscale mode (`rtci-accessd direct`).
//!
//! Spawns a lightweight in-process HTTP + WebSocket signaling server bound to
//! local interfaces, serves a self-contained browser WebRTC viewer (or `--web-dir`),
//! prints direct LAN & Tailscale URLs plus a scannable Unicode QR code, and runs
//! the standard `rtci` WebRTC host with `ice_servers: []` (direct LAN/Tailscale,
//! `< 2 ms` RTT, `playout-delay = 0/0` ms, hardware HEVC up to 120 fps, Match Screen).

use anyhow::Context;
use futures::{SinkExt, StreamExt};
use rmd_session::{HostConfig, Signaling, run_host};
use rmd_transport::SignalMsg;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

const DIRECT_VIEWER_HTML: &str = include_str!("direct_viewer.html");

/// Options for `rtci-accessd direct`.
#[derive(Clone, Debug)]
pub struct DirectOptions {
    pub bind: IpAddr,
    pub port: u16,
    pub password: Option<String>,
    pub web_dir: Option<PathBuf>,
    pub video_codec: rmd_session::codec::VideoCodec,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub display_index: usize,
}

/// In-process signaling adapter connecting `run_host` to the direct WebSocket handler.
struct DirectSignaling {
    from_peer_rx: mpsc::Receiver<SignalMsg>,
    to_peer_tx: broadcast::Sender<String>,
    /// Current offer + gathered ICE candidates for the active PC, replayed to
    /// a newly connected WebSocket viewer so candidates gathered before the
    /// viewer opened the page are never lost.
    buffered_session: Arc<Mutex<Vec<String>>>,
    peer_switched: Arc<AtomicBool>,
}

impl Signaling for DirectSignaling {
    fn send(&self, msg: &SignalMsg) -> anyhow::Result<()> {
        let json = serde_json::to_string(msg)?;
        {
            let mut buf = self.buffered_session.lock().unwrap();
            if matches!(msg, SignalMsg::Offer(_)) {
                buf.clear();
            }
            buf.push(json.clone());
        }
        let _ = self.to_peer_tx.send(json);
        Ok(())
    }

    fn try_recv(&self) -> Option<SignalMsg> {
        self.from_peer_rx.try_recv().ok()
    }

    fn take_peer_switched(&self) -> bool {
        self.peer_switched.swap(false, Ordering::Relaxed)
    }
}

/// Run `rtci-accessd direct`.
pub fn run(opts: DirectOptions) -> anyhow::Result<()> {
    let mut tok_bytes = [0u8; 8];
    getrandom::getrandom(&mut tok_bytes).context("generate direct session token")?;
    let token = hex::encode(tok_bytes);

    let (from_peer_tx, from_peer_rx) = mpsc::channel::<SignalMsg>();
    let (to_peer_tx, _) = broadcast::channel::<String>(64);
    let buffered_session: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let peer_switched = Arc::new(AtomicBool::new(false));
    let ws_seen = Arc::new(AtomicBool::new(false));

    let bind_addr = SocketAddr::new(opts.bind, opts.port);
    let server_token = token.clone();
    let server_to_peer = to_peer_tx.clone();
    let server_buffered = buffered_session.clone();
    let server_peer_switched = peer_switched.clone();
    let server_ws_seen = ws_seen.clone();
    let web_dir = opts.web_dir.clone();

    let (bound_tx, bound_rx) = mpsc::channel::<anyhow::Result<SocketAddr>>();
    std::thread::Builder::new()
        .name("rmd-direct-http".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = bound_tx.send(Err(e.into()));
                    return;
                }
            };
            rt.block_on(async move {
                let listener = match TcpListener::bind(bind_addr).await {
                    Ok(l) => l,
                    Err(e) => {
                        let _ = bound_tx.send(Err(e.into()));
                        return;
                    }
                };
                let local = listener.local_addr().unwrap_or(bind_addr);
                let _ = bound_tx.send(Ok(local));
                loop {
                    let Ok((stream, _addr)) = listener.accept().await else {
                        continue;
                    };
                    let token = server_token.clone();
                    let from_peer_tx = from_peer_tx.clone();
                    let to_peer_tx = server_to_peer.clone();
                    let buffered = server_buffered.clone();
                    let peer_switched = server_peer_switched.clone();
                    let ws_seen = server_ws_seen.clone();
                    let web_dir = web_dir.clone();
                    tokio::spawn(async move {
                        if let Err(e) = handle_connection(
                            stream,
                            &token,
                            web_dir.as_deref(),
                            from_peer_tx,
                            to_peer_tx,
                            buffered,
                            peer_switched,
                            ws_seen,
                        )
                        .await
                        {
                            tracing::debug!(error = %e, "direct HTTP/WS connection ended");
                        }
                    });
                }
            });
        })
        .context("spawn direct signaling thread")?;

    let bound = bound_rx
        .recv()
        .context("wait for direct listener")?
        .context("bind direct HTTP/WS listener")?;

    let addrs = discover_local_ipv4s();
    let primary_ip = addrs.tailscale.or(addrs.lan).unwrap_or(Ipv4Addr::LOCALHOST);
    let primary_url = format!("http://{primary_ip}:{}/?t={token}", bound.port());

    println!("\nRTCI Access — Direct LAN / Tailscale Mode (zero account, zero relay)");
    println!(
        "  Codec:     {} (auto H.264 fallback) · playout-delay 0/0 ms",
        opts.video_codec.as_str()
    );
    println!(
        "  Target:    {}x{} @ {} fps ({:.1} Mbps cap)",
        opts.width,
        opts.height,
        opts.fps,
        f64::from(opts.bitrate_bps) / 1_000_000.0
    );
    if let Some(ts) = addrs.tailscale {
        println!("  Tailscale: http://{ts}:{}/?t={token}", bound.port());
    }
    if let Some(lan) = addrs.lan {
        println!("  LAN:       http://{lan}:{}/?t={token}", bound.port());
    }
    println!("  Local:     http://127.0.0.1:{}/?t={token}", bound.port());
    if let Some(qr) = render_qr_half_blocks(&primary_url) {
        println!("\n{qr}");
    }
    println!("Scan the QR code or open a URL above in any browser. Press Ctrl-C to stop.\n");

    let device_name = std::env::var("RMD_NAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .unwrap_or_else(|_| "rtci-direct-host".to_string());

    let transport_bind = if opts.bind.is_loopback() {
        format!("{}:0", opts.bind)
    } else {
        "0.0.0.0:0".to_string()
    };

    let cfg = HostConfig {
        display_index: opts.display_index,
        width: opts.width,
        height: opts.height,
        fps: opts.fps,
        bitrate_bps: opts.bitrate_bps,
        device_name,
        ice_servers: Vec::new(),
        bind_addr: transport_bind,
        enable_audio: std::env::var("RMD_AUDIO").is_ok(),
        video_codec: opts.video_codec,
        require_authorization: false,
        authorized_device_ids: Vec::new(),
        identity: None,
        connect_password: opts.password,
        screencast_restore_token: None,
        capture_source: rtci_capture::CaptureSource::Monitor,
    };

    let signaling = DirectSignaling {
        from_peer_rx,
        to_peer_tx,
        buffered_session,
        peer_switched,
    };
    run_host(cfg, Box::new(signaling))
}

#[allow(clippy::too_many_arguments)]
async fn handle_connection(
    mut stream: TcpStream,
    expected_token: &str,
    web_dir: Option<&std::path::Path>,
    from_peer_tx: mpsc::Sender<SignalMsg>,
    to_peer_tx: broadcast::Sender<String>,
    buffered_session: Arc<Mutex<Vec<String>>>,
    peer_switched: Arc<AtomicBool>,
    ws_seen: Arc<AtomicBool>,
) -> anyhow::Result<()> {
    let mut peek_buf = [0u8; 4096];
    let n = stream.peek(&mut peek_buf).await?;
    if n == 0 {
        return Ok(());
    }
    let head = String::from_utf8_lossy(&peek_buf[..n]);
    let first_line = head.lines().next().unwrap_or("");
    let is_ws = head.lines().any(|l| {
        l.to_ascii_lowercase().starts_with("upgrade:")
            && l.to_ascii_lowercase().contains("websocket")
    });

    if is_ws {
        let expected = expected_token.to_owned();
        let ws =
            tokio_tungstenite::accept_hdr_async(stream, move |req: &Request, resp: Response| {
                let query = req.uri().query().unwrap_or("");
                let provided = extract_query_param(query, "t").unwrap_or_default();
                if ct_eq(expected.as_bytes(), provided.as_bytes()) {
                    Ok(resp)
                } else {
                    let mut err = ErrorResponse::new(Some("unauthorized".into()));
                    *err.status_mut() =
                        tokio_tungstenite::tungstenite::http::StatusCode::UNAUTHORIZED;
                    Err(err)
                }
            })
            .await?;

        let is_reconnect = ws_seen.swap(true, Ordering::Relaxed);
        let mut rx = to_peer_tx.subscribe();
        let (mut ws_tx, mut ws_rx) = ws.split();

        if is_reconnect {
            peer_switched.store(true, Ordering::Relaxed);
        } else {
            let initial_msgs = buffered_session.lock().unwrap().clone();
            for msg in initial_msgs {
                let _ = ws_tx.send(Message::Text(msg.into())).await;
            }
        }

        loop {
            tokio::select! {
                outbound = rx.recv() => {
                    match outbound {
                        Ok(json) => {
                            if ws_tx.send(Message::Text(json.into())).await.is_err() {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                inbound = ws_rx.next() => {
                    match inbound {
                        Some(Ok(Message::Text(txt))) => {
                            if let Ok(msg) = serde_json::from_str::<SignalMsg>(&txt) {
                                let _ = from_peer_tx.send(msg);
                            }
                        }
                        Some(Ok(Message::Close(_))) | None => break,
                        Some(Err(_)) => break,
                        _ => {}
                    }
                }
            }
        }
        return Ok(());
    }

    // Consume the HTTP request headers.
    let mut req_buf = vec![0u8; n];
    let _ = stream.read(&mut req_buf).await?;
    let path_and_query = first_line.split_whitespace().nth(1).unwrap_or("/");
    let path = path_and_query.split('?').next().unwrap_or("/");

    if path == "/health" {
        write_http(&mut stream, "200 OK", "application/json", b"{\"ok\":true}").await?;
        return Ok(());
    }

    if let Some(dir) = web_dir {
        let rel = path.trim_start_matches('/');
        let rel = if rel.is_empty() { "index.html" } else { rel };
        if !rel.contains("..") {
            let full = dir.join(rel);
            if let Ok(bytes) = std::fs::read(&full) {
                let mime = mime_for_path(rel);
                write_http(&mut stream, "200 OK", mime, &bytes).await?;
                return Ok(());
            }
        }
    }

    if path == "/" || path == "/index.html" {
        write_http(
            &mut stream,
            "200 OK",
            "text/html; charset=utf-8",
            DIRECT_VIEWER_HTML.as_bytes(),
        )
        .await?;
    } else {
        write_http(&mut stream, "404 Not Found", "text/plain", b"not found").await?;
    }
    Ok(())
}

async fn write_http(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
) -> anyhow::Result<()> {
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(hdr.as_bytes()).await?;
    stream.write_all(body).await?;
    stream.flush().await?;
    Ok(())
}

fn mime_for_path(path: &str) -> &'static str {
    if path.ends_with(".html") {
        "text/html; charset=utf-8"
    } else if path.ends_with(".js") {
        "application/javascript; charset=utf-8"
    } else if path.ends_with(".wasm") {
        "application/wasm"
    } else if path.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if path.ends_with(".png") {
        "image/png"
    } else if path.ends_with(".webmanifest") || path.ends_with(".json") {
        "application/json"
    } else {
        "application/octet-stream"
    }
}

fn extract_query_param<'a>(query: &'a str, key: &str) -> Option<&'a str> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then_some(v)
    })
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, Default)]
struct DiscoveredAddrs {
    lan: Option<Ipv4Addr>,
    tailscale: Option<Ipv4Addr>,
}

/// Detect the primary LAN IPv4 and any Tailscale (`100.64.0.0/10`) IPv4.
fn discover_local_ipv4s() -> DiscoveredAddrs {
    let mut out = DiscoveredAddrs::default();
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0")
        && sock.connect("1.1.1.1:80").is_ok()
        && let Ok(SocketAddr::V4(v4)) = sock.local_addr()
        && !v4.ip().is_loopback()
    {
        if is_tailscale_ipv4(*v4.ip()) {
            out.tailscale = Some(*v4.ip());
        } else {
            out.lan = Some(*v4.ip());
        }
    }
    #[cfg(unix)]
    {
        for ip in unix_ipv4_interfaces() {
            if ip.is_loopback() || ip.is_link_local() {
                continue;
            }
            if is_tailscale_ipv4(ip) {
                if out.tailscale.is_none() {
                    out.tailscale = Some(ip);
                }
            } else if out.lan.is_none() {
                out.lan = Some(ip);
            }
        }
    }
    out
}

fn is_tailscale_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

#[cfg(unix)]
fn unix_ipv4_interfaces() -> Vec<Ipv4Addr> {
    let mut ips = Vec::new();
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs allocates a linked list freed below by freeifaddrs.
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 {
        return ips;
    }
    let mut cur = ifap;
    while !cur.is_null() {
        // SAFETY: cur is non-null from getifaddrs list.
        let ifa = unsafe { &*cur };
        if !ifa.ifa_addr.is_null() {
            // SAFETY: check sa_family before casting to sockaddr_in.
            let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
            if family == libc::AF_INET {
                // SAFETY: family == AF_INET guarantees sockaddr_in layout.
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                ips.push(Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)));
            }
        }
        cur = ifa.ifa_next;
    }
    // SAFETY: ifap was returned by getifaddrs.
    unsafe { libc::freeifaddrs(ifap) };
    ips
}

// --- Zero-dependency ISO 18004 QR Code encoder (Byte mode, ECC Level L, V3..V5) ---

struct QrVersionSpec {
    size: usize,
    data_cw: usize,
    ecc_cw: usize,
    align: usize,
}

const QR_VERSIONS: [QrVersionSpec; 3] = [
    QrVersionSpec {
        size: 29,
        data_cw: 55,
        ecc_cw: 15,
        align: 22,
    },
    QrVersionSpec {
        size: 33,
        data_cw: 80,
        ecc_cw: 20,
        align: 26,
    },
    QrVersionSpec {
        size: 37,
        data_cw: 108,
        ecc_cw: 26,
        align: 30,
    },
];

/// Render `text` as a scannable QR code using Unicode half-block characters
/// (`▀`, `▄`, `█`, ` `). Returns `None` if `text` exceeds Version 5-L (106 bytes).
pub fn render_qr_half_blocks(text: &str) -> Option<String> {
    let grid = encode_qr_matrix(text.as_bytes())?;
    let n = grid.len();
    let q = 2usize; // quiet zone
    let total = n + q * 2;
    let at = |r: usize, c: usize| -> bool {
        if r < q || c < q || r >= n + q || c >= n + q {
            false
        } else {
            grid[r - q][c - q]
        }
    };
    let mut out = String::new();
    let mut r = 0;
    while r < total {
        out.push_str("  ");
        for c in 0..total {
            let top = at(r, c);
            let bot = if r + 1 < total { at(r + 1, c) } else { false };
            // Invert for dark terminals (white quiet zone, dark modules).
            let ch = match (!top, !bot) {
                (true, true) => '█',
                (true, false) => '▀',
                (false, true) => '▄',
                (false, false) => ' ',
            };
            out.push(ch);
        }
        out.push('\n');
        r += 2;
    }
    Some(out)
}

fn encode_qr_matrix(data: &[u8]) -> Option<Vec<Vec<bool>>> {
    let spec = QR_VERSIONS.iter().find(|v| data.len() + 2 <= v.data_cw)?;
    let mut bits = Vec::with_capacity(spec.data_cw * 8);
    // Byte mode indicator (0100) + 8-bit character count.
    push_bits(&mut bits, 0b0100, 4);
    push_bits(&mut bits, data.len() as u32, 8);
    for &b in data {
        push_bits(&mut bits, u32::from(b), 8);
    }
    // Terminator (up to 4 zero bits) + byte alignment.
    let cap_bits = spec.data_cw * 8;
    let term = (cap_bits - bits.len()).min(4);
    push_bits(&mut bits, 0, term);
    while bits.len() % 8 != 0 {
        bits.push(false);
    }
    let mut cw = Vec::with_capacity(spec.data_cw + spec.ecc_cw);
    for chunk in bits.chunks_exact(8) {
        let mut b = 0u8;
        for &bit in chunk {
            b = (b << 1) | u8::from(bit);
        }
        cw.push(b);
    }
    let mut pad_toggle = false;
    while cw.len() < spec.data_cw {
        cw.push(if pad_toggle { 0x11 } else { 0xEC });
        pad_toggle = !pad_toggle;
    }
    let ecc = rs_compute(&cw, spec.ecc_cw);
    cw.extend_from_slice(&ecc);

    let n = spec.size;
    let mut modules = vec![vec![false; n]; n];
    let mut is_fn = vec![vec![false; n]; n];

    // Finder patterns + separators.
    draw_finder(&mut modules, &mut is_fn, 0, 0);
    draw_finder(&mut modules, &mut is_fn, 0, n - 7);
    draw_finder(&mut modules, &mut is_fn, n - 7, 0);
    // Alignment pattern (single 5x5 at (align, align) for V3..V5).
    draw_alignment(&mut modules, &mut is_fn, spec.align, spec.align);
    // Timing patterns.
    for i in 8..(n - 8) {
        let dark = i % 2 == 0;
        modules[6][i] = dark;
        is_fn[6][i] = true;
        modules[i][6] = dark;
        is_fn[i][6] = true;
    }
    // Dark module + reserve format areas.
    modules[n - 8][8] = true;
    is_fn[n - 8][8] = true;
    reserve_format_areas(&mut is_fn, n);

    // Place codeword bits in standard upward/downward zigzag, applying Mask 0 ((r + c) % 2 == 0).
    let mut bit_idx = 0usize;
    let total_bits = cw.len() * 8;
    let mut col = n as isize - 1;
    let mut upward = true;
    while col > 0 {
        if col == 6 {
            col -= 1;
        }
        for step in 0..n {
            let r = if upward { n - 1 - step } else { step };
            for dx in 0..2 {
                let c = (col - dx) as usize;
                if is_fn[r][c] {
                    continue;
                }
                let bit = if bit_idx < total_bits {
                    let byte = cw[bit_idx / 8];
                    ((byte >> (7 - (bit_idx % 8))) & 1) != 0
                } else {
                    false
                };
                bit_idx += 1;
                let mask = (r + c).is_multiple_of(2);
                modules[r][c] = bit ^ mask;
            }
        }
        col -= 2;
        upward = !upward;
    }

    // Format info for ECC Level L (01) + Mask 0 (000) = 0b01000 -> BCH + mask 0x5412 = 0x77C4.
    write_format_bits(&mut modules, n, 0x77C4);
    Some(modules)
}

fn push_bits(out: &mut Vec<bool>, val: u32, count: usize) {
    for i in (0..count).rev() {
        out.push(((val >> i) & 1) != 0);
    }
}

fn draw_finder(m: &mut [Vec<bool>], is_fn: &mut [Vec<bool>], top: usize, left: usize) {
    let n = m.len() as isize;
    for dr in -1..=7isize {
        for dc in -1..=7isize {
            let r = top as isize + dr;
            let c = left as isize + dc;
            if r < 0 || c < 0 || r >= n || c >= n {
                continue;
            }
            let dark = (0..=6).contains(&dr)
                && (0..=6).contains(&dc)
                && (dr == 0
                    || dr == 6
                    || dc == 0
                    || dc == 6
                    || ((2..=4).contains(&dr) && (2..=4).contains(&dc)));
            m[r as usize][c as usize] = dark;
            is_fn[r as usize][c as usize] = true;
        }
    }
}

fn draw_alignment(m: &mut [Vec<bool>], is_fn: &mut [Vec<bool>], cr: usize, cc: usize) {
    for dr in -2..=2isize {
        for dc in -2..=2isize {
            let r = (cr as isize + dr) as usize;
            let c = (cc as isize + dc) as usize;
            let dist = dr.abs().max(dc.abs());
            m[r][c] = dist != 1;
            is_fn[r][c] = true;
        }
    }
}

fn reserve_format_areas(is_fn: &mut [Vec<bool>], n: usize) {
    for row in is_fn.iter_mut().take(9) {
        row[8] = true;
    }
    for cell in is_fn[8].iter_mut().take(9) {
        *cell = true;
    }
    for row in is_fn.iter_mut().take(n).skip(n - 8) {
        row[8] = true;
    }
    for cell in is_fn[8].iter_mut().take(n).skip(n - 8) {
        *cell = true;
    }
}

fn write_format_bits(m: &mut [Vec<bool>], n: usize, fmt: u16) {
    let bit = |k: usize| ((fmt >> k) & 1) != 0;
    let coords1 = [
        (8, 0),
        (8, 1),
        (8, 2),
        (8, 3),
        (8, 4),
        (8, 5),
        (8, 7),
        (8, 8),
        (7, 8),
        (5, 8),
        (4, 8),
        (3, 8),
        (2, 8),
        (1, 8),
        (0, 8),
    ];
    for (idx, &(r, c)) in coords1.iter().enumerate() {
        m[r][c] = bit(14 - idx);
    }
    for i in 0..7 {
        m[n - 1 - i][8] = bit(14 - i);
    }
    for i in 0..8 {
        m[8][n - 8 + i] = bit(7 - i);
    }
}

fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut res = 0u8;
    for _ in 0..8 {
        if (b & 1) != 0 {
            res ^= a;
        }
        let hi = (a & 0x80) != 0;
        a <<= 1;
        if hi {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    res
}

fn rs_compute(data: &[u8], ecc_len: usize) -> Vec<u8> {
    let mut poly = vec![0u8; ecc_len];
    poly[ecc_len - 1] = 1;
    let mut root = 1u8;
    for _ in 0..ecc_len {
        for j in 0..ecc_len {
            poly[j] = gf_mul(poly[j], root);
            if j + 1 < ecc_len {
                poly[j] ^= poly[j + 1];
            }
        }
        root = gf_mul(root, 0x02);
    }
    let mut rem = vec![0u8; ecc_len];
    for &b in data {
        let factor = b ^ rem[0];
        rem.rotate_left(1);
        rem[ecc_len - 1] = 0;
        for j in 0..ecc_len {
            rem[j] ^= gf_mul(poly[j], factor);
        }
    }
    rem
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qr_encoder_generates_valid_finder_and_half_blocks() {
        let url = "http://100.64.12.34:7443/?t=0123456789abcdef";
        let grid = encode_qr_matrix(url.as_bytes()).expect("v3 qr matrix");
        assert_eq!(grid.len(), 29);
        // Top-left finder corners are dark; center 3x3 is dark.
        assert!(grid[0][0] && grid[0][6] && grid[6][0] && grid[3][3]);
        assert!(!grid[1][1]);
        // Dark module at (size - 8, 8).
        assert!(grid[29 - 8][8]);
        let rendered = render_qr_half_blocks(url).expect("rendered qr");
        assert!(rendered.contains('█'));
    }

    #[test]
    fn tailscale_cgnat_range_detection() {
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailscale_ipv4(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(192, 168, 1, 10)));
        assert!(!is_tailscale_ipv4(Ipv4Addr::new(100, 63, 255, 255)));
    }
}
