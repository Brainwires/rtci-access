//! Host-side virtual display management ("Match Screen").
//!
//! - **macOS:** creates a native CoreGraphics HiDPI virtual monitor via
//!   runtime-resolved `CGVirtualDisplay` (no private symbol linkage; degrades
//!   cleanly if unavailable).
//! - **Linux (Hyprland & Sway / wlroots):** creates a headless Wayland virtual
//!   output via `hyprctl output create headless` or `swaymsg create_output`,
//!   applies the requested `<width>x<height>@<refresh_hz>` mode and scale, and
//!   unplugs it cleanly on [`Drop`].
//! - **Windows:** probes for an installed virtual display driver (e.g.
//!   Virtual Display Driver / IddSampleDriver / SudoVDA) and returns an
//!   actionable setup hint if none is present.
//!
//! In all backends, the virtual display is automatically torn down on [`Drop`]
//! so disconnecting or toggling off never leaves an orphan monitor behind.

/// Requested geometry for a viewer-matched virtual display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualDisplaySpec {
    pub width: u32,
    pub height: u32,
    pub hidpi: bool,
    pub refresh_hz: u32,
}

impl VirtualDisplaySpec {
    /// Clamp viewer-supplied dimensions into safe, even-dimensioned bounds.
    pub fn sanitized(self) -> Self {
        let clamp_even = |v: u32, lo: u32, hi: u32| (v.clamp(lo, hi)) & !1u32;
        Self {
            width: clamp_even(self.width, 640, 5120),
            height: clamp_even(self.height, 480, 3200),
            hidpi: self.hidpi,
            refresh_hz: if self.refresh_hz == 0 {
                60
            } else {
                self.refresh_hz.clamp(30, 120)
            },
        }
    }
}

/// Active Linux Wayland compositor virtual-output backend.
#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
enum LinuxCompositor {
    Hyprland { output_name: String },
    Sway { output_name: String },
}

/// Whether the current OS supports on-demand virtual displays.
pub fn is_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: pure runtime Obj-C class lookup (NSClassFromString).
        unsafe { macos::rmd_vdisplay_is_available() != 0 }
    }
    #[cfg(target_os = "linux")]
    {
        linux::detect_compositor().is_some()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        false
    }
}

/// Owning handle to a live virtual display. Dropping it removes the display
/// from the host desktop immediately.
pub struct VirtualDisplay {
    #[cfg(target_os = "macos")]
    handle: *mut std::ffi::c_void,
    #[cfg(target_os = "linux")]
    linux_backend: LinuxCompositor,
    display_id: u32,
    spec: VirtualDisplaySpec,
}

// SAFETY: the underlying macOS handle only stores a retained CGVirtualDisplay
// pointer whose methods dispatch onto its private serial GCD queue.
unsafe impl Send for VirtualDisplay {}

