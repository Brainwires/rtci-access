---
name: rtci-access
description: Install, configure, and run RTCI Access (and ReachMyDevice) — pure-Rust WebRTC remote desktop with 0 ms LAN playout-delay, hardware HEVC up to 120 fps, 1-click macOS HiDPI virtual displays, direct LAN/Tailscale QR mode, and global DTLS 1.3 + PQ TURN relay.
---

# RTCI Access / ReachMyDevice — Agent Skill

Use this skill when the user wants to install, configure, or connect to a remote desktop host using **RTCI Access** (`rtci-accessd` / `reachmy.dev`).

## 1. Install the Host Agent (Zero Root Required)

- **macOS & Linux:**
  ```sh
  curl -fsSL https://reachmy.dev/install.sh | sh
  ```
- **Windows (PowerShell):**
  ```powershell
  irm https://reachmy.dev/install.ps1 | iex
  ```

Verify installation:
```sh
rtci-accessd --version
```

## 2. Two Modes of Operation

### Mode A — Instant Direct LAN / Tailscale (Zero Account, Zero Relay, QR Code)

Best for same-Wi-Fi, LAN, or Tailscale sessions when the user wants a browser tab connected in 10 seconds with `< 2 ms` RTT and `0/0 ms` WebRTC `playout-delay`:

```sh
rtci-accessd direct
```

Optional flags:
- `--port 7443` — HTTP/WebSocket port (default `7443`)
- `--password <secret>` — require a connection password inside the DTLS-encrypted channel
- `--codec auto|h265|h264` — `auto` (default) offers hardware HEVC with automatic H.264 High/Baseline SDP fallback
- `--fps 60|120` — capture frame-rate target (default `60`)

Open any printed URL (`Tailscale`, `LAN`, or `Local`) or scan the terminal QR code in Safari, Chrome, or Firefox.

### Mode B — Unattended Global Access (`reachmy.dev` or Self-Hosted Rendezvous)

Best for reaching the machine from anywhere in the world behind strict NAT/firewalls (uses US + EU geo-routed `rtci-turn` TLS 1.3 relays with post-quantum DTLS 1.3 + Ed25519 channel-bound proofs):

```sh
rtci-accessd register --server https://reachmy.dev
rtci-accessd set password        # optional connection password (prompts privately)
rtci-accessd enable              # install & start background service (launchd / systemd / schtasks)
rtci-accessd status
```

## 3. Virtual Displays ("Match Screen")

- **In the browser viewer:** click the **Match Screen** button in the top bar to spin up a macOS HiDPI virtual display matching the browser window's exact resolution and DPR. Closing or toggling off removes the virtual display automatically.
- **From the CLI:**
  ```sh
  rtci-accessd display list
  rtci-accessd display add --width 1920 --height 1200 --hidpi --fps 60
  ```

## 4. Platform Permissions & Troubleshooting

- **macOS:** Grant **Screen Recording** and **Accessibility** to the terminal or `rtci-accessd` in *System Settings → Privacy & Security*.
- **Linux (headless / Wayland / login screen):** Run `rtci-accessd setup-linux` once to configure `/dev/uinput` and virtual display persistence.
- **Check logs:** `rtci-accessd log -f`
- **Tune quality/codec:**
  ```sh
  rtci-accessd set fps 120
  rtci-accessd set bitrate 20000000
  RMD_CODEC=h265 rtci-accessd restart
  ```
