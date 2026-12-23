//! Bidirectional clipboard sync (text), loop-guarded.
//!
//! A background thread owns the OS clipboard (`arboard`), polls it for local
//! changes, and forwards them to the peer as [`ClipboardUpdate`]s; incoming
//! remote updates are applied to the local clipboard. A content hash
//! (`origin_hash`) is remembered so applying a remote value doesn't bounce back
//! as a "local change" — breaking sync loops.
//!
//! v1 syncs UTF-8 text. Images (`CLIPBOARD_KIND_IMAGE_PNG`) are wired in the
//! protocol and are a straightforward extension here.

use rmd_protocol as proto;
use rmd_protocol::ClipboardKind;
use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

/// How often the local clipboard is polled for changes.
const POLL: Duration = Duration::from_millis(600);

/// Serialize OS clipboard access across sessions/threads. On macOS AppKit's
/// `NSPasteboard.generalPasteboard` is not thread-safe and crashes with
/// `EXC_BAD_ACCESS` / ObjC exceptions if two threads poll it concurrently.
static OS_CLIPBOARD_LOCK: Mutex<()> = Mutex::new(());

/// Handle to the clipboard-sync thread.
pub struct ClipboardSync {
    incoming: Sender<proto::ClipboardUpdate>,
}

impl ClipboardSync {
    /// Start syncing. `send_to_peer` is called with an envelope to transmit when
    /// the local clipboard changes; call [`apply_remote`](Self::apply_remote)
    /// with updates received from the peer.
    pub fn spawn<F>(send_to_peer: F) -> Self
    where
        F: Fn(proto::Envelope) + Send + 'static,
    {
        let (incoming_tx, incoming_rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("rmd-clipboard".into())
            .spawn(move || run(send_to_peer, incoming_rx))
            .ok();
        Self {
            incoming: incoming_tx,
        }
    }

    /// A no-op handle for unit tests (spawns no thread and touches no OS clipboard).
    #[cfg(test)]
    pub(crate) fn noop() -> Self {
        let (incoming, _) = mpsc::channel();
        Self { incoming }
    }

    /// Apply a clipboard update received from the peer.
    pub fn apply_remote(&self, update: proto::ClipboardUpdate) {
        let _ = self.incoming.send(update);
    }
}

fn run<F>(send_to_peer: F, incoming: mpsc::Receiver<proto::ClipboardUpdate>)
where
    F: Fn(proto::Envelope),
{
    let mut clipboard = {
        let _guard = OS_CLIPBOARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        match arboard::Clipboard::new() {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(error=%e, "clipboard unavailable; sync disabled");
                return;
            }
        }
    };
    // Hash of the content we last set or sent — anything matching it is not
    // (re)propagated, which is what breaks the echo loop.
    let mut last_hash: u64 = 0;
    let mut seq: u64 = 0;

    let apply_update = |clipboard: &mut arboard::Clipboard,
                        last_hash: &mut u64,
                        update: proto::ClipboardUpdate| {
        if update.kind == ClipboardKind::Text as i32
            && let Ok(text) = String::from_utf8(update.data)
        {
            let _guard = OS_CLIPBOARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if clipboard.set_text(text).is_ok() {
                // Remember it so our own poll doesn't echo it back.
                *last_hash = update.origin_hash;
            }
        }
    };

    loop {
        // 1. Wait up to POLL for an incoming update; exit immediately once the
        //    session drops `ClipboardSync` so threads never leak across reconnects.
        match incoming.recv_timeout(POLL) {
            Ok(first) => {
                apply_update(&mut clipboard, &mut last_hash, first);
                loop {
                    match incoming.try_recv() {
                        Ok(update) => apply_update(&mut clipboard, &mut last_hash, update),
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => return,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }

        // 2. Detect a local change and forward it.
        let local_text = {
            let _guard = OS_CLIPBOARD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            clipboard.get_text().ok()
        };
        if let Some(text) = local_text
            && !text.is_empty()
        {
            let h = proto::fnv1a(text.as_bytes());
            if h != last_hash {
                last_hash = h;
                seq += 1;
                send_to_peer(proto::clipboard_text(text, seq));
            }
        }
    }
}
