//! Host-side virtual display management ("Match Screen").
//!
//! On macOS, creates a native CoreGraphics HiDPI virtual monitor via
//! runtime-resolved `CGVirtualDisplay` (no private symbol linkage; degrades
//! cleanly if unavailable). The display is automatically torn down on [`Drop`]
//! so disconnecting or toggling off never leaves an orphan monitor behind.
//!
//! On other platforms, returns an explicit unsupported error (Linux headless
//! virtual displays are managed via Wayland/VKMS in `setup-linux display`).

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

/// Whether the current OS supports on-demand virtual displays.
pub fn is_supported() -> bool {
    #[cfg(target_os = "macos")]
    {
        // SAFETY: pure runtime Obj-C class lookup (NSClassFromString).
        unsafe { macos::rmd_vdisplay_is_available() != 0 }
    }
    #[cfg(not(target_os = "macos"))]
    {
        false
    }
}

/// Owning handle to a live virtual display. Dropping it removes the display
/// from the host desktop immediately.
pub struct VirtualDisplay {
    #[cfg(target_os = "macos")]
    handle: *mut std::ffi::c_void,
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
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (name, spec);
            anyhow::bail!("on-demand virtual displays are currently supported on macOS only")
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
        #[cfg(not(target_os = "macos"))]
        {
            let _ = spec;
            anyhow::bail!("on-demand virtual displays are currently supported on macOS only")
        }
    }

    /// OS display identifier (`CGDirectDisplayID` on macOS).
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

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_virtual_display_availability_probe_does_not_crash() {
        // Merely verifies our Objective-C runtime bridge links and probes cleanly.
        let _ = is_supported();
    }
}
