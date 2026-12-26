# Changelog

All notable changes to RTCI Access (formerly ReachMyDevice). Format loosely follows Keep a Changelog.

## [Unreleased]

## [0.14.0] - 2026-12-26

### Added
- **Sharp Text (`4:4:4` `I444`) & `10-bit HDR10` (`P010`) video modes** (protocol MINOR 13):
  added `ChromaMode` (`CHROMA_MODE_YUV420` / `CHROMA_MODE_YUV444`) and `hdr10` toggles to
  `SetQuality` and the web viewer settings drawer, negotiating full-chroma `4:4:4` encoding for
  razor-sharp IDE/terminal text and `10-bit HDR10` (HEVC Main10 / Main44410 + BT.2020 PQ
  metadata) with automatic fallback to `4:2:0` / 8-bit SDR when unsupported by the active
  hardware encoder or browser (#72).
- **1-click scrubbed `FlightRecorder` Download Diagnostics Bundle** (protocol MINOR 13): added
  `RequestDiagnostics` / `DiagnosticsChunk` (`<= 16 KiB` chunked control-channel export) and a
  web-viewer **Download Diagnostics** button that combines host-side `rtci` `FlightRecorder`
  telemetry with scrubbed `chrome://webrtc-internals` JSON (falling back cleanly to browser-only
  diagnostics on older hosts) (#72).

### Changed
- **Upgraded `rtci` workspace crates to `1.5.1`**: bumped `rtci`, `rtci-dtls`, `rtci-stream-driver`,
  `rtci-capture`, `rtci-audio`, and `rtci-video` across the root workspace, `fuzz/`, and
  `apps/web-viewer/` lockfiles to `1.5.1` (#72).

### Fixed
- **Windows host build with `rtci-capture 1.5.1`**: gated `rtci-capture`'s `screen` feature to
  Unix targets so Windows continues using native DXGI Desktop Duplication / GDI `win_capture`
  cleanly (#72).

## [0.13.0] - 2026-12-24

### Added
- **Linux Hyprland/Sway virtual displays**: headless virtual output management (`hyprctl` /
  `swaymsg`) integrated with `MatchDisplay` and `rtci-accessd display list|add` alongside macOS
  `CGVirtualDisplay` (#67).
- **1-click web-viewer audio toggle & 60 Hz Web Gamepad API forwarding** (protocol MINOR 12):
  browser viewer toolbar audio mute/unmute control and 60 Hz `GamepadState` input forwarding
  over the control DataChannel (#67).
- **Upstream multi-node `TurnPool` in `rmd-rendezvous`**: thread-safe (`RwLock`) TURN edge
  registry with `RMD_TURN_NODES` JSON/CSV static seeding, dynamic heartbeat registration and
  automatic stale-node eviction, region-aware weighted least-loaded selection with fair
  round-robin tie-breaking, `turns:` TLS emission, and seamless fallback to single-TURN
  `AppState` config (#68).
- **Native PowerShell Windows release script (`deploy/release/build-windows.ps1`)**: produces
  `rmd-<ver>-windows-<arch>.zip`, raw `rtci-accessd`/`rmdd` executables, `install.ps1`,
  `SHA256SUMS-windows-<arch>`, and detached `.minisig` signatures matching `install.ps1` and
  `common.sh` (#68).

### Changed
- **Upgraded `rtci` workspace crates to `1.4.0`**: pulls in cross-platform HEVC 10-bit HDR and
  AV1 hardware encoder parity (VideoToolbox, NVENC, VA-API, Media Foundation) and multi-shard
  Room SFU scaling.
- **Post-rename release packaging scripts**: updated `deploy/release/build-{macos,linux}.sh`,
  `deploy/release/check-release.sh`, `deploy/release/notarize-published.sh`, and
  `deploy/install-host.sh` to ship primary `rtci-accessd` / `rtci-access` /
  `rtci-access-rendezvous` binaries with `rmdd` / `rmd` compatibility symlinks (#68).
- **Self-hosted Fleet CI**: routed GitHub Actions workflows through self-hosted Fleet
  `pick-runners` (#67).

### Fixed
- **Web viewer connected-screen toolbar buttons**: fixed a JavaScript Temporal Dead Zone
  (`ReferenceError: Cannot access 'qual' before initialization`) in `apps/web-viewer/index.html`
  that prevented `#match-display`, `#audio-toggle`, `#kbd-toggle`, `#settings`, and `#disconnect`
  from functioning in session mode (#70).

## [0.12.0] - 2026-12-24

### Added
- **RTT-adaptive `playout-delay` RTP header extension (`0/0 ms` on LAN) + LAN burst**: stamps
  `http://www.webrtc.org/experiments/rtp-hdrext/playout-delay` on outbound video packets, dropping
  browser jitter buffers to `0/0 ms` when ICE RTT `< 3 ms` (`0/20 ms` under `15 ms`, `0/100 ms`
  on WAN) and raising pure-LAN initial GCC burst ceiling to `30 Mbps`.
- **Hardware HEVC (H.265) up to 120 fps with automatic H.264 SDP fallback** (protocol MINOR 11):
  `RMD_CODEC=auto` offers H.265 (PT 104, RFC 7798) ahead of H.264 High (PT 102) and Constrained
  Baseline (PT 103), dynamically switching packetizer and encoder (VideoToolbox / MediaFoundation /
  VA-API / NVENC) to H.264 for non-HEVC viewers. Adds 120 fps, 12/20 Mbps caps, and live codec
  readout in the web viewer.
- **1-click macOS HiDPI Virtual Display (`CGVirtualDisplay`) + Match Screen UI** (protocol MINOR 11):
  runtime-resolved `NSClassFromString` Obj-C bridge with automatic `Drop` cleanup, `MatchDisplay`
  control message behind the host authorization gate, web-viewer **Match Screen** toolbar button,
  and `rtci-accessd display list|add`.
- **Zero-account Direct LAN / Tailscale QR mode (`rtci-accessd direct`)**: in-process HTTP +
  WebSocket signaling, automatic Tailscale (`100.64.0.0/10`) and LAN IPv4 detection, zero-dep
  Unicode half-block QR code, and built-in direct browser viewer.
- **AI-agent 1-prompt skill (`SKILL.md` + `GET /SKILL.md`)** and `strip = "symbols"` release
  binary size optimization.

## [0.11.1] - 2026-12-23

### Added
- **Native Windows `x86_64` host (`rtci-accessd.exe` / `rmdd.exe`)**: DXGI Desktop Duplication
  with GDI `BitBlt` fallback, Win32 `SendInput` with PS/2 Set-1 scancodes, `SetConsoleMode`
  password masking, `%APPDATA%\rmd` config directory, `schtasks` service commands, zero-admin
  PowerShell installer (`deploy/release/install.ps1` + `/install.ps1` route), and
  `deploy/release/build-windows.sh`.

### Changed
- **Upgraded to `rtci 1.3.0`**: bumped `rtci`, `rtci-dtls`, `rtci-stream-driver`, `rtci-capture`,
  `rtci-audio`, and `rtci-video` across the root workspace, `fuzz/`, and `apps/web-viewer/`
  lockfiles to `1.3.0`.
- **Migrated to `github.com/rtci-dev/rtci-access`**: updated release scripts and installers to
  the `rtci-dev` organization and updated `deploy/release/build-{macos,linux}.sh` for the
  `rtci-accessd` / `rtci-access` binary names while preserving `rmdd` / `rmd` CLI aliases.

### Fixed
- **macOS `NSPasteboard` crash & thread leak (`crates/session/src/clipboard.rs`)**: serialized
  OS clipboard access across sessions (`OS_CLIPBOARD_LOCK`) and exited the polling thread cleanly
  when the session channel disconnects, preventing `EXC_BAD_ACCESS` inside AppKit
  `-[NSPasteboard _updateTypeCacheIfNeeded]` on rapid host reconnects.

## [0.11.0] - 2026-12-14

### Changed
- **Rebranded to RTCI Access (`Brainwires/rtci-access`)**: moved under the `rtci` ecosystem umbrella
  with binaries renamed to `rtci-accessd` (host daemon), `rtci-access` (native viewer), and
  `rtci-access-rendezvous` (signaling server), and updated web/native/PWA branding to **RTCI Access**
  while preserving `reachmy.dev` hosting, WebAuthn passkey RP ID, `RMD_*` environment variables, and
  existing configuration/database paths for zero-downtime upgrades.
- **Upgraded to `rtci 1.0.0`**: bumped `rtci`, `rtci-dtls`, `rtci-stream-driver`, `rtci-capture`,
  `rtci-audio`, and `rtci-video` to the stable `1.0.0` release (picking up the `1.05 ms` ICE restart
  failover, `102.7 Mbit/s` WAN SCTP slow-start fix, and RFC 3550 §6.6 teardown fix).

## [0.10.12] - 2026-12-13

### Added
- **Crisp native-resolution zoomed viewport overlay (`PROTOCOL_MINOR` 9)**: added backward-compatible
  `ViewportHint` and chunked `<= 16 KiB` lossless PNG `ViewportTile` frames over the WebRTC
  DataChannel. When zoomed in on the web viewer (`> 1.1×`), the host detects settle (180 ms) and
  streams a native-pixel 4:4:4 lossless PNG crop of the visible region directly onto an aligned
  overlay across all 4 rotations — snapping zoomed terminal/code text to pixel-perfect clarity while
  clearing immediately on scroll/typing so live video stays responsive.
- **H.264 High Profile + Baseline dual SDP negotiation**: both host and viewer advertise H.264 High
  Profile (`640032`, PT 102) with automatic Constrained Baseline (`42e01f`, PT 103) fallback for
  legacy viewers.

### Changed
- **Apple Silicon VideoToolbox text quality (`rtci-video 0.9.1`)**: switched macOS hardware H.264
  encoding to High Profile (when negotiated), capped `kVTCompressionPropertyKey_MaxAllowedFrameQP`
  at 30, disabled `PrioritizeEncodingSpeedOverQuality`, and raised the idle keyframe interval from
  2 s to 5 s (+11 dB luma PSNR on high-contrast terminal text at 1.5 Mbps).

## [0.10.11] - 2026-12-13

### Changed
- **Unified `rtci 0.9.0` WebRTC & media stack upgrade**: bumped `rtci`, `rtci-dtls`,
  `rtci-stream-driver`, `rtci-capture`, `rtci-audio`, and `rtci-video` across the workspace and
  secondary lockfiles to `0.9.0` (stabilised 0.9 public API with typed `rtci::Error`, grouped
  `SettingEngineBuilder`, `#[non_exhaustive]` constructors, CNSA 2.0 / FIPS 140-3 / ML-DSA-87
  support, and zero-copy transport refinements).

## [0.10.10] - 2026-12-12

### Changed
- **Unified `rtci 0.8.3` WebRTC & media stack upgrade**: bumped `rtci`, `rtci-dtls`,
  `rtci-stream-driver`, `rtci-capture`, `rtci-audio`, and `rtci-video` across the workspace and
  secondary lockfiles to `0.8.3`, bringing `rustls` to `0.23.49`, NetEQ audio jitter buffering in
  `rtci-audio`, Phase 3 TURN hardening, and the `VpxSvcEncoder` / Apple Silicon VideoToolbox fixes.

### Fixed
- **Post-quantum TLS 1.3 key-share selection under `rustls 0.23.49` (`crates/session/src/tls.rs`)**:
  wired `rtci_dtls::rustls_provider::HybridKeyShareSelector` into `rmd_session::tls::client_config`
  so outbound rendezvous/pairing/account TLS ClientHellos send `[X25519MLKEM768, X25519]` key
  shares cleanly without a wasted `SecP384r1MLKEM1024` share.

## [0.10.9] - 2026-12-11

### Fixed
- **macOS VideoToolbox hardware acceleration & dropped keyframes (`rtci-video 0.8.2`)**:
  `kVTVideoEncoderSpecification_EnableLowLatencyRateControl` previously rejected hardware
  acceleration on Apple Silicon (`UsingHardwareAcceleratedVideoEncoder` failed with `-12900`),
  falling back to a software low-latency encoder that dropped forced keyframes during GCC bitrate
  changes. `rtci-video 0.8.2` removes that flag and tight `DataRateLimits`, adds a non-contiguous
  `CMBlockBufferCopyDataBytes` fallback, and exposes `encode_bgra_with_pts` so the host feeds real
  capture timestamps into VideoToolbox — restoring true hardware acceleration
  (`VideoToolbox H.264 (hardware)`) with zero dropped keyframes across bitrate ramps.
- **Host keyframe re-arming & bitrate hysteresis**: `crates/session/src/host.rs` now re-arms
  `force_keyframe` if an encoder drops a frame or errors so PLI/join IDR requests are never lost,
  and `crates/session/src/codec.rs` applies 5% / 500 ms hysteresis to live hardware `set_bitrate`
  updates instead of re-configuring on every GCC tick.
- **Transient disconnect recovery (`crates/transport/src/driver.rs`)**: the host no longer tears
  down the PeerConnection immediately on transient `RTCPeerConnectionState::Disconnected`, letting
  ICE consent / RFC 7675 self-heal instead of forcing a slow reconnect cycle (teardown still runs on
  `Failed`, `Closed`, or viewer `IceRestart`).
- **Web viewer status indicator (`apps/web-viewer/index.html`)**: `"connection unstable —
  recovering…"` now maps to amber `Linking…` rather than falling through to gray `Idle`.

## [0.10.8] - 2026-12-11

### Fixed
- Updated `ab_glyph` (`0.2.32` → `0.2.33`) to match `owned_ttf_parser 0.25.3`'s privatized
  `PreParsedSubtables.face` field, fixing Linux `rmd-viewer` release builds (`sctk-adwaita`).

## [0.10.7] - 2026-12-11

### Added
- Hardware-accelerated H.264 encode and decode via `rtci-video 0.8.1` (`videotoolbox`,
  `mediafoundation`, `vaapi`, `nvcodec`), loaded dynamically at runtime via `libloading` with zero
  extra build-time C/SDK dependencies:
  - **macOS:** direct BGRA Apple VideoToolbox hardware encode (zero CPU BGRA→I420 conversion) and
    VideoToolbox hardware decode with live `set_bitrate` (11–20× faster encode, 11–13× lower CPU).
  - **Windows:** Media Foundation hardware MFT (Intel Quick Sync / AMD AMF / NVIDIA / Qualcomm) and
    NVENC encode + Media Foundation decode with live `set_bitrate` (up to 105× faster encode, 27×
    lower CPU on Intel HD Graphics 5500 Quick Sync).
  - **Linux:** NVIDIA NVENC → Intel/AMD VA-API (`VAEntrypointEncSliceLP`) with clean fallback on
    headless VMs.
- Software fallback switched from OpenH264 `ScreenContentRealTime` to `CameraVideoRealTime`
  (3.6–6.5× faster, +4–5 dB higher PSNR, ~20 MiB lower RSS on headless hosts), with automatic
  runtime fallback if a hardware backend errors and preserved SVC/MVC NAL + SPS-change hardening.

### Changed
- Updated yanked transitive crate `owned_ttf_parser` (`0.25.1` → `0.25.3`) and synchronized
  workspace version `0.10.7` across `Cargo.lock`, `fuzz/Cargo.lock`, and `apps/web-viewer/Cargo.lock`.

## [0.10.6] - 2026-12-10

### Changed
- Upgraded `rtci`, `rtci-stream-driver`, and `rtci-dtls` from `0.7.0` to `0.8.0` and raised workspace
  `rust-version` to `1.89`.
- Removed donated internal crates `rmd-capture` (`crates/capture/`) and `rmd-codec` (`crates/codec/`,
  -3,103 net lines) in favor of upstream `rtci-capture 0.8.0`, `rtci-video 0.8.0` (OpenH264 + rav1e
  AV1), and `rtci-audio 0.8.0` (pure-Rust Opus, dropping the C `audiopus_sys` dependency), wired
  through a thin adapter in `crates/session/src/codec.rs`.
- Workspace version `0.10.6` synchronized across `Cargo.lock`, `fuzz/Cargo.lock`, and
  `apps/web-viewer/Cargo.lock` (`deploy/release/check-lock-drift.sh` passes).

## [0.10.5] - 2026-12-10

### Changed
- `rtci`, `rtci-stream-driver`, and `rtci-dtls` requirements `0.6.10` → `0.7.0` (`Cargo.lock` and
  `fuzz/Cargo.lock` pin `0.7.0` for every `rtci*` crate): picks up `0.6.11`–`0.7.0` engine and
  driver improvements (in-place DTLS 1.3 / SRTP / SRTCP / Cryptex hot paths, concrete 18-stage
  default media chain, direct single-transport routing, `PeerDriver::read_loop` `RecvSlab`, 5 MiB
  default SCTP receive window, ~76% lower idle memory per peer, faster setup and media/data-channel
  throughput; workspace version `0.10.5` in all three locks; `deploy/release/check-lock-drift.sh`
  passes).

## [0.10.4] - 2026-12-08

Hosts whose rendezvous entry was created by the web console's "Register a host" are refused
by the 0.10.x viewers ("UNVERIFIED HOST — the host's proven identity does not match the device
you selected"), correctly: the entry has a random id that no host can prove. 0.10.4 lets the
host enrol its own identity and makes the mismatch visible. **Rendezvous, host and web viewer
all change; deploy the rendezvous first.** After upgrading, run `rmdd register` (then `rmdd
restart`) on every host whose entry the console created.

### Fixed
- **Root cause: the console created host entries that no host could prove.** "Register a
  host" (web console, since 2026-07; the legacy `/` console's role picker too) minted an
  entry with a random 128-bit id (`crypto.randomUUID()`) and `public_key: "browser"`, and
  printed `rmdd set token …` with its token. The host signed in under that id while its
  identity proof names its own key's id (`sha256(public key)[..32]`). Viewers before 0.10.0
  did not compare the proven id with the dialed one, which hid it. The host identity itself
  did not change: `DeviceIdentity::load_or_create` never regenerates an existing key file,
  the plaintext-to-keyring upgrade rewraps the same seed, and one affected host's log shows
  the same `device_id` on every start since its key was created. No upgrade path regenerates
  a key.
- **The rendezvous refuses a host entry without the host's key.** `POST /api/devices` with
  role `host` or `both` and a placeholder key is refused with "run `rmdd register` on the
  host", for a new entry and for a token re-issue of an existing keyless entry. A token
  re-issue that sends a placeholder key (the console's "issue a fresh token") keeps a bound
  entry's key; before, it overwrote it with `"browser"`.
- **The console no longer creates host entries.** "Register a host" shows the install and
  `rmdd register` steps; a keyless host entry is marked **needs re-register** with the fix,
  and its "issue a fresh token" button is gone.

### Added
- **`rmdd register [--name <name>] [--keep-old]`**: registers this host's identity
  (`device_id` and public key, role `host`) with the rendezvous account and stores the
  issued token in the encrypted settings store. The username and password are read from the
  terminal (`/dev/tty`, password with echo off; a console on Windows), never from argv, env
  or a pipe, and are not stored or logged. It then offers to remove the entry the previous
  token was bound to: default yes for a keyless entry, default no for one bound to another
  key (it may be another live device); the server deletes only within the signed-in account.
  The name defaults to the old entry's.
- **`GET /api/device`** (device bearer token in the header): the entry a token is bound to,
  `{device_id, name, role, key_bound}`. `AccountClient::token_device` (`None` from an older
  rendezvous). `GET /api/devices` rows carry `key_bound`.
- **Startup check in `rmdd`**: it asks `/api/device` and, when the token's entry is not its
  identity's, logs an ERROR naming both ids and `rmdd register`. `rmdd set token` prints the
  same warning.
- **Web viewer**: after refusing a host that proved another id than the one dialed (still
  refused; `judge_host_ack` is unchanged), it looks the dialed entry up and, when it is
  keyless, says the host needs `rmdd register`.

### Security
- **No token-authenticated re-key** (ADR-0009, `docs/decisions.md`). A host holding a valid
  token cannot move its entry to a new key: that would turn a stolen token into a full host
  impersonation, which the host proof exists to prevent, and would break viewers' pins by
  `host_id`. Re-enrolment needs the account password and makes a new entry with a new id;
  the key-proven `POST /api/token/refresh` still only re-mints a token for the signing key's
  own entry.

### Changed
- Workspace version 0.10.4 (and the rmd path entries in `fuzz/Cargo.lock` and
  `apps/web-viewer/Cargo.lock`); `deploy/release/check-lock-drift.sh` passes. `rmd-host`
  depends on `libc` on Unix (termios), already in the lock.
- Tests: `api::tests::host_records_must_be_key_bound` (rendezvous),
  `crates/session/tests/host_reenrol_e2e.rs` (the repair end to end against the real
  server), `register::tests` (host); `rendezvous_e2e.rs` registers key-bound devices.
- Docs: README quick start step 3, `README-LINUX.md` troubleshooting,
  `docs/vps-deployment.md`, ADR-0009, `docs/threat-model.md` A5, `docs/unsafe-audit.md`.

## [0.10.3] - 2026-12-07

The WebRTC engine moves to rtci 0.6.10 (from 0.6.9). Compatible with 0.10.x on both ends; the
browser web viewer is unchanged.

### Security
- **RFC 7728 pause/resume: the remembered-sources map is bounded** (rtci-interceptor). Its
  record of remote SSRCs last heard from, filled from the peer's unchecked RTP and RTCP, is
  capped at 1024 entries, keeping the requesters of paused streams. RMD does not register the
  pause/resume interceptor (its peer connections use rtci's default interceptor set, which
  does not include it), so this does not change RMD's behaviour; it moves with the engine.
- **`with_require_post_quantum_key_exchange` now covers TURN over TLS and `stuns:`**: with it
  on, the engine's TLS client to a TURN or STUN server offers TLS 1.3 with the two hybrids
  alone and does not use a server that has neither. In RMD the native viewer sets it (on by
  default; off with `allow_classical_key_exchange`) and the host does not. Neither uses TLS to
  a TURN server today: the rendezvous's `/api/ice` advertises `stun:` and `turn:` (UDP and
  TCP) only, so a `turns:` or `stuns:` URL reaches the engine only from a hand-set `RMD_ICE`
  list (URLs without credentials). Once the rendezvous hands out `turns:`
  (`deploy/coturn/README.md`), a native viewer with the default setting will relay only
  through a TURN server that negotiates X25519MLKEM768 or SecP384r1MLKEM1024. TURN carries
  only DTLS ciphertext either way, so this protects metadata, not session content.

### Changed
- rtci, rtci-stream-driver and rtci-dtls requirements 0.6.9 → 0.6.10; `Cargo.lock` and
  `fuzz/Cargo.lock` pin 0.6.10 for every rtci crate. Workspace version 0.10.3 (and the rmd
  path entries in `fuzz/Cargo.lock` and `apps/web-viewer/Cargo.lock`);
  `deploy/release/check-lock-drift.sh` passes.

## [0.10.2] - 2026-12-07

### Changed
- **`allow_classical_pairing` is now `allow_classical_key_exchange`.** Since 0.10.1 the
  setting also governed sessions (the native viewer's post-quantum DTLS requirement), and
  with classical pairing removed (L10, below) sessions are all it governs. The viewer's
  checkbox reads "Allow a classical key exchange (older hosts, not post-quantum)" and writes
  the new key (removing the old one). The old key is still read as an alias when the new
  one is absent, for one release. Test: `settings::tests::legacy_allow_classical_pairing_is_an_alias`.
  See `docs/threat-model.md`, "Post-quantum".
- **Lockfile drift check.** `deploy/release/check-lock-drift.sh` checks that
  `fuzz/Cargo.lock` and `apps/web-viewer/Cargo.lock` pin the shared crates (the rtci engine
  crates and the rmd path crates) at the workspace `Cargo.lock`'s versions and are current
  for their manifests (`cargo update --workspace` would change nothing). It runs in CI's
  supply-chain job on every trigger; 0.10.0 and 0.10.1 both shipped with these locks behind.
  The release procedure (`deploy/release/README.md`) lists the three lockfiles and the
  commands that refresh them.
- **TURN-over-TLS certificate tooling** (`deploy/coturn/`). coturn's 5349 listener on the
  reachmy.dev relay presents a self-signed `CN=<IP>` certificate. `issue-turn-cert.sh`
  issues a Let's Encrypt certificate with certbot in Docker — DNS-01 through the Cloudflare
  API by default (the host is fronted by a cloudflared tunnel and port 80 is not reachable;
  needs a Zone:DNS:Edit token for the name's zone), HTTP-01 as an option — installs it
  where coturn reads it and reloads coturn with SIGUSR2; systemd user units renew it twice
  a day. The README gives the coturn `--cert` / `--pkey` flags and mount, and
  `docs/vps-deployment.md` / the packaged compose point to it. Not yet applied on the relay.

### Security
- **L2 — the login lockout no longer lets anyone lock an account's owner out.** The
  rendezvous locked a *username* for up to an hour after six failed passwords from
  anywhere, so anyone who knew a username could keep its owner (or the bootstrap
  operator) out. The throttle is now keyed per (username, client IP) — five free
  failures, then backoff up to an hour for that pair — with a slower global per-username
  tier (thirty failures across all addresses, backoff capped at five minutes) that an
  address which has signed in to the account before is exempt from. Passkey login never
  consults it. Tests: `throttle::tests::failures_from_one_address_do_not_lock_the_owner_elsewhere`,
  `global_tier_slows_rotation_but_spares_known_good_addresses`.
- **L6 — X11 session discovery no longer mutates the environment under live threads.**
  The X11 capture backend found the session of a host started over SSH by
  `std::env::set_var`-ing candidate `DISPLAY` / `XAUTHORITY` values at capture start, a data
  race (undefined behaviour) with every concurrent `getenv` in the process. The probe now
  lives in `rmd_input::x11_session` and dials the display explicitly with the cookie read
  from the candidate Xauthority file; capture and the XTEST injector both connect through
  it. `rmdd` exports the discovered session to the environment once, at the top of `main`
  before any thread exists, for the clipboard library. Tests:
  `x11_session::tests::probing_a_session_does_not_touch_the_environment`, Xauthority
  parsing and cookie matching. `docs/unsafe-audit.md` updated.
- **L9 — settings values are zeroized.** `SettingsStore` held the rendezvous token and the
  connection password as plain `String`s for the process lifetime, and a replaced or removed
  value stayed in freed heap. Values are now `Zeroizing<String>`, scrubbed on overwrite,
  removal and drop; the decrypted JSON moves into the wrappers without a copy and the on-disk
  format is unchanged. Test: `settings::tests::values_are_zeroizing_and_the_format_is_unchanged`.
- **L10 — a relay can no longer force a classical pairing.** A relay that deleted `v` and
  `vs` from both pairing Hellos made each device see a pre-0.9 (v1-only) peer; with
  `allow_classical_pairing` on, the pairing then ran as classical SPAKE2 with only a
  `classical` mark in `known_peers`. Classical v1 pairing is removed: a v1-only peer is
  always refused with `CLASSICAL_REFUSED` (a pre-0.9 device cannot hold a session with 0.10
  anyway). `PairingPolicy` and `pair_pake_with` are gone (`pair_pake` is the one entry
  point); existing classical pins stay readable and marked. Tests:
  `relay_stripping_the_version_fields_cannot_force_a_classical_pairing` (tampering relay,
  `tests/pairing_e2e.rs`), `v1_peer_is_refused`, `pairing_client::tests::version_negotiation`.

## [0.10.1] - 2026-12-07

The WebRTC engine moves to rtci 0.6.9 (from 0.6.8), a security patch release of the engine,
and the native viewer now requires a post-quantum DTLS key exchange. Compatible with 0.10.0 on
both ends; the browser web viewer is unchanged.

### Security
- **A forged datagram can no longer end a session's DTLS 1.3 handshake** (rtci F-1, F-3,
  F-4). Anyone who could put the peer's address on a UDP datagram could end or stall a host ↔
  native viewer handshake with a plaintext handshake message, ACK or fatal alert after the
  hellos. rtci 0.6.9 drops unauthenticated handshake records after the hellos (RFC 9147
  section 5.1), ignores plaintext alerts after them, and lets an unauthenticated ACK
  acknowledge nothing and spend no retransmission budget.
- **KeyUpdate cap** (rtci F-2): a peer's KeyUpdates under old keys no longer install read
  epochs without bound; at most two application read epochs are held.
- **TLS floors** (rtci F-5): the engine requires `rustls >= 0.23.46` (RUSTSEC-2026-0285, 0346,
  0347, 0348, 0349, the last a post-quantum downgrade through an unauthenticated ServerHello)
  and `rustls-webpki >= 0.103.16` (RUSTSEC-2026-0382, 0104). RMD's lock already had both; the
  floors now hold for anyone building from the requirements.
- **DTLS 1.2 client curve check** (rtci F-6): a DTLS 1.2 client refuses a ServerKeyExchange
  over a curve it did not offer, or a TLS 1.3-only hybrid group (illegal_parameter).
- **The native viewer requires a post-quantum DTLS key exchange.** rtci 0.6.9's
  `with_require_post_quantum_key_exchange` is on for the native viewer's peer connection
  (`TransportConfig::require_post_quantum`, `ViewerConfig::require_post_quantum`, default on):
  as the DTLS server it accepts only DTLS 1.3 with SecP384r1MLKEM1024 or X25519MLKEM768 and
  refuses a host that offers neither with insufficient_security, so a host ↔ native viewer
  session is post-quantum or does not start. Every 0.10.x host offers SecP384r1MLKEM1024 first.
  The viewer's `allow_classical_pairing` setting (off by default) also turns this off. The host
  does not require it: it builds its peer connection before it knows whether the viewer is
  native or the browser web viewer, and browsers are DTLS 1.2 without the hybrids. Tested by
  `host_and_viewer_negotiate_dtls_1_3` (crates/transport), whose viewer now requires the hybrid.
  See `docs/threat-model.md`, "Post-quantum".

### Changed
- rtci, rtci-stream-driver and rtci-dtls requirements 0.6.8 → 0.6.9; `Cargo.lock` pins 0.6.9
  for every rtci crate, as does `fuzz/Cargo.lock` (which also had 0.9.4 path entries). Workspace
  version 0.10.1 (and `apps/web-viewer/Cargo.lock`'s `rmd-protocol` path entry).

## [0.10.0] - 2026-12-07

Security fix train from the 2026-12-07 reviews (security review of 0.9.4, readiness/docs/testing
audit, dependency audit). **Breaking between 0.9.x and this version:** the identity-proof format
changed (see Security); a 0.9.x viewer and a host of this version refuse each other, and the
other way round. Update both ends.

### Security
- **H1 — the native viewer no longer accepts a `HelloAck` without a host identity proof.**
  A `HelloAck` with no `host_public_key` / `host_proof` used to count as "nothing to verify"
  and the session was shown as paired; a malicious rendezvous (threat-model A2) could answer
  the viewer's signaling itself, prompt for the connection password with a proof-less
  `password_required` ack and receive it, plus the viewer's clipboard and files. Now
  (`rmd_session::viewer::check_host_proof`) an identified viewer treats a missing proof as a
  failed verification: `HostIdentity { verified: false }` and `Paired(false)`, no password
  prompt, and the session refuses to send a password or a clipboard change until the host has
  proved itself. The host puts its proof on **every** ack it sends — the `password_required`
  and reject acks included — so the viewer authenticates the host before it discloses the
  password. The viewer app opens the session screen, forwards input and sends files only with
  `host_verified == Some(true)`; a quick-connect / LAN session (no device selected from an
  account) pins the proven key on first use, refuses a changed one, and shows "host key
  UNVERIFIED (trusted on first use)" in the HUD. `rmdd` fails closed when its identity cannot
  be loaded (it parks like an unconfigured host instead of serving unverifiable sessions, L8).
  Tests: `viewer::tests::missing_host_proof_fails_closed_for_an_identified_viewer`,
  `host_proof_verifies_only_under_its_key_and_binding`, and the loopback
  `tests/host_proof.rs` (`password_required_without_host_proof_is_refused_and_no_password_leaves`,
  `accepted_ack_without_host_proof_is_not_paired`, `signed_acks_prompt_for_the_password_and_pair`).
- **H2 — the browser viewer verifies the host's identity proof.** It did not look at
  `host_public_key` / `host_proof` at all and sent the per-tab cached connection password in
  its first `Hello`, so a malicious rendezvous impersonating the host got the password without
  a prompt. The proof format now lives in `rmd_protocol::proof` (wasm-compatible; the native
  host, viewer and the browser verify with the same code) and the web viewer applies the same
  rules as the native viewer (`proof::judge_host_ack`): the proof must verify over the session
  binding — computed from the `a=fingerprint` of its own answer and of the host's offer, which
  the browser's DTLS stack binds to the real certificates — the proven device must be the one
  dialed, and the key must match the pin kept per device in `localStorage`
  (`rmd_hostkey_<device_id>`), pinned on first use. A missing, invalid or changed key refuses
  the session ("UNVERIFIED HOST — refusing …", shown in the status bar and overlay) with no
  automatic reconnect. The first `Hello` never carries the password; a remembered one is sent
  only after the host's signed `password_required` ack verified, and input is attached only
  once a verified host accepted. A first-use pin is labelled in the status bar ("host key
  pinned on first use (unverified)"). The per-tab `sessionStorage` cache of the password is
  kept, since it now only ever reaches a verified host. Tests: `rmd_protocol::proof::tests::
  judge_host_ack_pins_on_first_use_and_refuses_everything_else` (native; the browser runs the
  same function), `fingerprints_are_normalised_and_computed_in_rfc_8122_form`.
- **H3 — identity proofs are bound to both DTLS certificates, taken from the verified
  peer certificate, in a versioned format; the transport reports a rebuild as `Disconnected`.**
  The viewer's access proof and the host's identity proof used to sign only the signer's own
  DTLS fingerprint, and each verifier took the value to compare against from the peer's SDP
  (`a=fingerprint`), which it re-read on every `Answer` / `Offer`. A proof harvested by one
  host of an account (or replayed from one session) could be presented to another host of the
  same account by queueing it on the data channel and injecting a second `Answer` carrying the
  harvested fingerprint; the transport's rebuild on that second answer did not emit
  `Disconnected`, so the authorization it granted survived. Now:
  - `TransportEvent::Connected { local_fingerprint, remote_fingerprint }`: the remote
    fingerprint is the SHA-256 of the DER certificate the DTLS handshake **verified**
    (`get_remote_certificates`), the local one is our own certificate's as the engine wrote
    it into our local description; the peer's SDP is no longer parsed for it
    (`identity::fingerprint_from_session_json` / `dtls_fingerprint_from_sdp` are gone).
  - Proof format **v3** (`rmd-access-proof-v3`, protocol MINOR 8): the signed message is
    `tag ‖ alg ‖ role ‖ public_key ‖ 0 ‖ binding`, with
    `binding = SHA-256("rmd-dtls-pair-v1" ‖ len ‖ viewer_fp ‖ len ‖ host_fp)` over **both**
    fingerprints (`identity::session_binding`), a role byte (viewer / host) and an algorithm
    byte. The wire carries the algorithm (`ProofAlg`; `Hello.proof_alg`,
    `HelloAck.host_proof_alg`), the first of the `alg` fields the post-quantum migration
    table asks for, so a later signature scheme (ML-DSA) needs no flag day. A v2 proof
    (`PROOF_ALG_UNSPECIFIED`) is refused. Both certificates are generated afresh per peer
    connection, so the verifier's own certificate is the fresh challenge: a proof made
    towards one host is useless towards any other, which removes the harvest-and-replay class.
  - The transport emits `Disconnected` on **every** session rebuild (a second answer / offer
    after negotiation, a requested restart) before anything from the next peer connection,
    and the host and viewer drop their binding, authorization, view-only and password
    state on it.
  - **Breaking:** a 0.9.x viewer and a host of this version refuse each other's proofs (and
    the other way round); update both ends. The browser viewer sends no viewer proof (as
    before) and gets the host's proof under the new rules (see H2).
  Tests: `driver::tests::connected_reports_the_dtls_fingerprints_of_both_certificates`,
  `a_second_answer_after_negotiation_emits_disconnected_before_the_rebuild` (virtual time),
  `identity::tests::access_proof_is_bound_to_both_fingerprints`,
  `access_proof_role_is_not_interchangeable`, `access_proof_requires_the_v3_algorithm_tag`,
  `host::tests::authorize_rejects_a_proof_made_towards_another_host`,
  `authorize_refuses_an_unversioned_proof`, and `tests/host_proof.rs::
  host_proof_over_another_sessions_binding_is_refused`.
- **H4 — nothing leaves the host for a peer that is not authorized, and an unauthorized peer
  is dropped.** The host forwarded every local clipboard change to any DTLS-connected peer
  (only video and audio were gated on `authorized`), and a rejected or silent peer kept its
  connection for as long as it liked, so the rendezvous operator or any same-account device
  could read the clipboard (password managers, 2FA codes) without ever sending an acceptable
  `Hello`. Clipboard and file-transfer sends now go through `gate_on(authorized)`; a rejected
  `Hello` (version, codec, identity), more than 8 unaccepted `Hello`s on one connection, or
  90 s connected without authorization make the host rebuild the session (`request_ice_restart`),
  which tears the peer connection down and, with H3, surfaces as `Disconnected`. Peer-supplied
  device names are logged with `{:?}` (L5). Tests: `host::tests::
  rejected_hello_is_reported_for_dropping_and_sends_only_the_reject`,
  `accepted_hello_authorizes_and_password_dialogue_stays_pending`,
  `nothing_is_sent_to_an_unauthorized_peer`.
- **M1 — file transfer: consent, size cap, no overwrite, name checks.** A received file was
  opened and acked as soon as it was offered, with no size limit, no check that chunks stayed
  within the declared size, and a silent overwrite of an existing file of the same name. Now
  an offer is a **request** on the viewer (`FileEvent::Offered`; the HUD shows Accept /
  Decline and nothing is written before `ViewerSession::accept_file`), the host (headless,
  peer = an authorized operator) sets `auto_accept`; offers above `max_size` (default 4 GiB)
  are refused before any write, a chunk that would pass the offered size (or exceed 1 MiB)
  fails the transfer and removes the `.part`, a received file never overwrites an existing
  one (`name (1).ext`), and names with control characters, `: " < > | ? *` or Windows device
  names, over-long names (255) and transfer ids (128) are refused. Tests:
  `filexfer::tests::chunk_past_the_offered_size_is_refused_without_writing`,
  `oversized_or_badly_named_offers_are_refused_before_any_write`,
  `offers_wait_for_consent_unless_auto_accept`, `received_file_never_overwrites_an_existing_one`.
- **M2 — `install.sh` requires a signature.** It verified the minisign signature only when a
  verifier happened to be installed, otherwise trusted a `SHA256SUMS` fetched from the same
  release, and otherwise proceeded "on HTTPS trust only"; it took the first entry of
  `/releases` (pre-releases included) and never checked which file a signature was made for.
  Now a verifier (`minisign` or `rsign2`) is required and the signature's **trusted comment
  must name the exact tarball** (releases are signed with `-t <file>`; a validly signed older
  artifact re-uploaded under a newer tag is refused; the legacy comment is accepted only for
  a version the user pinned with `RMD_VERSION`); `RMD_ALLOW_UNSIGNED=1` is the only way to
  install with just the same-origin checksum, and it says so; a **downgrade** of an installed
  newer version is refused without `RMD_FORCE=1`; the release comes from `/releases/latest`
  (no pre-releases), falling back to the newest release that has this platform's tarball
  when the latest is still being uploaded. `RMD_RELEASE_BASE` points the script at a local
  release directory for tests. Test: `deploy/release/tests/install-verify.sh` (ten cases over a
  fake release; runs in the Linux CI job with minisign).
- **M3 — `rmdd pair <code>` enrols a viewer on the host, and the dead QR seed-transfer code
  is gone.** Pairing only ever pinned the host in the *viewer's* `known_peers`; nothing wrote
  the host's `authorized_keys`, so hosts stayed trust-on-first-use from the registry key and
  the threat model's claim that pairing closes the first-connect window was not true for
  hosts. `rmdd pair <code>` runs the SPAKE2 + ML-KEM pairing with the viewer showing the code
  (through the rendezvous' blind `/pair` mailbox; the relay learns neither the secret nor the
  key), appends the viewer's `device_id` to `authorized_keys` (`0600`, once) and thereby
  turns `require_authorization` on, so only paired devices can connect from the next start.
  `PairingTicket`, `derive_key_from_seed` and `render_qr_terminal` (the QR seed-transfer, never
  wired to any UI) are removed along with the `qrcode` dependency; the docs no longer mention
  a QR path. Test: `rmdd::tests::pair_command_authorizes_the_device_once`.
- **M4 — the system-mode broker accepts a capture agent only from root, the greeter accounts,
  or the owner of the active seat0 session.** It accepted any uid ≥ 1000, so any local account
  on a multi-user Linux host in system mode could connect to `/run/rmd/agent.sock`, send
  `Hello` and replace the real session's capture with frames of its choosing while the remote
  operator's input still went to the real session. The broker now asks logind
  (`loginctl show-seat seat0 -p ActiveSession`, `show-session … -p User`) at connect time;
  `RMD_BROKER_ALLOW_UIDS` (comma-separated) adds uids for setups without a seat0. The IPC frame
  cap drops from 64 MiB to 8 MiB. Test: `broker::tests::
  only_root_greeter_and_the_active_seat0_user_may_feed_the_broker`.
- **M5 — the pairing mailbox (`GET /pair`) is bounded.** It had no frame-rate limit, an
  unbounded outbound queue per member, no room lifetime, no per-client cap, and (before the
  dependency fix above) no message-size cap, and the channel space was three digits, so 2000
  sockets could squat every room. Now: a `FrameLimiter` per socket, a bounded queue of 64
  frames (a non-reading member loses frames, not the server its memory), rooms and sockets
  expire after 120 s, at most 8 pairing sockets per client IP, and pairing codes carry a
  six-digit public channel (`123456-abcdefgh`; the secret part is unchanged at ~39 bits and is
  now drawn by rejection sampling, as is the channel). Codes from a 0.9.x device still work
  (the room key is whatever channel the code carries). Tests: `signaling::tests::
  pairing_rooms_expire_after_their_ttl`, `pairing_member_queue_is_bounded`,
  `pairing_sockets_are_capped_per_ip`, `pairing::tests::pairing_code_generates_and_splits`.
- **M6 — the connection-password throttle is host-global.** It was per connection and reset
  on disconnect, so each reconnect (one DTLS handshake) bought three fresh guesses. Failures
  from every peer now accumulate for the host's lifetime: after 10 the host refuses password
  checks for 30 s, doubling per further failure up to an hour; a correct password clears it.
  Rejected attempts log the peer's DTLS fingerprint. `rmdd set password` refuses fewer than
  8 characters, and `rmdd set password` / `rmdd set token` without a value read it from stdin
  (prompting on a terminal) so the secret stays out of shell history and `ps` (L4). Tests:
  `host::tests::password_throttle_survives_reconnects_and_backs_off`,
  `rmdd::tests::connect_password_needs_eight_characters`.
- **M7 — the packaged coturn (`deploy/docker-compose.yml`) carries the hardening the VPS
  guide calls required**: `--denied-peer-ip` for every non-public range (RFC 1918, CGNAT
  `100.64/10`, loopback, link-local incl. the cloud metadata address, multicast / reserved,
  and the IPv6 ULA / link-local / mapped ranges), `--no-multicast-peers`, `--no-tcp-relay`,
  `--unauthorized-ratelimit`, `--user-quota=8`, `--total-quota=400`, `--max-bps=12500000`.
  Pinning `--listening-ip` / `--relay-ip` is documented in the file (per-host value). A test
  (`rmd_rendezvous::tests::packaged_coturn_denies_private_peers_and_has_quotas`) pins the
  compose contents. The production unit on biscuits is deployed separately.
- **M8 — `POST /api/register` runs Argon2 under the concurrency gate on the blocking pool**,
  like login (it ran inline on the async executor, 64 MiB and ~100 ms per request, outside
  `argon2_gate`); usernames are capped at 64 bytes and passwords at 1024. Test:
  `api::tests::register_hash_waits_for_the_argon2_gate`.
- **Lows.** L1: native clients mint a one-time ticket (`GET /api/ws-ticket`, bearer in a
  header) and open `/ws?ticket=`; the 90-day device token no longer rides in the URL (a
  server without the endpoint falls back to `?token=`), and the rendezvous' request span
  carries method + path only, never the query. L3: a device registering with a real key must
  use that key's fingerprint as `device_id` (squatting another user's id is refused; the
  console's `"browser"` placeholder is exempt). L4: `rmdd set password|token` read the secret
  from stdin when omitted (see M6). L5: peer-supplied device names are logged with `{:?}`.
  L7: `docs/unsafe-audit.md` is a real inventory again. L8: `rmdd` parks without an identity
  (see H1). **Deferred:** L2 (lockout keyed on username + client IP: needs a design for the
  passkey / shared-IP cases; the trade-off is now documented in the threat model, A7),
  L6 (`set_var` race in the X11 capture backend: pass the display to `x11rb` instead;
  documented in the unsafe audit), L9 (`Zeroizing` settings values: touches the whole
  settings API), L10 (`allow_classical_pairing` per-pairing confirmation / dropping v1: a UX
  change on the viewer's pairing screen). INFO items: the pairing-code alphabet comment and
  modulo bias are fixed (rejection sampling); `/api/ice`'s Google STUN fallback and the
  `x-forwarded-for` first-element note remain as they were.
- **Dependencies (dependency audit, RMD section).** `serde_json` 1.0.150 → 1.0.157 in both
  lockfiles (RUSTSEC-2026-0650 / -0649: a JSON frame nesting serde_json's private `RawValue`
  marker re-parsed with a fresh depth budget and overflowed the stack; the rendezvous parses
  attacker-chosen `payload` JSON on the unauthenticated `/pair` socket and on `/ws`). Both
  signaling sockets now also cap WebSocket messages and frames at 64 KiB
  (`WS_MAX_MESSAGE_BYTES`), and a regression test parses a 960-level nested frame on a 256 KiB
  stack and requires an error, not a crash. `pin-project-lite` 0.2.17 (yanked) → 0.2.19 in the
  web viewer's lockfile. `openh264` 0.9.3 → 0.9.10 (OpenH264 2.6.0 → 2.7.0, which adds decoder
  bounds checks); the native viewer's decoder additionally drops NAL unit types 14 / 15 / 20
  (SVC/MVC extensions RMD's encoder never emits; the trigger shape of cisco/openh264 #4080)
  and recreates the decoder when the SPS changes mid-stream (cisco/openh264 #3925), staying
  single-threaded (#4079). `postcard` 1.1.3 → 1.2.0 without default features, which removes
  `heapless` 0.7.17 (nine unsound advisories) and `atomic-polyfill` from the tree;
  `event-listener` 5.4.2, `rustix` 1.1.6. `deny.toml` now checks unsound and unmaintained
  advisories on transitive crates too (`unsound = "all"`, `unmaintained = "all"`) and covers
  the five shipped targets; the one new ignore (glib 0.18 `VariantStrIter`, Linux tray only,
  never called) is reasoned in the file.

### Fixed
- **A message sent the moment the transport reports `Connected` is no longer lost.**
  `Connected` (ICE + DTLS) fires before the SCTP association and the data channel's open
  handshake complete, and the driver dropped data sent before the channel was open — so on
  a fast path the native viewer's `Hello`, sent on `Connected`, could vanish and the session
  sat at "connected" with no ack (the H1 loopback tests caught it on CI). The driver now
  queues up to 64 pre-open messages and sends them in order on open. Test:
  `driver::tests::data_sent_on_connected_is_delivered_once_the_channel_opens`.
- **`rmdd` no longer crashes on every in-place restart (readiness audit 1.2).** Preparing the
  self-`exec` closed every fd from 3 up to `RLIMIT_NOFILE` while tokio's drivers, the signal
  self-pipes and libdispatch's guarded fds were live on other threads: on macOS the process
  died with `EXC_GUARD` on every daily TURN-credential refresh and every DNS-watchdog trip
  (launchd relaunched it 49 times), on Linux tokio's signal threads panicked. The fds are now
  marked `FD_CLOEXEC` and shed by the kernel at `exec`
  (`rendezvous::mark_inherited_fds_cloexec`). Test: `rendezvous::tests::
  preparing_a_restart_marks_fds_cloexec_without_closing_them` (a pipe and a running tokio
  runtime survive it).
- **Linux arm64 builds again (readiness audit 1.1).** No `linux-arm64` asset shipped from
  v0.6.0 to v0.9.4: cross's aarch64 image is Ubuntu 20.04, which has no PipeWire development
  packages, so `libspa-sys` failed in every release and the x86_64 upload hid it.
  `Cross.toml` now builds arm64 in a custom Debian bookworm image
  (`deploy/release/cross-aarch64.Dockerfile`: arm64 X11/Wayland/ALSA/PipeWire/SPA dev
  libraries, clang/libclang for the bindgen); the binaries need glibc ≥ 2.36 (Raspberry Pi
  OS bookworm, Ubuntu 24.04+). `deploy/release/check-release.sh <tag>` verifies that every
  platform's tarball, signature and checksum file is on the release and exits non-zero
  naming what is missing, for the pipeline to run after the last upload and before
  announcing. Not built on the author's machine; the first release on this branch proves it.
- **Release tarballs ship the licence.** `build-linux.sh` / `build-macos.sh` copied
  `LICENSE-MIT LICENSE-APACHE` (which do not exist since the Elastic-2.0 relicensing) with
  `|| true`; they now ship `LICENSE` and `NOTICE` and fail when either is missing, and build
  with `--locked`.
- **`install.sh` source fallback** checks for `libpipewire-0.3` / `libspa-0.2` and `clang`
  before building (the build died deep inside `libspa-sys` after minutes otherwise), names
  them in the apt hint, and builds with `--locked`.

### CI
- **About 60 % fewer job-minutes per merged PR** (readiness audit 3.8), with more coverage:
  the fuzz workspace has a committed `fuzz/Cargo.lock` and its own `rust-cache` key (the
  ASAN rebuild was ~9 of its 12 minutes, 40 % of all CI time) and runs on pull requests only
  when the fuzzed code changed, always on `main`, tags and dispatch; a push to
  `development` (the merge of a PR that was just tested) runs only format / clippy / supply
  chain instead of the full suites; the non-blocking Windows build runs on `main`, tags and
  dispatch; superseded PR runs are cancelled. Triggers: push, pull request, `v*` tags,
  manual dispatch (no cron). Added coverage: the Linux job tests `rmd-ipc`, `rmd-input`,
  `rmd-entitlement` and `rmd-host` (system-mode broker/agent, unit generation), the
  rendezvous with `--features passkeys`, type-checks the browser viewer for wasm32 (never
  built in CI before), runs the installer verification harness, and cargo-deny also scans the
  web viewer's lockfile. The `rendezvous_e2e` startup flake (5 s address timeout while the
  database migrated on a busy runner) is fixed by binding before `init_state`.

## [0.9.4] - 2026-12-06

rtci 0.6.8: a lost packet is asked for at once, and a bug that could silence the viewer's
requests for lost packets for about ten seconds is fixed.

### Changed
- **WebRTC engine rtci 0.6.7 → 0.6.8** (rtci, rtci-stream-driver, rtci-dtls; lock: the 19
  rtci crates only). No API change; the post-quantum defaults and `with_prefer_post_quantum_1024`
  are as before. NACK: the first request for a gap leaves on the packet that reveals it
  (was up to 100 ms later), the generator looks every 20 ms and repeats a request at most every
  100 ms, with a 100 ms round trip assumed until one is measured. A PLI or FIR drops the NACK
  responder's repairs still waiting for room, so the key frame is not queued behind them.
  rtci-shared gains a deterministic random source and wall clock for `MockRuntime::deterministic(seed)`
  (tests only, off by default).

### Fixed
- **NACKs no longer go silent for about ten seconds after a late retransmission** (rtci 0.6.8):
  the engine's NACK generator took a retransmission that arrived after the receiver gave its
  gap up for path reordering, held every first request back by up to 500 ms, and so asked for
  no gap until the entry aged out; every loss became a key-frame request meanwhile.

## [0.9.3] - 2026-12-05

Media between the host and the native viewer keyed with SecP384r1MLKEM1024 (ML-KEM-1024 hybrid,
RFC 10024) on rtci 0.6.7; browser viewers and the rendezvous TLS stay on X25519MLKEM768.

### Changed
- **WebRTC engine rtci 0.6.6 → 0.6.7** (rtci, rtci-stream-driver, rtci-dtls). Adds the
  SecP384r1MLKEM1024 group (RFC 10024) and reports the negotiated DTLS group in the stats
  (`RTCStatsReport::tls_group`).

### Security
- **Media DTLS between native endpoints keys with SecP384r1MLKEM1024** (P-384 ECDH +
  ML-KEM-1024). The transport's engine policy sets `with_prefer_post_quantum_1024`, so
  the host, the DTLS client towards a native viewer, offers it first; media and data
  channel keys of a host ↔ native viewer session are post-quantum at the ML-KEM-1024
  level. Cost: a ClientHello 1600 bytes larger (three datagrams instead of two) once per
  session. A browser viewer is the DTLS client and still keys with X25519MLKEM768, with
  no HelloRetryRequest. `host_and_viewer_negotiate_dtls_1_3` asserts the group on both
  sides. The engine's TURN over TLS / DTLS offers the same order.
- The rendezvous TLS keeps X25519MLKEM768 first: the reachmy.dev edge (Cloudflare)
  refuses SecP384r1MLKEM1024 (OpenSSL 4.1.1 check, 2026-12-05), so preferring it would
  add 1.6 KB to every ClientHello for nothing (ADR-0008 addendum, 2026-12-05).

## [0.9.2] - 2026-12-05

Pairing protocol v3 (SPAKE2 + ML-KEM-1024), with 0.9.x devices still pairing as v2; WebRTC
engine rtci 0.6.6 (TLS hybrid also offers its X25519 share, P-384 keys accepted, DTLS 1.2
ECDSA verification fixed).

### Changed
- **WebRTC engine rtci 0.6.5 → 0.6.6.** The X25519MLKEM768 group in the rustls provider (the
  rendezvous TLS) also sends its X25519 share, so a classical-only server needs no
  HelloRetryRequest; ECDSA P-384 key import; DTLS 1.2 ECDSA verification takes the curve from
  the certificate.

### Security
- **Pairing protocol v3: ML-KEM-1024.** PAKE pairing now runs SPAKE2 + ML-KEM-1024
  (encapsulation key and ciphertext 1568 bytes; FIPS 203 section 7.2 modulus check for
  k = 4; key salt `rmd-pairing-v3-pq`, MAC-key salt `rmd-pairing-v3-pq-ek-mac`). Why:
  the 30 November 2026 lattice results are far from practical against ML-KEM-768, but
  CIRG (cirg.org/statements/1) advises the highest level an application can support,
  and a once-per-pairing trust anchor can afford ~900 more bytes (ADR-0008 addendum).
  Each Hello now lists the versions its sender speaks (`vs: [3, 2]`, `v: 3`); the
  highest common one runs. **A 0.9.x device still pairs**, as v2 (ML-KEM-768,
  post-quantum), with no setting; v1 stays refused unless `allow_classical_pairing`.
  When both sides send a list, the transcript hash (tag `rmd-pairing-v3-pq-transcript`)
  covers the negotiated version and both lists, so a relay that removes v3 from an
  offer fails the confirmation. A relay that deletes the lists outright still gets a
  v2 pairing (both devices look like 0.9.x); it is recorded and shown (below).
- `known_peers` records a post-quantum pairing's KEM (`kem=ML-KEM-1024` /
  `kem=ML-KEM-768`), and the viewer's device list and pairing status show it.
  `PairedPeer` gains `version` and `kem`; `known_peers::trust_paired` takes the KEM
  name and `known_peers::kem` reads it.
- ML-KEM-1024 known-answer tests against NIST ACVP (FIPS 203 final; keyGen,
  encapsulation, encapsulationKeyCheck, and FIPS203-tr1 seed-format decapsulation;
  usnistgov/ACVP-Server `c719d09`), generated by
  `crates/session/scripts/gen-mlkem1024-acvp.py`.

## [0.9.1] - 2026-12-04

macOS builds signed with the Developer ID and notarized: macOS keeps Local Network,
Accessibility and Screen Recording grants across upgrades from this release on (this one asks
once more, as its signing identity changes).

### Changed
- **macOS releases are signed with the Developer ID** (`deploy/release/build-macos.sh`):
  `rmdd`, `rmd`, the Viewer `.app` and the `.dmg` carry a Developer ID Application
  signature with the hardened runtime, a secure timestamp and a stable identifier
  (`dev.reachmy.rmdd`, `dev.reachmy.rmd`, `dev.reachmy.viewer`). Until now they were
  ad-hoc signed, whose identity changes with every build, so macOS treated each release
  as a new app and asked again for Local Network, Accessibility and Screen Recording.
  Grants now carry over between releases (the first signed release asks once more).
  `rmdd` declares `com.apple.security.device.audio-input` for its microphone fallback.
  Notarization: `deploy/release/notarize-published.sh` notarizes a published release's
  macOS artifacts from any Mac with a notarytool profile, without changing them (no
  stapling: the SHA256SUMS and minisign signatures stay valid); `build-macos.sh` also
  notarizes and staples in place when the build Mac has `RMD_NOTARY_PROFILE`.

## [0.9.0] - 2026-12-04

Post-quantum, on by default. **Breaking for pairing:** a device on 0.8.x pairs over a
code only with `allow_classical_pairing` turned on (see Security). QR pairing is unchanged.

### Security
- **Post-quantum pairing, on by default and required.** PAKE pairing is now protocol
  v2: after SPAKE2 the initiator (smaller identity key) sends a fresh ML-KEM-768
  encapsulation key, HMAC-SHA256'd under a key derived from the SPAKE2 output; the
  responder checks the MAC and the key (FIPS 203 section 7.2), encapsulates and returns
  the ciphertext; the pairing key is HKDF-SHA256(salt `rmd-pairing-v2-pq`, ikm
  `spake_key ‖ kem_ss`, info sorted identity keys ‖ transcript hash). A recorded
  pairing no longer falls to a future quantum computer. **Breaking:** a device on the
  previous release (v1) is refused ("the other device offers only classical
  pairing…") unless the new setting `allow_classical_pairing` is on (checkbox on the
  viewer's pairing screen, stored in the encrypted settings store); a pairing made
  that way is marked *classical* in `known_peers` and in the device list, and a later
  post-quantum re-pairing clears the mark. The QR seed-transfer path is symmetric
  (256-bit secret) and unchanged. A peer that leaves mid-exchange now ends the
  exchange with an error instead of a wait.
- **Post-quantum TLS.** The rendezvous WebSocket, the pairing mailbox and the account
  API now share one rustls client config that offers **X25519MLKEM768** first, then
  X25519 / P-256 / P-384: the WebRTC engine's rustls provider on ring
  (`rtci_dtls::rustls_provider`, pure-Rust ML-KEM-768 + ring's X25519; rustls's own
  ring provider has no post-quantum group).
- **Post-quantum media between native endpoints.** WebRTC engine upgraded from rtci
  0.6.1 to **0.6.5**, whose ring backend adds X25519MLKEM768 to DTLS 1.3 (and to TURN
  over TLS). Host ↔ native viewer sessions negotiate DTLS 1.3 with the hybrid group by
  default, with no RMD setting; a new driver test asserts both sides report DTLS 1.3
  (`FEFC`). The browser viewer's DTLS is the browser's and is not claimed. `docs/vps-deployment.md` gains "Post-quantum TLS": what the
  TLS proxy (Caddy ≥ 2.10, nginx + OpenSSL 3.5, Cloudflare + cloudflared ≥ 2026.5.0)
  and coturn TURNS (OpenSSL ≥ 3.5) need, and the state of reachmy.dev.
- New dependencies, all pure Rust and MIT/Apache: `ml-kem` 0.3.4 (`zeroize`), `hmac`
  0.12, `rand_core` 0.10; `rtci-dtls` (same 0.6.5 as the engine), `rustls` and
  `webpki-roots` become direct dependencies of `rmd-session` (same versions as before);
  `rcgen` for a test only.

### Changed
- **The transport runs on rtci's shared driver, `rtci-stream-driver`'s `PeerDriver`**
  (0.6.1), on a current-thread tokio runtime on the transport thread. The driver owns the
  sockets, the timers and gathering; the transport keeps the H.264/AV1 media path, the data
  channel, the roles and the session rebuilds. Removed: our own STUN client, our own TURN client
  (`HostTurn`: the one allocation kept across sessions, the idle retry after a 437, the release
  on exit) and the wildcard-socket address guess (`LocalAddrResolver`). What changes:
  - **STUN and TURN are the engine's**, for both roles: server-reflexive candidates from the
    `stun:` servers, relay candidates from the `turn:` servers over UDP *and TCP* (the
    rendezvous offers both), with TURN names resolved asynchronously instead of a blocking
    lookup on the transport thread. A native viewer now gathers relay candidates too.
  - **Every session ends in order**: a rebuild, `Transport` drop, `release_turn_allocations`
    (SIGTERM/SIGINT, re-exec) shut the session's driver down, which deletes its TURN
    allocations (Refresh with lifetime 0, RFC 8656 section 8) and waits up to 1 s for the
    answers before closing its sockets. Each session allocates its own relay; with the
    default port 0 every session binds fresh ports (a new 5-tuple), so the next Allocate is
    not refused with 437. `release_turn_allocations` now ends the transports (both roles)
    instead of leaving them running relay-less.
  - **Addresses**: one socket per local address instead of one wildcard socket. A wildcard
    `RMD_BIND` (the default) gathers on every interface's addresses, IPv4 and IPv6, chosen
    again for each session (RFC 8828 Mode 1: a viewer often reaches the host over a VPN or a
    second LAN), and never on loopback (RFC 8445 section 5.1.1.1; before, every IPv4 address
    including 127.0.0.1). A concrete IP gathers on that address only; a non-zero port pins
    every socket to it. The driver's interface monitor stays off: the host rebuilds the session
    itself on a network change.
  - **Both roles bundle every m= section on one transport** (`max-bundle`; RFC 8843, RFC
    9429 section 4.1.1): the data section of the host's initial offer is `a=bundle-only`.
    Under the engine's default `balanced` the video and the data section each had a
    transport, so the driver opened two sockets per address, which a pinned `RMD_BIND`
    port cannot hold ("no free port"), and gathered and allocated TURN twice.
    The bundle-only section is written in the form browsers accept (rtci
    `with_bundle_only_sections_in_browser_form`: ICE credentials and `a=rtcp-mux` in it):
    Chromium, Firefox and WebKit refuse the RFC 9143 form, so without it the web viewer
    could not take the host's offer.
  - Unchanged: mDNS stays off, ICE "failed" without end-of-candidates, SCTP's own congestion
    control for the data channel, the signalling messages.
  - Tests: the driver's tests run whole sessions on the driver's `MockRuntime` (virtual
    clock, in-memory network): video and data both ways, the wildcard address selection, and
    the TURN allocation advertised and released at each rebuild and on shutdown.
- **WebRTC engine upgraded from rtci 0.2.1 to rtci 0.6.1** (by way of 0.4.1 and 0.5.0). No API
  change was needed in the transport. What 0.6.x changes for RMD:
  - The host's `control` data channel opens (and takes messages) once its
    DATA_CHANNEL_OPEN is sent, a round trip before the viewer's ACK (RFC 8832 section 6;
    libwebrtc does the same). Messages sent that early still arrive in order, behind the OPEN.
  - Host candidates we add without a priority now get a unique local preference each
    (RFC 8445 section 5.1.2.1), in the order we add them; before, every host candidate
    carried the same priority.
  - The host's relayed packets (TURN ChannelData over UDP) go without padding, 0 to 3 bytes
    less each (RFC 8656 section 12.5; libwebrtc does the same, and coturn takes the
    datagram's length).
  What earlier upgrades changed:
  - A viewer whose connection attempt never gets through (every ICE check fails) is
    now given up after about 40 s instead of about 30 s, after which the host builds
    a fresh session as before. rtci 0.3.0 reports "failed" only once both sides have
    signalled end-of-candidates, which RMD's signaling does not carry; the transport
    turns on rtci's libwebrtc-style fallback (`with_ice_failed_without_end_of_candidates`),
    which fails the transport when the RFC 8863 PAC timer (39.5 s) runs out. A session
    that was connected and drops is still rebuilt at once.
  - On the wire, from the engine: an unsigned STUN/TURN 400 is ignored as RFC 8489
    asks, and mDNS/RTCP/SDP details follow the RFCs more closely. Our own TURN client
    (host relay, idle retry after a 437, release on exit) and our own STUN gathering
    are unchanged.
- **The vendored `third_party/webrtc-rs-rtc` submodule is gone**: a plain
  `git clone` builds; the engine comes from crates.io, locked by `Cargo.lock`.

## [0.8.3] - 2026-11-06

### Fixed
- **macOS host now wakes a sleeping display on connect — no more black/empty
  screen when the Mac's panel has idle-slept.** When a Mac host stayed awake but its
  display had idle-slept (DPMS off), the framebuffer was torn down and ScreenCaptureKit
  either dropped the display from `SCShareableContent` or delivered nothing, so a viewer
  connected successfully but saw no screen. On capture start the host now declares user
  activity to wake the panel, waits briefly for the framebuffer to come up, and holds a
  display-sleep assertion for the lifetime of the session (released on disconnect, so
  normal power management resumes when no one is connected). Implemented via the system
  `caffeinate` tool — no new dependency, macOS only; the Linux backend is unaffected.

## [0.8.2] - 2026-10-31

### Fixed
- **Capture matches the display's real aspect ratio — no more cropped/stretched
  screens.** The host configured capture to a fixed-aspect box (the `width`/`height`
  cap), so a non-16:9 panel (e.g. a 16:10 Retina display) was cropped or letterboxed,
  and pointer clicks landed off. The encode size is now fitted to each display's real
  aspect (bounded by the cap) and re-fitted on a display switch, so the screen is sent
  edge-to-edge and the normalized pointer mapping is correct; the encoder adopts the
  per-frame size.
- **Host no longer loses its TURN relay for a day at a time.** The relay-credential
  refresh restarted the host *before* expiry to re-fetch, but the `/api/ice` broker
  caches the ephemeral credential and only rotates it once lapsed — so the early
  re-fetch got the same near-expiry credential, tripped the "too soon" guard, and gave
  up permanently, leaving cross-NAT/browser viewers unable to hold a session (dropped
  at the ~31s ICE consent timeout) until a manual restart. The host now refreshes
  shortly *after* expiry and never gives up, with a per-process rate floor so a stuck
  timestamp can't cause a restart loop.
- **Host no longer leaks file descriptors on self-restart.** The DNS-wedge watchdog
  re-execs the process, but macOS kqueue/Mach-port fds are not close-on-exec, so each
  restart leaked a batch until a long-lived host hit `EMFILE` and could never recover.
  `restart_in_place` now closes inherited fds before the re-exec, and the generated
  launchd plist raises the fd soft limit to 8192 as a backstop.

### Changed
- README: dropped the hosted-relay sales pitch (it lives on the landing page); the repo
  README stays focused on the open core.

### Security
- **The device identity key is now encrypted at rest by default** via the OS keyring
  (macOS Keychain / Windows Credential Manager / Linux Secret Service). A headless host
  with no keyring available falls back to storing the key in plaintext (`0600`) with a
  loud warning — set `RMD_KEY_PASSPHRASE` or drop a `key.env` to encrypt there.
  `RMD_KEY_PASSPHRASE` / `key.env` still take priority when present, existing identities
  migrate in place on first run, and an identity is **never** regenerated on a decrypt
  failure (it fails loudly instead of silently rotating your device id). **Note:** on
  macOS the Keychain entry is bound to the binary's code signature, so a
  rebuilt/reinstalled `rmdd` prompts once to re-authorize (GUI); stable code signing
  avoids repeated prompts.
- **The signaling relay is now scoped to the sender's account and rate-limited per
  socket**, preventing cross-account presence probing and flooding in multi-tenant
  deployments.
- **`view_only` is now enforced on the host** (input injection is suppressed on the host
  side), not just hidden in the viewer UI.
- **The native ICE client sends the device token via `Authorization: Bearer`** instead of
  the URL query string, keeping it out of proxy and access logs.
- Updated `rustls`→0.23.46, `rustls-webpki`→0.103.16, `webpki-roots`→1.0.11,
  `tokio`→1.54.1, and `clipboard-win`→5.4.3 to clear the 2026 TLS/tokio advisories
  (RUSTSEC-2026-0285 / -0346 / -0348 / -0349 / -0382 / -0381 / -0386).

## [0.8.1] - 2026-08-14

### Fixed
- **Lock-gated capture no longer intermittently hangs on connect.** In system
  mode the agent unlocked the session, waited a fixed 500 ms, then started
  capture — but gnome-shell can take longer than that to dismiss the lock shield
  (notably with the monitor unplugged / a cold display), so mutter still reported
  the session locked and refused ScreenCast (`Session creation inhibited`). With
  no retry the session stayed hung, and replugging the monitor didn't recover it.
  The agent now re-issues the unlock and **polls `LockedHint` until the session is
  actually unlocked**, then **retries `resume()` until capture starts**, closing
  the race deterministically.

## [0.8.0] - 2026-08-14

### Added
- **System mode: unattended remote login + seamless session handover (opt-in).**
  A new `rmdd setup-linux system` installs a **broker/agent split**: a broker system
  service (dedicated non-root `rmd` user) owns the network (WebRTC + rendezvous +
  identity/token) and input injection, while a per-session **agent** captures+encodes
  the screen and streams it to the broker over a local Unix socket (`rmd-ipc`, a new
  crate). The broker keeps the viewer's connection alive as agents come and go, so
  login is a **seamless handover**. The agent auto-detects its capture backend from
  the session it runs in (GNOME/mutter, X11, Plasma/portal). New daemon verbs
  `rmdd broker` and `rmdd agent` (Linux). The existing single per-user service is
  unchanged and remains the default; system mode is entirely opt-in.
- **Lock-gated auto-login (secure unattended access).** The GDM login screen can't be
  captured (mutter inhibits ScreenCast behind the lock shield — it needs the privileged
  RemoteDesktop handover API). Instead, system mode enables GDM **auto-login** but the
  agent keeps the session **locked**: an authenticated remote viewer unlocks it
  passwordlessly (via `loginctl`, as the session's own user) and it re-locks on
  disconnect, while an idle-inhibitor prevents mid-session relock. Local/physical access
  still always requires the account password (PAM). More secure than plain auto-login.
  Caveats (see README-LINUX.md): a brief unlocked window at boot before the first lock
  (use manual login if physically threatened); the auto-login keyring stays locked.
- **`RMD_STATE_DIR`** overrides the state/secret directory (identity.key, settings.enc,
  token, authorized_keys), used by the broker to read from `/var/lib/rmd` instead of a
  per-user home. Unified the four secret paths onto one resolver.

## [0.7.1] - 2026-08-13

### Fixed
- **Host service now starts in the graphical session, not at boot — fixes capture
  falling back to a broken X11 path after a reboot.** `rmdd enable` generated a
  systemd user unit `WantedBy=default.target`, so the daemon launched at boot,
  *before* GNOME imports `WAYLAND_DISPLAY` / `XDG_CURRENT_DESKTOP` /
  `XDG_SESSION_TYPE` into the user environment. Running with a stale env it failed
  to detect GNOME/Wayland and fell back to the X11 capture backend, which then died
  with "Authorization required" (no valid X cookie) — the viewer connected over
  WebRTC but got no picture. The generated unit is now `WantedBy=graphical-session.target`
  (+ `PartOf=`), so the daemon inherits the compositor's environment on every login
  and picks the mutter backend. An explicit-X-server deployment (headless
  `DISPLAY=:99` Xvfb) still gets a `default.target` unit. `rmdd enable` also now
  disables the old unit first, so upgrading from a `default.target` install removes
  the stale `WantedBy` symlink instead of double-starting at boot. The generated
  unit also gains the `EnvironmentFile=-…/key.env` line the daemon documents relying
  on. The `deploy/service/rmd-host.service` template got the same treatment.

## [0.7.0] - 2026-08-12

### Added
- **Native GNOME Wayland capture with no consent prompt.** A new capture backend
  drives mutter's private `org.gnome.Mutter.ScreenCast` D-Bus API directly (the
  same interface `gnome-remote-desktop` uses) instead of the xdg-desktop-portal.
  On GNOME this means **no "share your screen" prompt at all**, and the session is
  bound to our connection so an explicit `Session.Stop` on disconnect tears it
  down cleanly — the "screen is being shared" indicator now reflects reality (on
  only while a viewer is connected) instead of lingering (portal bug #508). The
  capture backend is chosen per session: X11 → XGetImage, **GNOME Wayland →
  mutter-direct**, other Wayland (KDE, wlroots) → the portal. `XDG_CURRENT_DESKTOP`
  drives the pick; `RMD_WAYLAND_BACKEND=portal|mutter` and `RMD_FORCE_X11=1`
  override.
- **Native input on every Wayland compositor via uinput.** A new input backend
  creates a `/dev/uinput` kernel virtual pointer+keyboard, so injected input
  reaches **native-Wayland windows** (the XTEST/XWayland path could not) and works
  identically on X11, GNOME, KDE, and wlroots. It's preferred automatically, with
  XTEST as the fallback (`RMD_INPUT=uinput|xtest` overrides). `/dev/uinput` needs
  one-time access, granted by the new **`rmdd setup-linux input`** verb (installs a
  udev rule via sudo — the only step that needs root; the daemon stays
  unprivileged); the Linux installer runs it automatically.
- **`rmdd setup-linux` — one-command machine setup for headless remote access.**
  Folds in the old `setup-input` (kept as a hidden alias) and adds a **display**
  half: `rmdd setup-linux display` makes the desktop survive a monitor unplug by
  forcing the real connector — it captures the panel's EDID into `/lib/firmware`
  and adds `drm.edid_firmware=…` + `video=<conn>:<mode>e` kernel parameters to the
  bootloader (idempotent, with a timestamped backup; refreshes the initramfs when
  the DRM driver is early-KMS). On a truly headless box (no connectors) it arms a
  VKMS virtual display instead. It never reboots — it prints a "verify remote
  access first, then reboot" notice, since the app (not a human) owns the machine
  config but the operator owns the timing. `rmdd setup-linux` with no target does
  both halves; the installer runs `input` automatically and `display` only when
  `RMD_SETUP_DISPLAY=1` (it needs a reboot).
- **Multi-monitor absolute input mapping.** On a multi-head host, injected pointer
  coordinates are now mapped through the captured output's rectangle within the
  desktop bounding box (read from mutter's `DisplayConfig`), so clicks land on the
  right monitor instead of being stretched across the whole desktop.
  `RMD_INPUT_MONITOR_RECT=ox,oy,mw,mh,dw,dh` overrides the auto-detected geometry.
- **Configurable Wayland capture source** — `rmdd set capture_source monitor|virtual`:
  `monitor` (default) mirrors the real display; `virtual` records a headless
  virtual monitor that survives with no physical display.

### Added (continued)
- **Device tokens refresh themselves — no more daily "can't connect" from an
  expired token.** A long-running host whose rendezvous bearer token expires (or
  is rotated) previously 401'd forever until someone ran `rmdd set token` by hand;
  it had no way to re-mint one (that needed the account password, which the daemon
  doesn't hold). rmdd now re-mints its token by proving possession of its device
  **identity key** to a new `POST /api/token/refresh` endpoint (signs
  `tag ‖ public_key ‖ timestamp`; the server verifies against the key the device
  registered under), then persists the fresh token to the encrypted settings
  store. It kicks in automatically on a 401 from either the signaling WebSocket or
  the ICE fetch, so the host recovers on its own. Backward-compatible: against a
  rendezvous that lacks the endpoint the refresh simply no-ops (falls back to
  today's manual reset). **Requires deploying the updated rendezvous server** for
  auto-refresh to take effect.

### Security
- **`identity.key` is now written atomically** (unique temp + fsync + rename) and
  created `0600` from the first byte via `O_EXCL`, so a crash or power loss can no
  longer corrupt or truncate the device identity, and the key is never briefly
  world-readable — including on the legacy-plaintext → encrypted upgrade path. The
  encrypted settings store uses the same path.
- **Argon2id parameters for the wrapped identity key are pinned explicitly**
  (matching the values shipped with the `ORK1` format) instead of tracking the
  crate default, so a future dependency bump can never lock an existing encrypted
  key out.
- **Connection-password brute force is throttled per connection** — after a few
  wrong passwords a viewer is locked out for an escalating, capped window (reset on
  the correct password). In password-only mode the password is the sole gate, so
  this closes unlimited on-connection guessing.
- **`key.env` parsing hardened** — tolerates a leading `export ` and single/double
  quotes, and preserves whitespace inside a quoted passphrase verbatim instead of
  trimming it; the passphrase is now held in zeroizing buffers. A concurrent
  `rmdd set` and the host's automatic restore-token refresh are serialized with an
  advisory lock so neither silently clobbers the other.

### Fixed
- **No more stuck keys/buttons across sessions.** A key or mouse button held down
  when the viewer disconnects is now released on the host (uinput and XTEST track
  what's down and release it on disconnect), so nothing leaks — stuck — into the
  desktop or the next session.
- **Capture teardown can't wedge the "screen is being shared" indicator.** The
  mutter ScreenCast handshake is now bounded by a timeout and races an early
  shutdown, so a stream that never starts can't block the D-Bus thread forever
  (leaving the session — and the indicator — lit after the peer is gone); teardown
  is guaranteed on every exit path.
- **Headless capture fails with an actionable error instead of a bare message.**
  When no monitor connector is available (unplugged / headless boot) the host now
  points at `rmdd setup-linux display` and `rmdd set capture_source virtual`
  instead of "could not determine a monitor connector"; the daemon stays healthy
  and reconnects once a display returns.
- **Mid-session source loss no longer freezes the stream.** The PipeWire capture
  loop now exits on a stream error or a mid-session disconnect (e.g. the monitor
  unplugged), and when the frame sink closes — instead of spinning idle. The X11
  backend now bounds a persistently failing connection rather than warn-looping
  forever, and can no longer panic if its screen index vanishes on reconnect.
- **Portal ScreenCast sessions are always closed on error** (KDE/wlroots path): a
  `select_sources`/`start` failure after the session exists now closes it, so a
  failed handshake can't leak a lit portal session (xdg-desktop-portal#508).
- **mutter → portal capture fallback.** If a session is detected as GNOME but the
  private `org.gnome.Mutter.ScreenCast` API isn't actually available, capture now
  falls back to the xdg-desktop-portal backend instead of failing outright.
- **Scroll and drag fixed.** Wheel events now carry real magnitude plus a
  high-resolution companion (proportional, smooth fast-scroll) instead of one
  notch per event; a button release no longer teleports the pointer to the
  top-left corner when the viewer sends zero coordinates, so drag-and-drop and
  drag-select work.
- **X11 capture honors the configured `width`/`height`** — the X11 backend now
  area-downscales to the configured encode size (aspect-preserving, never
  upscaling), matching the macOS and Wayland backends; previously `RMD_WIDTH`/
  `RMD_HEIGHT` were silently ignored on X11 (streamed at native resolution).
- **Unknown `rmdd` subcommands now error** with a usage hint instead of silently
  starting the daemon.
- **Wayland portal backend hardened** (used for KDE/wlroots): capture start is
  non-blocking so a slow/interactive portal can't wedge the session or break
  reconnects; the ScreenCast session is explicitly closed on disconnect; and the
  portal restore token is persisted so re-grants don't re-prompt.
- **`rmdd` CLI works with an encrypted identity key** — the CLI now reads
  `RMD_KEY_PASSPHRASE` from `~/.config/rmd/key.env` (as the service does via its
  systemd `EnvironmentFile`), so `rmdd set/list` no longer fail with "identity is
  encrypted" from a plain shell.
- **Host no longer gets stranded relay-less.** rmdd fetched its TURN/ICE
  credentials from the rendezvous exactly once at startup and allocated the relay
  candidate from them for its whole lifetime — so a single transient failure at
  startup (a reboot racing the rendezvous, a briefly-wedged macOS DNS resolver, a
  Cloudflare 5xx) left the host connected but with **no relay**, and cross-NAT
  viewers couldn't connect until someone restarted it. Now:
  - the startup ICE fetch **retries with backoff** for a bounded window
    (`RMD_ICE_FETCH_MAX_WAIT`, default 120s) instead of giving up after one try; and
  - a background task **refreshes the credential** before it expires (parsed from
    the coturn `<expiry>:<id>` username) by restarting the host in place — only while
    no session is active — since the relay is allocated once and never renewed. This
    also fixes hosts silently losing their relay after `RMD_TURN_TTL`.

## [0.6.2] - 2026-08-12

### Fixed
- **Wayland restore token now persists reliably — capture stays headless across
  restarts/reboots.** With the non-blocking capture start (0.6.1) the portal grant
  resolves *after* `resume()`, so the token wasn't available at the old save point
  and the host re-prompted on every connect (requiring a monitor to approve). The
  host now captures the token on disconnect (`pause()`), once the grant has
  resolved, and writes it to the encrypted settings store. After the one-time
  consent, every later connect — and every connect after a reboot — re-grants with
  no prompt.

## [0.6.1] - 2026-08-12

### Added
- **Wayland capture reuses the portal grant (headless after first approval).** The
  xdg-desktop-portal ScreenCast session now requests `PersistMode::ExplicitlyRevoked`
  and stores/reuses the returned restore token (`screencast_restore_token`, kept in
  the encrypted settings store), so after the one-time "share your screen" approval
  the host re-grants screen capture on every later connect with no prompt.

### Fixed
- **Wayland capture no longer wedges the session or breaks reconnects.** Capture
  start is now non-blocking: the host authorizes the viewer and sends its
  `HelloAck` immediately, bringing the portal handshake + PipeWire stream up on
  background threads, and session teardown no longer joins those threads. A slow or
  interactive portal (or a prior grant that hadn't been released yet) can no longer
  block the session handshake — previously the second connect after a refresh hung
  at "awaiting authorization" until the service was restarted.
- Clarified the unattended-access startup log: a password-gated host now reports
  that access is gated by the connection password (info) instead of the misleading
  "any viewer completing the handshake is accepted" (warn). Enforcement unchanged.

## [0.6.0] - 2026-08-11

### Added
- **Native Wayland screen capture (PipeWire + xdg-desktop-portal).** On a real
  Wayland session the X11 backend can't see the desktop: GNOME runs XWayland
  rootless, so the root window has no backing pixmap and `XGetImage` on it fails
  `BadMatch` on *every* frame (even a 1×1 grab) — viewers connected to a blank
  screen. `rmdd` now captures through the `org.freedesktop.portal.ScreenCast`
  interface (`ashpd`), negotiating a PipeWire stream and reading CPU-mapped
  BGRA/BGRx/RGBA/RGBx frames (`pipewire`/`libspa`) into the existing codec path.
  The backend is chosen automatically when `WAYLAND_DISPLAY` is set (force the old
  path with `RMD_FORCE_X11=1`). The compositor shows a one-time "share your
  screen" consent prompt per session (a saved restore-token to suppress the repeat
  prompt is not yet wired up). **Building on Linux now also requires**
  `libpipewire-0.3-dev`, `libspa-0.2-dev`, and `clang` (see `.github/workflows/ci.yml`).

### Fixed
- **X11 capture survives a mid-session resolution change.** The X11 backend read
  the root dimensions once from the connection-setup snapshot and never refreshed
  them, so any RandR resize (or an XWayland root resized right after connect) left
  every `XGetImage` requesting an out-of-bounds rectangle — `BadMatch` on every
  frame, with no recovery. Capture now reads the live root geometry via
  `GetGeometry` at start and re-queries it on error, self-healing on resize.
- **Direct pairing no longer races on the first frame.** The `/pair` relay is a
  blind mailbox that only forwards between peers currently in the room, and it
  emits `{"peer":"joined"}` once both are present — but the pairing client sent its
  first SPAKE2 `Hello` immediately on connect, before the peer had necessarily
  joined. When both devices connected concurrently, one side's `Hello` could be
  dropped into an empty room, deadlocking both until timeout (observed as an
  intermittent CI hang in `two_devices_pair_over_the_stateless_relay`). The client
  now waits for the join signal before its first send. Added a staggered-join
  regression test bounded by a timeout so any recurrence fails fast.

## [0.5.0] - 2026-08-03

### Security
- **Host fails closed on an open relay.** A `rmdd` reachable through a rendezvous
  (internet-reachable) with no access control whatsoever — no connect password, no
  authorized-keys list, and `RMD_REQUIRE_AUTH` unset — now refuses to serve instead of
  accepting any peer that completes the handshake. Previously the only barrier was
  secrecy of the `device_id`, which the system does not treat as a secret. The daemon
  logs an actionable message and parks (it won't restart-loop under a supervisor); set a
  connect password, an authorized-keys entry, or `RMD_REQUIRE_AUTH` — or opt into an
  open host explicitly with `RMD_ALLOW_OPEN_RELAY=1`. LAN/dev signaling is unaffected.
  The `HostConfig` library default also flips to `require_authorization: true` so
  embedders fail closed by default.
- **Login timing no longer leaks whether a username exists.** `authenticate_user` now
  runs a dummy Argon2 verify on the unknown-username path, so an unknown user costs the
  same work as a known user with a wrong password (closes a low-severity account
  enumeration side channel).

## [0.4.0] - 2026-07-28

### Security
- **Web viewer now requires a live login to connect.** The browser no longer holds
  a durable, self-authenticating viewer device token. Connecting authenticates with
  the console **session** (proof of an active login), which the viewer page receives
  via `sessionStorage` — never the URL. A pasted/leaked `/app/?host=…` link, or the
  same link opened in a new/incognito window, lands on the sign-in screen instead of
  connecting. The session mints a one-time `/ws` ticket and authenticates `/api/ice`
  via the `Authorization` header, so no bearer credential ever rides in a request URL
  (out of access logs / `Referer`). Host daemons (`rmdd`), the native viewer, and
  tenant member JWTs are unaffected.
- `POST /api/login` mints a session token for password sign-in (mirroring passkey
  login), so the console holds a revocable session regardless of sign-in method and
  the raw password never becomes a connection credential.

## [0.3.2] - 2026-07-25

### Changed
- **`/ws` ticket TTL raised 30s → 120s, and made configurable** via
  `RMD_WS_TICKET_TTL` (whole seconds, clamped to 5..=3600). Tickets are still
  single-use. 30s was too tight for third-party integrations that mint a ticket
  server-side and relay it (server→server→browser), and for mobile/backgrounded
  tabs that only finish the `/ws` handshake after a push-wake — the ticket could
  expire before redeem, producing intermittent `auth-fail` on an otherwise valid
  ticket. The first-party viewer (mint-then-connect in one tick) is unaffected.

## [0.3.1] - 2026-07-21

### Added
- **Passkeys (WebAuthn) for the web console** — behind a default-off `passkeys`
  Cargo feature so the default self-host build stays lean (webauthn-rs pulls
  OpenSSL); enable with `--features passkeys`. A signed-in user can add a passkey
  ("Add passkey" in the console) and then sign in **passwordless** ("Sign in with a
  passkey"). A verified assertion mints an opaque, hashed **console session token**
  (new `user_sessions` table) that the device-management endpoints accept as
  `Authorization: Bearer` alongside HTTP Basic — so both sign-in methods work
  everywhere. Registered passkeys live in `webauthn_credentials` (migration `0003`).
  Active only when `RMD_RZ_WEBAUTHN_RP_ID` + `RMD_RZ_WEBAUTHN_ORIGIN` are set;
  unset ⇒ the routes 404 and nothing changes.

## [0.3.0] - 2026-07-20

### Changed
- **Adopt Rust edition 2024** across the workspace (`rust-version` → 1.85). Mechanical
  migration (`cargo fix --edition` + the 2024 rustfmt style edition — mostly import
  reordering); no behavior change.

### Added
- **Pluggable credential resolution + session-observer seams** (for paid/plugin builds;
  the open build is unchanged). The device-facing endpoints (`/api/ice`,
  `/api/ws-ticket`, `/ws`) now resolve a presented bearer via an injectable
  `CredentialResolver` on `AppState` (default `DeviceTokenResolver` = today's
  device-token lookup, byte-for-byte), so a plugin can additionally accept other
  credentials (e.g. tenant-signed member JWTs) without forking the core. A
  `ResolvedCredential { user_id, signaling_id }` carries both the entitlement key and
  the signaling address, and the `/ws` ticket now stores it. Added an optional
  `SessionObserver` (connect/disconnect) and `Hub::is_online` / `Hub::online_peers`
  so a plugin can surface live-session activity. Existing device-token clients are
  unaffected.

## [0.2.18] - 2026-07-15

### Added
- **On-screen keyboard: 🎤 dictation (speech-to-text).** A mic key runs the browser's
  Web Speech API and types the recognized text to the host over the encrypted data
  channel. Whether recognition is on-device is browser-decided (Safari/iOS uses the OS
  dictation; Chrome streams to Google). The key hides itself where the API is absent.
- **On-screen keyboard: double-tap space → ". "** (delete the trailing space, type a
  period + space), matching iOS/Android behavior.
- **On-screen keyboard: hold-to-repeat.** Holding a non-modifier key (character keys
  and named-code keys like **Backspace** / arrows / space) now auto-repeats after a
  short delay, like a hardware keyboard. Modifiers, caps-lock, layer toggles and the
  Ctrl-Alt-Del combo never repeat; releasing (pointerup/cancel) stops it.

### Fixed
- **Switching the connecting device no longer hangs the first attempt.** Moving from
  one viewer (e.g. desktop) to another (e.g. phone) on the same host used to stall until
  a manual retry: the host is a single-peer state machine, and the newcomer either got
  nothing on its first announce or got replayed the *previous* viewer's stale offer,
  forcing a fragile rebuild dance that only recovered after the old peer connection hit
  its ICE timeout. The host now detects a genuine device switch and mints a **fresh**
  offer for the newcomer (full rebuild), completing in one clean offer/answer. A second
  device connecting while one is active is a clean **takeover** (newest wins).
- **Password entry no longer kills the connection.** The web-viewer asked for the
  connection password with a synchronous `window.prompt()`, which **freezes the JS
  event loop** — stopping WebRTC's ICE consent-keepalives and dropping the (relay)
  connection mid-authentication (endless "checking password…" / reconnect churn on
  mobile). Replaced with a non-blocking in-page modal, so the connection stays alive
  while you type. The password field now also auto-focuses (deferred a tick past the
  show, so the caret — and the mobile soft-keyboard — land immediately).
- **Three-finger scroll (and mouse wheel) now respect the view rotation.** The scroll
  delta was sent in raw screen space, so in a rotated view (landscape) it scrolled the
  wrong axis — portrait (no rotation) worked by luck. It's now rotated into host space
  with the same transform `norm()` applies to cursor/tap positions.

### Changed
- **Web-viewer: the header stays a fixed top bar in every orientation.** Rotating the
  view (esp. the 180° flip) no longer moves the toolbar to the opposite edge or rotates
  its controls — only the video, cursor, gestures and on-screen keyboard rotate; the
  app frame stays put. The flipped-portrait video now fills the area below the header,
  rotated in place.
- **Web-viewer header no longer fades** (it stayed at 20% opacity when idle). It's now
  always solid, so the zoomed video is cleanly cut off at the safe area below it and
  never appears to bleed under the notch / status bar.
- **Web-viewer keeps the session alive when the page loses focus.** Backgrounding a
  tab / switching apps no longer tears the connection down (it did before, which on
  desktop killed a perfectly good session and on mobile — where `visibilitychange`
  fires constantly — cycled reconnects and re-prompted the connection password). The
  session now stays connected through a blur; auto-reconnect happens **only on
  regaining focus** when the session isn't already healthy.

## [0.2.17] - 2026-07-14

### Security (rendezvous)
Full hardening pass on the rendezvous TURN-credential broker (from a security audit),
so it can safely front first-party apps as a shared STUN/TURN service:

- **Trusted-proxy client IP.** The real client IP (for the rate limiter + auth-failure
  logging) is now taken **only** from a configured `RMD_TRUSTED_PROXY_HEADER`
  (e.g. `cf-connecting-ip`); a client-supplied `X-Forwarded-For` can no longer forge
  the IP to dodge limits or poison fail2ban. Unset ⇒ socket-peer only.
- **Real per-client rate limiting.** `tower_governor` now keys on the trust-resolved
  client IP instead of the ingress-proxy IP (which had collapsed every request into one
  global bucket).
- **Tokens out of URLs.** `GET /api/ice` accepts `Authorization: Bearer` (the `?token=`
  query is a deprecated fallback), and `/ws` accepts a short-lived single-use ticket
  from `GET /api/ws-ticket`, so long-lived bearer tokens stop leaking into proxy/access
  logs and `Referer`.
- **First-account land-grab closed.** `RMD_RZ_BOOTSTRAP_TOKEN` gates first-account
  creation (and provisioning while signup is closed); without it the empty-table
  bootstrap no longer lets a stranger claim the instance.
- **Argon2 DoS bounded.** Password verification runs under a small concurrency semaphore
  on the blocking pool, so an auth-endpoint flood can't OOM/peg a small VPS.
- **TURN credentials are user-bound + short-lived.** Minted username is now
  `<expiry>:<user_id>` (was a shared constant) with a **600s** default TTL (`RMD_TURN_TTL`),
  and `/api/ice` reuses a cached live credential per user rather than minting unbounded
  shareable creds.
- **Device tokens expire + rotate.** New tokens get a default **90-day** expiry
  (`RMD_RZ_TOKEN_TTL`, `0` = none); re-registering a device invalidates its prior tokens.

Backward compatible: existing clients keep working via the `?token=` fallbacks.

### Security (coturn deployment)
- Documented + shipped a coturn lockdown: **`--denied-peer-ip`** for RFC1918 / loopback /
  link-local (incl. the `169.254.169.254` cloud-metadata address) / multicast / CGNAT +
  IPv6 ULA/link-local (closes the open-relay / SSRF hole), and coturn-native
  **`--unauthorized-ratelimit`** to throttle credential-guessing floods per source IP.

## [0.2.16] - 2026-07-14

### Fixed
- **Host no longer wedges into a permanently unreachable state after a network blip.**
  The rendezvous reconnect loop called `connect_async` with no timeout. On macOS a
  network interruption can leave the system resolver wedged, so the `getaddrinfo`
  inside that connect blocks *forever* without ever erroring — the loop hung on a
  single `.await`, and the existing "unreachable too long" watchdog (which only runs
  when a connect *returns a failure*) never fired. The host stayed alive but dark: no
  viewer could reach it, and only a manual restart cleared it. Each connect attempt is
  now bounded by a **15s timeout**, so a wedged resolver counts as a normal failure
  that feeds the watchdog, which then re-execs in place for a fresh resolver.
- **Dead half-open rendezvous sockets are now detected.** If the connection silently
  went away (peer/NAT dropped with no RST), the read side could block for minutes
  before the OS surfaced a write error. A **90s liveness deadline** — no inbound frame,
  not even a keepalive pong — now tears the socket down and reconnects promptly.

### Changed
- Web-viewer touch polish: three-finger scroll is **3× faster** (1:1 felt sluggish);
  the local cursor **re-orients immediately when the view is rotated** (previously it
  waited for the next mouse move); and a gesture that has ever had 3+ fingers no longer
  lurches the pinch-zoom during its transient two-finger phases.

### Documentation
- README gains a **Configuration** section documenting every host/viewer environment
  variable and its `rmdd set` settings-store key. Notably `RMD_BIND`: on a
  firewalled/public host, pin the transport UDP port and open it — a random ephemeral
  port is blocked, which forces ICE onto the (flaky) relay instead of a direct path.

## [0.2.15] - 2026-07-13

### Added
- **Daemon management built into `rmdd`.** `rmdd enable | disable | status | start |
  stop | restart | log [-f]` manage the host as a background service via the
  platform init system — **systemd `--user`** on Linux, a **launchd** agent on
  macOS — all per-user (no sudo). The generated unit runs bare `rmdd`, which reads
  its config from the encrypted settings store, so **no token is ever written into a
  unit file or plist**. `rmdd log` tails `journalctl --user -u rmd-host` (Linux) or
  the agent log (macOS). The installer gains an optional prompt (or `RMD_SERVICE=1`)
  that sets this up by delegating to `rmdd enable`.
- On Linux the generated unit captures the caller's `DISPLAY` (so `DISPLAY=:99 rmdd
  enable` targets a headless Xvfb), enables lingering (starts at boot, survives
  logout), and uses `Restart=always`.

### Changed
- **An unconfigured daemon no longer exits — it idles.** Previously a host missing
  its rendezvous URL / device token exited with an error, which **restart-looped**
  under a supervisor. It now logs the exact `rmdd set …` steps and parks (no busy
  loop) until the service is stopped, so enabling the service before configuring it
  is safe. (Dev LAN mode via `RMD_SIGNAL_ADDR` is unchanged.)

### Fixed
- **Reliable rapid cross-NAT reconnects.** The TURN relay was re-allocated on every
  session rebuild, but a second Allocate on the same socket 5-tuple is rejected by
  coturn (Allocation Mismatch) while the previous allocation lingers, dropping
  reconnects to relay-less (which fails on symmetric NAT). The relay is now allocated
  once for the socket's lifetime and re-advertised per session; reconnects also skip
  the ~4s Allocate handshake.
- **Lag-free cursor.** The host now drops the OS cursor from the captured video when
  the viewer advertises it renders its own (`FEATURE_CLIENT_CURSOR` in the Hello), so
  the pointer isn't subject to the encode → jitter-buffer → decode pipeline. The
  web-viewer draws a local pointer that tracks touch instantly and rotates with the
  video. (Client half already deployed to `/app`.)

## [0.2.14] - 2026-07-13

### Fixed
- **Host now allocates its own TURN relay candidate — reliable cross-NAT
  connections.** The sans-IO `rtc` fork has no TURN client, and the host's manual
  candidate gather only produced `host` + `srflx` candidates (it skipped `turn:`
  URLs, assuming "ICE handles it" — it doesn't). So a viewer behind symmetric NAT /
  CGNAT had no reachable path: the host's srflx mapping wouldn't accept the viewer
  relay's inbound and there was no host-side relay to fall back on, which showed up
  as the host being **available but every connect spinning forever** (worst on
  cellular). The host now drives an `rtc-turn` client on its transport socket:
  Allocate on coturn → advertise a `relay` candidate → transparently frame media to
  peers that need the relay (with coturn permissions), refreshing the allocation for
  the session. Additive and regression-safe: outbound stays direct by default and
  only routes through the relay for a peer once relayed data is actually received,
  so a working host/srflx path is untouched. A failed/absent allocation just runs
  relay-less as before.

## [0.2.13] - 2026-07-13

### Fixed
- **Host now answers the viewer's keyframe requests, so a lost frame recovers
  immediately instead of staying stale.** After packet loss the browser sends an
  RTCP Picture Loss Indication (PLI/FIR) asking for a fresh keyframe, but the host
  ignored all incoming RTCP — so when the *last* frame of a burst was lost and
  couldn't be repaired by NACK retransmission, the viewer showed a stale frame
  (out of sync with the real screen) until the next periodic keyframe (~2s later).
  The host now decodes PLI/FIR and forces an IDR right away. This is worst at the
  start of a session (loss is highest before congestion control converges), which
  matches the "dropped last update, smooths out over time" symptom. Requests
  coalesce through the existing swap-once keyframe flag, so sustained loss can't
  cause a keyframe storm.

## [0.2.12] - 2026-07-13

### Changed
- **DNS-wedge watchdog now self-recovers instead of just exiting.** When the host
  can't reach the rendezvous for 150s with no active session (the wedged-resolver
  case), it now **re-execs itself in place** (`exec`, same PID) to get a fresh DNS
  resolver, rather than `exit(1)` and relying on a launchd/systemd `KeepAlive`
  supervisor. So a host started **by hand** (e.g. a clamshell Mac) recovers on its
  own instead of going dark. Still supervisor-friendly — re-exec keeps the same PID,
  so it won't double-launch under `KeepAlive`. Falls back to `exit(1)` only if
  `exec` fails.

## [0.2.11] - 2026-07-11

### Fixed
- **Shift no longer leaks onto the key after a shifted one (macOS host).** The Mac
  input injector only set the `CGEvent` modifier flags when `modifiers != 0`; because
  a fresh `CGEvent` inherits the current modifier state, a shifted key (e.g. a
  one-shot Shift) left its Shift flag on the *next* key, which had `modifiers == 0`
  and therefore skipped `set_flags` entirely — so "Shift then a" then "b" produced
  "Ab" on the client but "AB" on the host. The injector now always writes the exact
  per-event flags (empty when there are no modifiers), so each key carries only its
  own modifiers. (Linux/X11 drives modifiers via separate key events and is
  unaffected here; making the web-viewer's bitmask work on X11 is a separate item.)

## [0.2.10] - 2026-07-11

Host resilience: recover from a wedged system DNS resolver.

### Fixed
- **Host no longer goes dark until manually restarted after a network blip.** On a
  long-running macOS host, a transient network event can permanently wedge the
  process's system DNS resolver (`getaddrinfo` returns "nodename nor servname" for
  hours, even though the network is fine and a fresh process resolves instantly), so
  the daemon stays alive but unreachable and no viewer can connect. The rendezvous
  client now runs a watchdog: if it can't reach the rendezvous for 150s **and no
  viewer session is active**, it exits so the supervisor (launchd/systemd
  `KeepAlive`) relaunches it with a clean resolver. A live peer-to-peer session is
  never torn down (the guard skips the restart while a session is active), and
  viewers never self-restart.

## [0.2.9] - 2026-07-10

Phone-control round 1: host-side pinch-zoom and drag-select for the browser viewer.

### Added
- **Pinch-to-zoom now magnifies the real desktop, host-side.** The browser no longer
  pinch-zooms its own (blurry) rendering of the video. Instead a two-finger pinch/pan
  sends the host a crop rectangle (`SetZoom`); `rmdd` crops that region of the captured
  screen and scales it back to full frame before encoding, so you get a crisp,
  re-encoded zoom of the actual screen. The host applies the *same* rectangle to remap
  pointer coordinates, so taps land accurately inside the zoomed region and cursor
  motion gets finer the more you zoom — built for hitting small targets on a big screen
  from a phone. Two fingers zoom (pinch) and pan (drag) together; pinch back out to
  return to the full screen. (Protocol MINOR 7; older hosts ignore `SetZoom`.)
- **Drag-select / drag-and-drop from touch.** A one-finger long-press (default) or
  double-tap-and-hold arms a left-button-down that's held through the drag and released
  on lift — so you can select text and drag on the remote desktop. The trigger is
  user-selectable from a new toolbar toggle (LP / 2T) and persists across sessions.

### Changed
- The browser viewer now captures **every** touch on the video (`touch-action:none`,
  non-zoomable viewport): all one/two/three-finger gestures are handled in-app rather
  than partly by the browser. Existing gestures are unchanged — one-finger tap/drag
  (left-click / move cursor), quick two-finger tap (right-click), three-finger swipe
  (scroll).

## [0.2.8] - 2026-07-10

Reconnect-stability release, plus browser-viewer polish.

### Fixed
- **Host no longer deadlocks on reconnect after idle.** When a backgrounded viewer's
  browser rebuilt its PeerConnection and re-announced, the rendezvous replayed the
  host's cached offer; the viewer answered, but the host's connection was already
  past `have-local-offer`, so it failed with `set remote answer: from stable
  applying false answer` and stalled forever. The host now rebuilds with a fresh
  offer (new ICE/DTLS credentials) on a post-negotiation answer — mirroring the
  viewer's existing second-offer path — so idle reconnects complete cleanly.
- **Browser viewer keeps video pinned to the live edge.** WebRTC playout latency no
  longer creeps up over a session (or after a background/resume): the receiver is
  asked to keep its buffer minimal, and a once-a-second monitor drains any
  accumulated jitter-buffer delay by briefly speeding playback — frames are never
  dropped, playback catches back up to live.
- **On-screen keyboard and video sit correctly in rotated views.** Both are kept
  below the fixed header and the keyboard is sized to the video's rendered width, so
  the keys no longer slide under the toolbar or off-centre.
- **Swipe typing surfaces rare-but-real words** (e.g. "pig"): the frequency prior was
  softened and the suggestion list widened so a clean gesture for an uncommon word
  isn't buried by common look-alikes.

## [0.2.7] - 2026-07-09

Mobile browser-viewer overhaul, and a fix for unbounded video latency.

### Added
- **Full on-screen keyboard in the browser viewer.** A rendered QWERTY + symbols
  layer with sticky modifiers (Ctrl/Alt/Super/Shift), Esc/Tab/arrows/Ctrl-Alt-Del,
  and per-key press feedback (click sound + haptic + flash). It **rotates with the
  view** (the OS keyboard can't) and follows the system light/dark theme.
- **Touch gestures (trackpad semantics) in the browser viewer.** A one-finger
  drag moves the cursor by a relative delta; a one-finger tap left-clicks in
  place; a quick two-finger tap right-clicks; a three-finger swipe scrolls; and a
  two-finger pinch zooms the view.
- **Auto-reconnect in the browser viewer.** A backgrounded phone that drops the
  media/socket now rebuilds the session on resume instead of freezing until
  refreshed.
- **`rmdd set fps|width|height|bitrate <v>`.** Video encode parameters are now
  stored settings (store → `RMD_*` env → default), tunable per host without
  environment variables.
- **`RMD_LANDING_FILE`.** The rendezvous serves the apex landing page from a
  bind-mounted file when set, so it can be updated without a rebuild (mirroring
  `RMD_WEBVIEWER_DIR` for `/app`).

### Fixed
- **Unbounded video latency ("minutes behind").** The host now drops stale
  captured frames and always encodes the freshest one (keep-latest on the
  capture→encode queue), so the remote and local screens stay in sync when the
  link or encoder can't keep up.
- Landing page: the RMD logo renders as a proper square (it was stretched into a
  rectangle), and the redundant header CTA is hidden on mobile.

## [0.2.6] - 2026-07-09

More platforms and a smoother host setup.

### Added
- **ARM builds — Raspberry Pi 4/5, Orange Pi 5B, Apple Silicon.** Every release
  now ships `macos-x86_64`, `macos-arm64`, `linux-x86_64`, and `linux-arm64`
  (the Linux arm64 build cross-compiles the full host + viewer + rendezvous).
- **`rmdd set rendezvous_url <wss://…>`.** The rendezvous URL is now a stored
  setting alongside `token` and `password`, so a bare `rmdd` connects with no
  environment variables. (`RMD_RENDEZVOUS_URL` still overrides.)

### Changed
- `install.sh` clears the macOS Gatekeeper quarantine flag on the (already
  minisign/SHA-verified) binaries automatically, instead of printing a warning.
- The web app hides "Create account" when the server has registration closed
  (it checks `GET /api/registration`).

### Fixed
- Cross-built Linux arm64 `.deb`s now package (skip host-`strip` on cross builds).

Connection passwords, an encrypted host settings store, and a rendezvous
sign-up fix.

### Added
- **Connection password (RealVNC-style).** A host can require a shared password
  that a viewer must enter before the session is authorized — independent of, and
  composable with, the device-identity allowlist. Set it with `rmdd set password
  <value>`. The host asks only when one is set: it replies to the first Hello with
  a `password_required` ack, the viewer prompts (native egui field / browser
  prompt) and re-sends the Hello with the password over the existing connection
  (no reconnect). Wrong passwords re-prompt. Protocol bumped to MINOR 6
  (`Hello.password`, `HelloAck.password_required`; backward-compatible).
- **Encrypted host settings store + `rmdd set|unset|list`.** Secret host settings
  live in `~/.config/rmd/settings.enc`, encrypted at rest (XChaCha20-Poly1305)
  under a key derived from the device identity — no extra passphrase, `0600`.
  `rmdd list` prints keys only. The device **token** now reads from the store
  (`rmdd set token …`), falling back to the `0600` token file / `RMD_TOKEN`.
- **Runtime sign-up toggle (rendezvous).** `open_registration` is now a DB-backed
  setting (seeded from `RMD_RZ_OPEN_REGISTRATION`), flippable without a redeploy
  via `POST /api/admin/registration` (guarded by `RMD_RZ_ADMIN_TOKEN`); `GET
  /api/registration` reports the current state.

### Fixed
- **First-account bootstrap (rendezvous).** `POST /api/register` refused *all*
  sign-ups when registration was closed — including the very first account on an
  empty server, making a fresh deploy un-bootstrappable without forcing
  registration open. The first account now always bootstraps (atomically);
  once any user exists, the `open_registration` setting is enforced.

## [0.2.4] - 2026-07-08

Security release: the host now actually enforces unattended-access
authorization, and the viewer refuses a host it can't authenticate.

### Security
- **Enforce authorization on the host control channel (was bypassable).** The
  unattended-access gate (`RMD_REQUIRE_AUTH` + authorized-device list) was only
  used to shape the `HelloAck` reply — it did not gate the dangerous handlers, so
  a peer that completed DTLS could inject keyboard/mouse, drop files, set the
  clipboard, switch displays, and receive the screen stream **without** (or
  despite a rejected) authorization. Authorization is now a per-session state:
  until an accepted `Hello` sets it, every non-`Hello` message is dropped, no
  screen is captured or streamed, and no input is injected; it resets on each
  (re)connect. This makes `RMD_REQUIRE_AUTH` actually restrict who can control the
  host. (Host is still trusted-LAN-oriented by default — the rendezvous device
  token remains the access credential; use the allowlist for internet exposure.)
- **Viewer refuses a session with an unverifiable host identity.** When the
  host's `HelloAck` identity proof fails verification (possible MITM), the viewer
  now hard-fails (no `Paired`) instead of logging a warning and continuing.

### Added
- **Explicit `RMD_TURN_ENABLED` switch (relay off by default).** TURN relay uses
  the rendezvous server's bandwidth (media relays through it when peers can't
  connect directly), so enabling it is now one deliberate operator decision:
  `/api/ice` hands out TURN only when `RMD_TURN_ENABLED=1` **and** a secret +
  host are set — a dangling secret alone no longer enables relay. Default (and
  any fresh deploy) is **STUN-only, peer-to-peer, zero relay bandwidth**. The
  active mode is logged at startup.
- **Security-event logging + fail2ban integration.** The rendezvous emits a
  stable `rmd_security: auth-fail ip=… path=… method=…` line on every auth
  failure (bad device token on `/ws` or `/api/ice`, bad HTTP Basic on the account
  API), with the real client IP from `CF-Connecting-IP`/`X-Forwarded-For`.
  `deploy/fail2ban/` ships a ready filter + jail + README. Layered on the
  existing per-IP rate limiter and per-account login throttle; scoped to
  auth-abuse hardening (not volumetric-DDoS mitigation).

### Tests
- **Authorization-gate regression coverage (both halves).** An exhaustive test
  pins the control-gate allowlist (only `Hello` is processed before auth; input,
  clipboard, file, keyframe, display-switch, ping, view-only, and audio are all
  dropped), and an integration test runs the real encode thread over a loopback
  WebRTC transport to prove an unauthorized peer receives zero video until
  authorization flips on — so a future refactor can't silently re-open the hole.

## [0.2.3] - 2026-07-07

Web-app polish, on-demand capture, and reliable reconnects.

### Added
- **Rename devices** in the web app (pencil button per host) — new
  `PATCH /api/devices/:id` updates the display name only (token/key/role kept).
- **Rotate the view 90°** in the browser session (handy on phones: view a
  landscape desktop in landscape on a portrait screen). Cycles 0/90/180/270°;
  pointer coordinates are un-rotated so input still lands correctly.
- **Auto-refresh the device list** when the tab/window regains focus, so online
  dots reflect reality without a manual Refresh.

### Changed
- **One web UI.** `app.reachmy.dev` now redirects to the web app at `/app/` (the
  WASM viewer — sign in, manage devices, connect); the legacy static
  `console.html` is retired. The landing page has a single "Open the web app" CTA.
- **Device list is an address book** — only connectable hosts are shown;
  viewer-only clients (this browser and others) are hidden.

### Fixed
- **Screen capture is now on-demand.** `rmdd` opened the ScreenCaptureKit/X11
  stream at launch and kept it open, so macOS showed "your screen is being
  shared" even with nobody connected. Capture now starts on the first viewer
  connect and stops on disconnect. Also adds the missing `Drop` impls so dropping
  a capture session actually stops the stream (macOS + Linux).
- **Reliable reconnects.** A reloaded viewer sometimes couldn't reconnect (needing
  an `rmdd` restart): the host re-offered the instant the connection dropped, but
  the reloaded browser re-attaches to `/ws` a moment later and the relay doesn't
  buffer for an offline peer, so the offer was lost. The host now caches the
  current offer + trickled candidates and replays them on the viewer's `hello`
  (every page load) — offer-on-(re)join.
- **Installer noise.** `install.sh` no longer prints a spurious
  `printf: write error: Broken pipe` while resolving the release.

## [0.2.2] - 2026-07-06

The browser viewer works end-to-end: a browser connects to a native host over the
vendored sans-IO WebRTC fork, across NAT, with a relay fallback and clean
reconnects.

### Added
- **TURN relay for cross-NAT / browser connectivity.** The rendezvous now serves
  `GET /api/ice` (device-token auth), minting **ephemeral** coturn
  `--use-auth-secret` credentials (username `<expiry>:rmd`, credential
  `base64(HMAC-SHA1(secret, username))`) alongside STUN — configured via
  `RMD_TURN_SECRET` / `RMD_TURN_HOST` / `RMD_TURN_PORT` / `RMD_TURN_TTL`
  (STUN-only when unset). The host (`rmdd`), native viewer, and browser viewer all
  fetch `/api/ice` and use the returned servers, so peers can relay through NAT
  instead of failing when only private/`.local` candidates exist. Transport ICE
  config gained credentials (`IceServer { urls, username, credential }`).

  This closes the second wall of the first real browser↔host session: Chrome
  obfuscates its host candidate as an mDNS `.local` name (the fork drops it) and
  the host had no relay, so no candidate pair formed. A shared TURN relay fixes it.

### Fixed
- **Browser viewer WebRTC handshake.** The native host encodes the offer/answer
  `data` as a JSON `RTCSessionDescription` (`{"type","sdp"}`, matching `rtc`'s serde
  form), which the native viewer decodes symmetrically. The WASM viewer had broken
  that contract in both directions — passing the whole JSON blob into
  `setRemoteDescription` (Chrome rejected it with `Expect line: v=`) and replying
  with raw SDP the host couldn't parse. It now unwraps the SDP on receive and wraps
  the answer on send, matching the native peer. First bug surfaced by a real
  simultaneous host+browser session; the fork's SDP marshaling was correct.
- **Rendezvous keepalive.** The signaling `/ws` now sends a WebSocket Ping every 30s
  so Cloudflare's ~100s idle timeout no longer silently drops a long-idle host, and a
  `last_seen` heartbeat keeps the console's online indicator fresh.
- **Reconnect loses input control.** Reconnection used an ICE restart on the
  long-lived peer connection (swaps ICE creds, keeps DTLS/SCTP). A reloaded browser
  brings fresh DTLS + a new SCTP association that can't graft onto the old
  connection, so video renegotiated but the host's `control` data channel never
  re-opened — killing keyboard/mouse until `rmdd` was restarted. The transport now
  rebuilds a **fresh peer connection per session** (new DTLS + `control` channel +
  offer) on drop, so a reconnecting/reloaded viewer always gets working input.
- **H.264 encoder rebuild churn.** The encoder was fully rebuilt whenever GCC's
  bitrate target drifted >20% — which happens continuously — flooding logs with
  openh264 `ParamValidation` warnings and forcing wasteful keyframes. Rebuilds now
  need a 35% sustained drift and a 4s minimum interval, and openh264 logging is
  silenced.

## [0.2.1] - 2026-07-06

Distribution + first-run polish (all publicly installable now that the repo is public).

- **Unix CLI names:** the host daemon is **`rmdd`**, the client/viewer is **`rmd`**
  (package names unchanged). `rmd`/`rmdd` gained `--version`/`--help`.
- **Installer overhaul (`install.sh`):** prebuilt (default) *or* source install; the
  system-requirements check runs only for source builds and never blocks a prebuilt.
  Installs to `~/.local/bin` (no sudo) and auto-adds it to the shell PATH. Re-runnable
  (upgrades, or reports "up to date"); `--uninstall`, `--help`, and flag equivalents.
  Signature *or* SHA-256-over-HTTPS verification with no required external tool.
- **`linux-arm64` prebuilt** for arm64 SBCs (Orange Pi 5B, Raspberry Pi 4/5 on a
  64-bit OS), cross-compiled with `cross` (glibc-2.31 baseline → Pi-OS portable).
- **Host over SSH:** the Linux capture backend now **auto-discovers `DISPLAY`/
  `XAUTHORITY`** (tries `:0`/`:1` + the usual cookie locations), so `rmdd` started
  over SSH captures the local desktop with no env prefix.
- The rendezvous serves `/install.sh` from a mounted file (fast updates, no rebuild).

## [0.2.0] - 2026-07-05

Pure-Rust default build, a browser viewer, and a public landing page.

### Pure-Rust toolchain (C removed from the default build)
- **protoc → `protox`.** The protobuf schema now compiles with the pure-Rust
  `protox` at build time; no `protoc` binary is required anywhere (dropped from the
  build scripts, CI, and the release workflow / Docker image).
- **Audio is opt-in.** Opus (`audiopus`, C libopus via CMake) + `cpal` moved behind
  `--features audio` in `rmd-codec`/`rmd-session` (forwarded by `rmd-host`/
  `rmd-viewer`). Runtime behaviour is unchanged (audio was already off by default);
  the default build no longer needs CMake/libopus. `RMD_AUDIO=1` on a feature-built
  binary still enables host→viewer Opus.
- **minisign CLI → `rsign2`.** Release signing prefers the pure-Rust `rsign2`
  (identical minisign signature format), falling back to the `minisign` C CLI. The
  pinned public key and users' verification are unchanged.
- **Payoff: universal macOS builds.** With the C bits gated off, **Apple-Silicon
  (arm64) macOS cross-builds now succeed** (previously blocked by the audiopus
  CMake step) — the release ships both Intel and Apple-Silicon macOS binaries.

### Video codecs
- **Codec abstraction.** `VideoCodec { H264 (default), Av1 }` behind the existing
  `Encoder`/`Decoder` traits with a single dispatch chokepoint. H.264 remains the
  symmetric default (native encode+decode, browser-decodable).
- **Pure-Rust AV1 encoder (`rav1e`), opt-in via `--features av1`** and `RMD_CODEC=av1`.
  Encode-only: there is no pure-Rust AV1 *decoder* with a library API, so AV1 is for
  browser viewers (which decode it themselves); native viewers always use H.264.
  **Caveat:** `rav1e` (speed preset 10) is **not real-time** for full-motion desktop
  on typical CPUs (≈366 ms/frame at 720p on an Intel Mac) — it's for low-motion
  content or strong hardware, not a real-time default. See `examples/av1_bench.rs`.
- **In-band codec negotiation** (protocol MINOR 5): `Hello.supported_video_codecs`
  + `HelloAck.video_codec`. The host announces its codec and cleanly rejects a
  viewer that can't decode it (legacy peers are treated as H.264-only).

### Browser viewer (`apps/web-viewer`, WASM)
- A **no-install browser viewer**: authenticates to the rendezvous over WebSocket
  (the exact native `/ws` relay protocol), acts as the WebRTC answerer to a native
  host, shows the browser-decoded H.264 in a `<video>` element, and sends mouse/
  keyboard input over the control data channel as `rmd-protocol` protobufs. Built
  with `trunk` (~245 KB wasm). _Preview: live browser↔host WebRTC interop is not yet
  validated end-to-end; a wgpu-canvas render path is a planned follow-up._

### Landing page + hosting
- **Host-based routing** in the rendezvous: the apex `reachmy.dev` serves a public
  **landing page** (explains the app, links downloads + the console + the web
  viewer); `app.reachmy.dev` serves the existing console. `/install.sh` serves the
  `curl | sh` installer; `/app` serves the web-viewer bundle (`tower-http` ServeDir,
  `.wasm` as `application/wasm`). The Docker image builds + bundles the viewer; the
  reference Caddy deploy serves both hostnames.

## [0.1.0] - 2026-07-05

### Security hardening (branch `security-hardening`)
Seven workstreams (A–G). Every change is build-, clippy-, and test-clean; the
threat model (`docs/threat-model.md`) records the mitigations and residuals.

- **A — Supply chain & build integrity.** The `webrtc-rs-rtc` fork is now a pinned
  **git submodule** (was a moving branch dep) → offline/reproducible builds and the
  code present locally for audit. Added `deny.toml` + `cargo-deny`/`cargo-audit` CI
  gate (forbids any external git source), a CycloneDX **SBOM**, a pinned toolchain,
  and **signed** (minisign) reproducible release artifacts.
- **D — Secrets & key-at-rest.** The ed25519 identity key is **encrypted at rest**
  (Argon2id → XChaCha20-Poly1305) when a passphrase is set, **zeroized** in memory
  (seed/key/token buffers), and gets restrictive perms on **Windows** too (was
  unix-only). The host device token is read from a `0600` file rather than an env var.
- **C — Account/TOFU hardening + first-connect MITM (A2) closed.** The host proves
  its identity **bound to the session's DTLS fingerprint** in `HelloAck`; the viewer
  accepts only a proof that is valid **and** matches the device it selected **and**
  the key pinned for it — otherwise it refuses the session. Rendezvous registration
  is **closed by default**, Argon2id params are pinned (64 MiB/t=3/p=1), and a
  **per-username login lockout** with exponential backoff was added.
- **F — Correctness.** File-transfer integrity uses the **full 32-byte SHA-256**
  (was a truncated 64-bit prefix). An always-on host **inhibits system idle sleep**
  (IOKit / systemd-inhibit / SetThreadExecutionState) so it stays reachable.
- **E — Memory-safety & fuzzing.** All `unsafe` (the capture FFI) is reviewed,
  length-guarded against OS-supplied values, and documented (`docs/unsafe-audit.md`).
  `cargo-fuzz` targets for the untrusted parsers (protobuf decode, file-transfer,
  signaling frame) + stable no-panic regression tests (~100k inputs) run in CI.
- **B — Direct QR/PAKE pairing (new subsystem).** Establish trust device-to-device
  with **no server account**: a **QR seed-transfer** (co-located) or a **SPAKE2 short
  code** (remote), over a **stateless relay mailbox** (`/pair?code=…`). Wormhole-style
  `<channel>-<secret>` codes keep the secret off the relay; terminal QR for headless
  hosts. Two devices pair end-to-end with no accounts (`tests/pairing_e2e.rs`), and
  it's wired into the **viewer GUI** (generate/enter a code → pair → TOFU-pin). The
  co-located camera-scan screen remains (needs camera hardware).
- **G — Independent security review** (`/security-review`) found and we **fixed two
  HIGH-confidence auth-bypass bugs** in the new crypto: (1) a **reflectable PAKE
  confirmation** — the symmetric tag could be echoed by an attacker who didn't know
  the code — replaced with **directional, constant-time** confirmation; (2) the
  viewer verified the host proof but didn't bind it to the **expected** host, so a
  DTLS-MITM relay's own key passed — now checked against the selected device + pinned
  key. A full external audit + pen test remains (third-party).

### Working end-to-end
- **Cross-NAT remote-desktop session proven** over the real internet: a host on a
  cloud box and a viewer behind home NAT connect via a self-hosted rendezvous,
  media STUN-traversed and DTLS-SRTP encrypted (1290 frames @ 1280×720; see
  `docs/validation.md`).
- **Self-hostable rendezvous deployed**: accounts (Argon2), device tokens, WebSocket
  signaling relay, per-IP rate limiting, and a **web console** — served in one
  Docker container behind a Cloudflare tunnel (or Caddy/ACME).

### Added
- **Unattended-access gate (DTLS-channel-bound)**: a host with
  `require_authorization` accepts a session only from a viewer that presents a
  valid ed25519 **access proof** whose derived `device_id` is in the host's
  `authorized_keys`. The proof is signed over the session's **DTLS fingerprint**,
  so a malicious rendezvous that MITMs the transport is rejected (the fingerprint
  it must present no longer matches the signed one) — closing the earlier
  proof-replay residual. Enabled by populating `~/.config/rmd/authorized_keys`
  (or `RMD_AUTHORIZED_KEYS`) or `RMD_REQUIRE_AUTH=1`; off for LAN/dev.
  Accept/MITM-reject and proof-binding are unit-tested. See threat-model A4.
- **`deploy/install-host.sh`**: one-command host install — builds, installs the
  binary + service unit (systemd/launchd), and seeds the config dir.
- **Host tray companion** (`--features tray`, opt-in via `RMD_TRAY=1`): a
  menu-bar/system-tray icon that goes green while a remote is connected, with a
  Quit item. The session runs on a background thread and reports state
  (`HostStatus`) to the tray, which owns the main thread (required on macOS).
  Feature-gated so headless/server hosts build without GTK/winit.
- **Special keys**: PrintScreen/ScrollLock/Pause/Insert/Menu and the extended
  function row (F13+) added to both the macOS and Linux HID→keycode maps.
- **Multi-monitor**: the host enumerates and advertises its displays; the viewer
  shows a picker and switches the captured monitor on demand (`DisplayList` /
  `SelectDisplay`), with capture restarted transparently to the encode thread.
- **Audio (Opus, host→viewer), opt-in / default-off**: real end-to-end path —
  capture → Opus (`codec::audio`) → data channel → Opus decode → cpal playback,
  with a dependency-free resampler and mono downmix (codec + resampler
  unit-tested). Capture prefers real **desktop/system audio** via ScreenCaptureKit
  on macOS (`capture::start_audio_capture`, extracting PCM from audio
  `CMSampleBuffer`s), falling back to the default input device where unavailable.
  macOS desktop capture uses the Screen Recording permission the host already
  needs; verified to that permission boundary (`examples/audio_probe`). Transport
  is the reliable data channel for now (a dedicated Opus RTP track is the latency
  optimization). Off by default; enable with `RMD_AUDIO=1` on host + viewer.
  **Verified fully end-to-end on real hardware**: real ScreenCaptureKit desktop
  capture → Opus → WebRTC/DTLS-SRTP → decode → speaker, with a human confirming the
  audible round-trip (`docs/validation.md`); also delivered cross-NAT (biscuits→Mac,
  1300 Opus frames) and covered by `tests/audio_delivery.rs`.
- **Clipboard sync** (bidirectional, text): each side polls the OS clipboard and
  forwards changes over the control channel; an FNV-1a content hash breaks the
  echo loop. (`session/clipboard.rs`)
- **File transfer** (resumable, integrity-checked): windowed, ack-paced streaming
  over the reliable data channel; a dropped receiver leaves a `.part` that a fresh
  offer resumes from; the **full SHA-256** is verified on completion; offered names
  are sanitized against path traversal. Drop a file on the viewer window to send.
  (`session/filexfer.rs`)
- **Reconnect / ICE-restart on network blips**: on a connection drop the host
  automatically restarts ICE (fresh credentials + re-gathered candidates) and
  renegotiates; the viewer rides out a grace window for the host to recover. Only
  a terminal close, or exhausted restarts, ends the session. A manual
  `request_ice_restart()` is also exposed. (`transport/driver.rs`)
- `protocol`: versioned prost wire format + handshake; input events; v1 messages
  (clipboard, file transfer, multi-monitor, request-keyframe, view-only).
- `transport`: WebRTC over the sans-IO `rtc` fork — driver loop, H.264 video, data
  channel, GCC adaptive bitrate, DTLS-SRTP; **host + STUN server-reflexive ICE
  candidate gathering** for NAT traversal. Loopback, ciphertext-only, and srflx tests.
- `capture`: macOS ScreenCaptureKit (objc2) + Linux X11 (XGetImage) backends.
- `codec`: software H.264 (openh264) encode/decode behind `Encoder`/`Decoder` traits.
- `input`: macOS CGEvent + Linux XTest injection; HID→keycode maps incl. keypad.
- `session`: host + viewer wiring; LAN + rendezvous WebSocket signaling; device
  identity keypair + TOFU trust store; account/device REST client.
- `apps`: headless `host`, winit/wgpu `viewer` (egui UI landing), `rendezvous`
  (+ web console), `signal-dev`.
- Deploy: docker-compose (rendezvous + coturn + Caddy/ACME), host service units
  (systemd + launchd), release CI (per-platform artifacts + signing hooks).
- Docs: architecture, ADRs, threat model, validation log, VPS deployment, macOS
  permissions, HACKING.

### Known gaps / roadmap
Done since the first cut: full egui viewer + host tray, reconnect/ICE-restart,
clipboard, resumable file transfer, audio (incl. real desktop capture), multi-monitor,
unattended-access gating, install helper. Still open:
- **External security audit + pen test** (third-party) — the `/security-review` pass
  is done and its findings fixed, but an independent audit of the vendored WebRTC
  fork's crypto is the trust-establishing step.
- **Pairing:** the co-located **camera QR-scan** screen in the viewer (needs camera
  hardware); the code-based PAKE path is fully wired.
- **Platform backends:** Windows (DXGI/SendInput) + Wayland (PipeWire/libei);
  VideoToolbox/hardware encode; native installers (deb/dmg/msi).
- **High-assurance (deferred):** hardware-backed keys (TPM/Secure Enclave), a
  dedicated Opus RTP audio track, and any FIPS/CSfC/Common-Criteria certification.