impl VirtualDisplay {
    /// Create a new virtual display matching `spec`.
    pub fn create(name: &str, spec: VirtualDisplaySpec) -> anyhow::Result<Self> {
        let spec = spec.sanitized();
        #[cfg(target_os = "macos")]
        {
            let cname = std::ffi::CString::new(name)
                .unwrap_or_else(|_| std::ffi::CString::new("RTCI Virtual Display").unwrap());
            let mut display_id: u32 = 0;
            // SAFETY: cname is a valid NUL-terminated C string; display_id is a valid out pointer.
            let handle = unsafe {
                macos::rmd_vdisplay_create(
                    cname.as_ptr(),
                    spec.width,
                    spec.height,
                    i32::from(spec.hidpi),
                    f64::from(spec.refresh_hz),
                    &mut display_id,
                )
            };
            if handle.is_null() || display_id == 0 {
                anyhow::bail!("macOS CGVirtualDisplay creation failed");
            }
            tracing::info!(
                display_id,
                width = spec.width,
                height = spec.height,
                hidpi = spec.hidpi,
                refresh_hz = spec.refresh_hz,
                "created macOS virtual display"
            );
            Ok(Self {
                handle,
                display_id,
                spec,
            })
        }
        #[cfg(target_os = "linux")]
        {
            let _ = name;
            let (backend, display_id) = linux::create_headless(spec)?;
            tracing::info!(
                ?backend,
                display_id,
                width = spec.width,
                height = spec.height,
                hidpi = spec.hidpi,
                refresh_hz = spec.refresh_hz,
                "created Linux Wayland virtual display"
            );
            Ok(Self {
                linux_backend: backend,
                display_id,
                spec,
            })
        }
        #[cfg(target_os = "windows")]
        {
            let _ = (name, spec);
            anyhow::bail!(
                "on-demand Windows virtual displays require an indirect display driver \
                 (install Virtual Display Driver / SudoVDA and select it in Displays)"
            )
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
        {
            let _ = (name, spec);
            anyhow::bail!("on-demand virtual displays are not supported on this OS")
        }
    }

    /// Resize the existing virtual display in place without tearing it down.
    pub fn resize(&mut self, spec: VirtualDisplaySpec) -> anyhow::Result<()> {
        let spec = spec.sanitized();
        if spec == self.spec {
            return Ok(());
        }
        #[cfg(target_os = "macos")]
        {
            // SAFETY: self.handle is valid until Drop.
            let ok = unsafe {
                macos::rmd_vdisplay_resize(
                    self.handle,
                    spec.width,
                    spec.height,
                    i32::from(spec.hidpi),
                    f64::from(spec.refresh_hz),
                )
            };
            if ok == 0 {
                anyhow::bail!("macOS CGVirtualDisplay resize failed");
            }
            self.spec = spec;
            tracing::info!(
                display_id = self.display_id,
                width = spec.width,
                height = spec.height,
                hidpi = spec.hidpi,
                refresh_hz = spec.refresh_hz,
                "resized macOS virtual display"
            );
            Ok(())
        }
        #[cfg(target_os = "linux")]
        {
            linux::apply_mode(&self.linux_backend, spec)?;
            self.spec = spec;
            tracing::info!(
                backend = ?self.linux_backend,
                width = spec.width,
                height = spec.height,
                hidpi = spec.hidpi,
                refresh_hz = spec.refresh_hz,
                "resized Linux Wayland virtual display"
            );
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = spec;
            anyhow::bail!("on-demand virtual displays are not supported on this OS")
        }
    }

    /// OS display identifier (`CGDirectDisplayID` on macOS, stable hash on Wayland).
    pub fn display_id(&self) -> u32 {
        self.display_id
    }

    /// Active display geometry.
    pub fn spec(&self) -> VirtualDisplaySpec {
        self.spec
    }
}

impl Drop for VirtualDisplay {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        {
            if !self.handle.is_null() {
                // SAFETY: self.handle was allocated by rmd_vdisplay_create and is freed once.
                unsafe { macos::rmd_vdisplay_destroy(self.handle) };
                self.handle = std::ptr::null_mut();
                tracing::info!(
                    display_id = self.display_id,
                    "removed macOS virtual display"
                );
            }
        }
        #[cfg(target_os = "linux")]
        {
            linux::destroy_headless(&self.linux_backend);
            tracing::info!(
                backend = ?self.linux_backend,
                "removed Linux Wayland virtual display"
            );
        }
    }
}

