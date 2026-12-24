//! ReachMyDevice session wiring.
//!
//! Composes the media/transport/input crates into runnable sessions:
//! - [`host::run_host`] — headless host (capture → encode → transport; input inject).
//! - [`viewer::ViewerSession`] — UI-agnostic viewer (transport → decode; input send),
//!   driven by the winit/wgpu viewer app.
//! - [`signal::Signaling`] — signaling backend trait, implemented by the LAN
//!   [`signal::SignalClient`] and the [`rendezvous::RendezvousClient`] (Phase 2).
//! - [`identity`] — device keypair identity + TOFU trust store.

pub mod account;
#[cfg(target_os = "linux")]
pub mod agent;
#[cfg(feature = "audio")]
pub mod audio;
#[cfg(target_os = "linux")]
pub mod broker;
pub mod clipboard;
pub mod codec;
pub mod filexfer;
pub mod host;
pub mod identity;
pub mod pairing;
pub mod pairing_client;
pub mod power;
pub mod rendezvous;
pub mod settings;
pub mod signal;
pub mod tls;
pub mod viewer;
pub mod viewport;
pub mod virtual_display;
#[cfg(target_os = "windows")]
pub mod win_capture;

pub use account::{AccountClient, BoundDevice, DeviceInfo};
pub use filexfer::{FileEvent, FileTransferConfig};
pub use host::{HostConfig, HostStatus, run_host, run_host_reporting};
pub use identity::DeviceIdentity;
pub use signal::{SignalClient, Signaling};
pub use viewer::{ViewerConfig, ViewerSession, ViewerUpdate};