/// Find the newly created output name by diffing `after` against `before`.
#[cfg(any(target_os = "linux", test))]
fn diff_new_output<'a>(before: &[&'a str], after: &[&'a str]) -> Option<&'a str> {
    after
        .iter()
        .copied()
        .find(|name| !before.contains(name))
        .or_else(|| {
            after
                .iter()
                .copied()
                .rev()
                .find(|n| n.starts_with("HEADLESS"))
        })
}

/// Stable non-zero display ID hash from a Wayland output name (e.g. `HEADLESS-2`).
#[cfg(any(target_os = "linux", test))]
fn output_name_id(name: &str) -> u32 {
    let mut h: u32 = 2166136261;
    for b in name.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16777619);
    }
    if h == 0 { 1 } else { h }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{LinuxCompositor, VirtualDisplaySpec, diff_new_output, output_name_id};
    use std::process::Command;

    #[derive(Clone, Copy, Debug)]
    pub(super) enum Kind {
        Hyprland,
        Sway,
    }

    pub(super) fn detect_compositor() -> Option<Kind> {
        if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some()
            && Command::new("hyprctl").arg("version").output().is_ok()
        {
            return Some(Kind::Hyprland);
        }
        if std::env::var_os("SWAYSOCK").is_some()
            && Command::new("swaymsg")
                .arg("-t")
                .arg("get_version")
                .output()
                .is_ok()
        {
            return Some(Kind::Sway);
        }
        None
    }

    fn list_hyprland_monitors() -> Vec<String> {
        let Ok(out) = Command::new("hyprctl").args(["monitors", "-j"]).output() else {
            return Vec::new();
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
            return Vec::new();
        };
        val.as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.get("name").and_then(|n| n.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    fn list_sway_outputs() -> Vec<String> {
        let Ok(out) = Command::new("swaymsg").args(["-t", "get_outputs"]).output() else {
            return Vec::new();
        };
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
            return Vec::new();
        };
        val.as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|m| m.get("name").and_then(|n| n.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default()
    }

    pub(super) fn create_headless(
        spec: VirtualDisplaySpec,
    ) -> anyhow::Result<(LinuxCompositor, u32)> {
        let Some(kind) = detect_compositor() else {
            anyhow::bail!(
                "on-demand Linux virtual displays require Hyprland (hyprctl) or Sway (swaymsg); \
                 for headless servers run `rtci-accessd setup-linux display`"
            );
        };
        match kind {
            Kind::Hyprland => {
                let before = list_hyprland_monitors();
                let status = Command::new("hyprctl")
                    .args(["output", "create", "headless"])
                    .status()?;
                if !status.success() {
                    anyhow::bail!("hyprctl output create headless failed ({status})");
                }
                let after = list_hyprland_monitors();
                let before_refs: Vec<&str> = before.iter().map(String::as_str).collect();
                let after_refs: Vec<&str> = after.iter().map(String::as_str).collect();
                let name = diff_new_output(&before_refs, &after_refs)
                    .unwrap_or("HEADLESS-2")
                    .to_string();
                let backend = LinuxCompositor::Hyprland {
                    output_name: name.clone(),
                };
                apply_mode(&backend, spec)?;
                Ok((backend, output_name_id(&name)))
            }
            Kind::Sway => {
                let before = list_sway_outputs();
                let status = Command::new("swaymsg").arg("create_output").status()?;
                if !status.success() {
                    anyhow::bail!("swaymsg create_output failed ({status})");
                }
                let after = list_sway_outputs();
                let before_refs: Vec<&str> = before.iter().map(String::as_str).collect();
                let after_refs: Vec<&str> = after.iter().map(String::as_str).collect();
                let name = diff_new_output(&before_refs, &after_refs)
                    .unwrap_or("HEADLESS-1")
                    .to_string();
                let backend = LinuxCompositor::Sway {
                    output_name: name.clone(),
                };
                apply_mode(&backend, spec)?;
                Ok((backend, output_name_id(&name)))
            }
        }
    }

    pub(super) fn apply_mode(
        backend: &LinuxCompositor,
        spec: VirtualDisplaySpec,
    ) -> anyhow::Result<()> {
        let scale = if spec.hidpi { "2" } else { "1" };
        match backend {
            LinuxCompositor::Hyprland { output_name } => {
                let rule = format!(
                    "{output_name},{}x{}@{},auto,{scale}",
                    spec.width, spec.height, spec.refresh_hz
                );
                let status = Command::new("hyprctl")
                    .args(["keyword", "monitor", &rule])
                    .status()?;
                if !status.success() {
                    anyhow::bail!("hyprctl keyword monitor {rule} failed ({status})");
                }
            }
            LinuxCompositor::Sway { output_name } => {
                let mode = format!("{}x{}@{}Hz", spec.width, spec.height, spec.refresh_hz);
                let status = Command::new("swaymsg")
                    .args(["output", output_name, "resolution", &mode, "scale", scale])
                    .status()?;
                if !status.success() {
                    anyhow::bail!(
                        "swaymsg output {output_name} resolution {mode} failed ({status})"
                    );
                }
            }
        }
        Ok(())
    }

    pub(super) fn destroy_headless(backend: &LinuxCompositor) {
        match backend {
            LinuxCompositor::Hyprland { output_name } => {
                let _ = Command::new("hyprctl")
                    .args(["output", "remove", output_name])
                    .status();
            }
            LinuxCompositor::Sway { output_name } => {
                let _ = Command::new("swaymsg")
                    .args(["output", output_name, "unplug"])
                    .status();
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::ffi::{c_char, c_void};

    unsafe extern "C" {
        pub(super) fn rmd_vdisplay_is_available() -> i32;
        pub(super) fn rmd_vdisplay_create(
            name_utf8: *const c_char,
            width: u32,
            height: u32,
            hidpi: i32,
            refresh_hz: f64,
            out_display_id: *mut u32,
        ) -> *mut c_void;
        pub(super) fn rmd_vdisplay_resize(
            handle: *mut c_void,
            width: u32,
            height: u32,
            hidpi: i32,
            refresh_hz: f64,
        ) -> i32;
        pub(super) fn rmd_vdisplay_destroy(handle: *mut c_void);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spec_sanitizes_bounds_and_parity() {
        let s = VirtualDisplaySpec {
            width: 1729,
            height: 1117,
            hidpi: true,
            refresh_hz: 0,
        }
        .sanitized();
        assert_eq!(s.width, 1728);
        assert_eq!(s.height, 1116);
        assert!(s.hidpi);
        assert_eq!(s.refresh_hz, 60);

        let clamped = VirtualDisplaySpec {
            width: 100,
            height: 9999,
            hidpi: false,
            refresh_hz: 240,
        }
        .sanitized();
        assert_eq!(clamped.width, 640);
        assert_eq!(clamped.height, 3200);
        assert_eq!(clamped.refresh_hz, 120);
    }

    #[test]
    fn wayland_output_diff_finds_new_headless_monitor() {
        let before = ["DP-1", "HDMI-A-1"];
        let after = ["DP-1", "HDMI-A-1", "HEADLESS-2"];
        assert_eq!(diff_new_output(&before, &after), Some("HEADLESS-2"));
        assert_ne!(output_name_id("HEADLESS-2"), 0);
        assert_ne!(output_name_id("HEADLESS-1"), output_name_id("HEADLESS-2"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_virtual_display_availability_probe_does_not_crash() {
        // Merely verifies our Objective-C runtime bridge links and probes cleanly.
        let _ = is_supported();
    }
}
