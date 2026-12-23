//! Windows screen capture backend: DXGI Desktop Duplication with automatic GDI
//! `BitBlt` fallback (for RDP, headless VMs, UAC/secure-desktop transitions, or
//! non-WDDM virtual adapters).
//!
//! Exposes the same three entry points as `rtci_capture` (`list_displays`,
//! `primary_monitor_rect`, `start_capture`) and emits `rtci_capture::Frame`s
//! in `PixelFormat::Bgra`, so `CaptureController` works identically across
//! macOS, Linux, and Windows.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Once, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bytes::Bytes;
use rtci_capture::{
    CaptureConfig, CaptureSession, CropRect, DisplayInfo, Frame, MonitorRect, PixelFormat, Scaler,
};
use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_FOUND, DXGI_ERROR_WAIT_TIMEOUT,
    DXGI_OUTDUPL_FRAME_INFO, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetMonitorInfoW, HDC,
    HMONITOR, MONITORINFO, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CURSOR_SHOWING, CURSORINFO, DI_NORMAL, DrawIconEx, GetCursorInfo, GetIconInfo,
    GetSystemMetrics, ICONINFO, MONITORINFOF_PRIMARY, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};
use windows::core::{BOOL, Interface};

static DPI_INIT: Once = Once::new();

fn ensure_dpi_aware() {
    DPI_INIT.call_once(|| {
        // SAFETY: safe Win32 process-wide DPI awareness call; returns Err if
        // already set by manifest or another library, which is fine.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    });
}

#[derive(Clone, Debug)]
struct WinMonitor {
    left: i32,
    top: i32,
    width: u32,
    height: u32,
    primary: bool,
}

unsafe extern "system" fn enum_monitor_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let list = unsafe { &mut *(lparam.0 as *mut Vec<WinMonitor>) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetMonitorInfoW(hmon, &mut info) }.as_bool() {
        let r = info.rcMonitor;
        let w = (r.right - r.left).max(0) as u32;
        let h = (r.bottom - r.top).max(0) as u32;
        if w > 0 && h > 0 {
            list.push(WinMonitor {
                left: r.left,
                top: r.top,
                width: w,
                height: h,
                primary: (info.dwFlags & MONITORINFOF_PRIMARY) != 0,
            });
        }
    }
    BOOL(1)
}

fn enumerate_monitors() -> Vec<WinMonitor> {
    ensure_dpi_aware();
    let mut list: Vec<WinMonitor> = Vec::new();
    // SAFETY: `enum_monitor_cb` reads/pushes `list` synchronously before returning.
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitor_cb),
            LPARAM(&mut list as *mut Vec<WinMonitor> as isize),
        )
    };
    // Keep primary display at index 0 to match macOS/Linux conventions.
    list.sort_by_key(|m| (!m.primary, m.left, m.top));
    if list.is_empty() {
        let (vx, vy, vw, vh) = virtual_screen_bounds();
        if vw > 0 && vh > 0 {
            list.push(WinMonitor {
                left: vx,
                top: vy,
                width: vw,
                height: vh,
                primary: true,
            });
        }
    }
    list
}

fn virtual_screen_bounds() -> (i32, i32, u32, u32) {
    ensure_dpi_aware();
    // SAFETY: constant system metric queries.
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(0) as u32;
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(0) as u32;
        (x, y, w, h)
    }
}

/// Enumerate attached Windows displays (primary display is index `0`).
pub fn list_displays() -> anyhow::Result<Vec<DisplayInfo>> {
    Ok(enumerate_monitors()
        .into_iter()
        .enumerate()
        .map(|(index, m)| DisplayInfo {
            index,
            width: m.width,
            height: m.height,
        })
        .collect())
}

/// Placement of the primary monitor inside the Windows virtual desktop bounding
/// box, used for multi-monitor absolute pointer mapping.
pub fn primary_monitor_rect() -> Option<MonitorRect> {
    let mons = enumerate_monitors();
    let primary = mons.first()?;
    let (vx, vy, vw, vh) = virtual_screen_bounds();
    if vw == 0 || vh == 0 {
        return None;
    }
    Some(MonitorRect {
        ox: (primary.left - vx) as f64,
        oy: (primary.top - vy) as f64,
        mw: primary.width as f64,
        mh: primary.height as f64,
        dw: vw as f64,
        dh: vh as f64,
    })
}

struct WinCaptureSession {
    stop_flag: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl WinCaptureSession {
    fn shutdown(&mut self) {
        self.stop_flag.store(true, Ordering::Relaxed);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for WinCaptureSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl CaptureSession for WinCaptureSession {
    fn stop(mut self: Box<Self>) {
        self.shutdown();
    }
}

/// Start capturing `display_index` on Windows. Prefers GPU-accelerated DXGI
/// Desktop Duplication and automatically falls back to GDI `BitBlt` when DXGI
/// is unavailable (RDP, headless VM, or `RMD_WIN_CAPTURE=gdi`).
pub fn start_capture(
    config: CaptureConfig,
    display_index: usize,
    frame_tx: mpsc::Sender<Frame>,
) -> anyhow::Result<Box<dyn CaptureSession>> {
    ensure_dpi_aware();
    let mons = enumerate_monitors();
    let monitor = mons
        .get(display_index)
        .or_else(|| mons.first())
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("no Windows display available for capture"))?;

    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_worker = stop_flag.clone();
    let force_gdi = std::env::var("RMD_WIN_CAPTURE")
        .map(|v| v.eq_ignore_ascii_case("gdi"))
        .unwrap_or(false);

    let join = thread::Builder::new()
        .name("rmd-win-capture".into())
        .spawn(move || {
            capture_worker(
                config,
                display_index,
                monitor,
                force_gdi,
                stop_worker,
                frame_tx,
            );
        })?;

    Ok(Box::new(WinCaptureSession {
        stop_flag,
        join: Some(join),
    }))
}

fn capture_ts(config: &CaptureConfig, frame_index: u64) -> u64 {
    if let Some(ref clk) = config.clock {
        clk()
    } else {
        frame_index.saturating_mul(1_000_000) / u64::from(config.fps.max(1))
    }
}

fn emit_bgra_frame(
    scaler: &mut Scaler,
    config: &CaptureConfig,
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    frame_index: u64,
    frame_tx: &mpsc::Sender<Frame>,
) -> bool {
    let dst_w = config.width.max(2) & !1;
    let dst_h = config.height.max(2) & !1;
    let src_stride = src_w * 4;
    let ts = capture_ts(config, frame_index);

    let frame = if src_w == dst_w && src_h == dst_h {
        Frame {
            width: src_w,
            height: src_h,
            bytes_per_row: src_stride,
            format: PixelFormat::Bgra,
            data: Bytes::copy_from_slice(src_bgra),
            capture_ts_micros: ts,
        }
    } else {
        let full = CropRect::FULL;
        match scaler.crop_scale(src_bgra, src_w, src_h, src_stride, full, dst_w, dst_h) {
            Some(scaled) => Frame {
                width: dst_w,
                height: dst_h,
                bytes_per_row: dst_w * 4,
                format: PixelFormat::Bgra,
                data: Bytes::copy_from_slice(scaled),
                capture_ts_micros: ts,
            },
            None => Frame {
                width: src_w,
                height: src_h,
                bytes_per_row: src_stride,
                format: PixelFormat::Bgra,
                data: Bytes::copy_from_slice(src_bgra),
                capture_ts_micros: ts,
            },
        }
    };

    frame_tx.send(frame).is_ok()
}

fn capture_worker(
    config: CaptureConfig,
    display_index: usize,
    monitor: WinMonitor,
    force_gdi: bool,
    stop: Arc<AtomicBool>,
    frame_tx: mpsc::Sender<Frame>,
) {
    let mut scaler = Scaler::new();
    let mut frame_index: u64 = 0;

    while !stop.load(Ordering::Relaxed) {
        if !force_gdi {
            match init_dxgi_duplicator(&monitor, display_index) {
                Ok(mut dup) => {
                    tracing::info!(
                        display = display_index,
                        width = dup.width,
                        height = dup.height,
                        "Windows screen capture: DXGI Desktop Duplication active"
                    );
                    let exit = run_dxgi_loop(
                        &mut dup,
                        &config,
                        &mut scaler,
                        &mut frame_index,
                        &stop,
                        &frame_tx,
                    );
                    match exit {
                        LoopExit::Stopped | LoopExit::SinkClosed => return,
                        LoopExit::Reinit => {
                            tracing::debug!("DXGI access lost; reinitializing capture");
                            thread::sleep(Duration::from_millis(200));
                            continue;
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "DXGI Desktop Duplication unavailable; falling back to GDI BitBlt"
                    );
                }
            }
        }

        // Fallback: GDI BitBlt (works in RDP, headless VMs, and secure-desktop fallback).
        tracing::info!(
            display = display_index,
            width = monitor.width,
            height = monitor.height,
            "Windows screen capture: GDI BitBlt active"
        );
        match run_gdi_loop(
            &monitor,
            &config,
            &mut scaler,
            &mut frame_index,
            &stop,
            &frame_tx,
        ) {
            LoopExit::Stopped | LoopExit::SinkClosed => return,
            LoopExit::Reinit => {
                thread::sleep(Duration::from_millis(250));
            }
        }
    }
}

enum LoopExit {
    Stopped,
    SinkClosed,
    Reinit,
}

struct DxgiDuplicator {
    _device: ID3D11Device,
    context: ID3D11DeviceContext,
    duplication: IDXGIOutputDuplication,
    staging: ID3D11Texture2D,
    width: u32,
    height: u32,
}

fn init_dxgi_duplicator(
    target: &WinMonitor,
    display_index: usize,
) -> anyhow::Result<DxgiDuplicator> {
    let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1()? };

    let mut chosen: Option<(IDXGIAdapter1, IDXGIOutput1, u32, u32)> = None;
    let mut fallback: Option<(IDXGIAdapter1, IDXGIOutput1, u32, u32)> = None;
    let mut seen_outputs = 0usize;

    let mut adapter_idx = 0u32;
    loop {
        let adapter = match unsafe { factory.EnumAdapters1(adapter_idx) } {
            Ok(a) => a,
            Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
            Err(e) => return Err(e.into()),
        };
        adapter_idx += 1;

        let mut out_idx = 0u32;
        loop {
            let output = match unsafe { adapter.EnumOutputs(out_idx) } {
                Ok(o) => o,
                Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(e) => return Err(e.into()),
            };
            out_idx += 1;

            let desc = unsafe { output.GetDesc()? };
            if !desc.AttachedToDesktop.as_bool() {
                continue;
            }
            let r = desc.DesktopCoordinates;
            let w = (r.right - r.left).max(0) as u32;
            let h = (r.bottom - r.top).max(0) as u32;
            if w == 0 || h == 0 {
                continue;
            }

            let out1: IDXGIOutput1 = output.cast()?;
            if r.left == target.left
                && r.top == target.top
                && w == target.width
                && h == target.height
            {
                chosen = Some((adapter.clone(), out1, w, h));
                break;
            }
            if seen_outputs == display_index || fallback.is_none() {
                fallback = Some((adapter.clone(), out1, w, h));
            }
            seen_outputs += 1;
        }
        if chosen.is_some() {
            break;
        }
    }

    let (adapter, output1, width, height) = chosen
        .or(fallback)
        .ok_or_else(|| anyhow::anyhow!("no DXGI output attached to desktop"))?;

    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    unsafe {
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )?;
    }
    let device = device.ok_or_else(|| anyhow::anyhow!("D3D11CreateDevice returned null device"))?;
    let context =
        context.ok_or_else(|| anyhow::anyhow!("D3D11CreateDevice returned null context"))?;

    let duplication = unsafe { output1.DuplicateOutput(&device)? };

    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut staging: Option<ID3D11Texture2D> = None;
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut staging))?;
    }
    let staging = staging.ok_or_else(|| anyhow::anyhow!("CreateTexture2D returned null"))?;

    Ok(DxgiDuplicator {
        _device: device,
        context,
        duplication,
        staging,
        width,
        height,
    })
}

fn run_dxgi_loop(
    dup: &mut DxgiDuplicator,
    config: &CaptureConfig,
    scaler: &mut Scaler,
    frame_index: &mut u64,
    stop: &Arc<AtomicBool>,
    frame_tx: &mpsc::Sender<Frame>,
) -> LoopExit {
    let fps = config.fps.clamp(1, 120);
    let interval = Duration::from_nanos(1_000_000_000 / u64::from(fps));
    let timeout_ms = (interval.as_millis() as u32).clamp(8, 50);
    let row_bytes = (dup.width * 4) as usize;
    let mut scratch = vec![0u8; row_bytes * dup.height as usize];
    let mut last_emit = Instant::now() - interval;

    while !stop.load(Ordering::Relaxed) {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;

        match unsafe {
            dup.duplication
                .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
        } {
            Ok(()) => {}
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => continue,
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => return LoopExit::Reinit,
            Err(e) => {
                tracing::warn!(error = %e, "DXGI AcquireNextFrame failed");
                return LoopExit::Reinit;
            }
        }

        // Always release the DXGI frame before continuing or returning.
        let copy_result = (|| -> anyhow::Result<bool> {
            let Some(res) = resource else {
                return Ok(false);
            };
            let tex: ID3D11Texture2D = res.cast()?;
            unsafe {
                dup.context.CopyResource(&dup.staging, &tex);
                let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                dup.context
                    .Map(&dup.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
                let src_pitch = mapped.RowPitch as usize;
                let src_ptr = mapped.pData as *const u8;
                if src_pitch == row_bytes {
                    std::ptr::copy_nonoverlapping(src_ptr, scratch.as_mut_ptr(), scratch.len());
                } else {
                    for y in 0..(dup.height as usize) {
                        std::ptr::copy_nonoverlapping(
                            src_ptr.add(y * src_pitch),
                            scratch.as_mut_ptr().add(y * row_bytes),
                            row_bytes,
                        );
                    }
                }
                dup.context.Unmap(&dup.staging, 0);
            }
            Ok(true)
        })();

        let _ = unsafe { dup.duplication.ReleaseFrame() };

        match copy_result {
            Ok(true) => {
                // Pace frames so rapid cursor/dirty updates don't exceed target FPS.
                let now = Instant::now();
                if now.duration_since(last_emit) < interval.mul_f32(0.75) {
                    continue;
                }
                last_emit = now;
                let idx = *frame_index;
                *frame_index = idx.wrapping_add(1);
                if !emit_bgra_frame(
                    scaler, config, &scratch, dup.width, dup.height, idx, frame_tx,
                ) {
                    return LoopExit::SinkClosed;
                }
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(error = %e, "DXGI staging copy failed");
                return LoopExit::Reinit;
            }
        }
    }
    LoopExit::Stopped
}

fn run_gdi_loop(
    monitor: &WinMonitor,
    config: &CaptureConfig,
    scaler: &mut Scaler,
    frame_index: &mut u64,
    stop: &Arc<AtomicBool>,
    frame_tx: &mpsc::Sender<Frame>,
) -> LoopExit {
    let w = monitor.width as i32;
    let h = monitor.height as i32;
    let screen_dc = unsafe { GetDC(None) };
    if screen_dc.is_invalid() {
        return LoopExit::Reinit;
    }
    let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
    if mem_dc.is_invalid() {
        unsafe {
            let _ = ReleaseDC(None, screen_dc);
        }
        return LoopExit::Reinit;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // negative = top-down 32-bit BGRA
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bits_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let dib = match unsafe {
        CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    } {
        Ok(b) if !b.is_invalid() && !bits_ptr.is_null() => b,
        _ => {
            unsafe {
                let _ = DeleteDC(mem_dc);
                let _ = ReleaseDC(None, screen_dc);
            }
            return LoopExit::Reinit;
        }
    };

    let old_obj = unsafe { SelectObject(mem_dc, dib.into()) };
    let byte_len = (monitor.width as usize) * (monitor.height as usize) * 4;
    let interval = Duration::from_nanos(1_000_000_000 / u64::from(config.fps.clamp(1, 60)));

    let mut exit = LoopExit::Stopped;
    while !stop.load(Ordering::Relaxed) {
        let tick_start = Instant::now();
        let ok = unsafe {
            BitBlt(
                mem_dc,
                0,
                0,
                w,
                h,
                Some(screen_dc),
                monitor.left,
                monitor.top,
                SRCCOPY | CAPTUREBLT,
            )
        };
        if ok.is_err() {
            exit = LoopExit::Reinit;
            break;
        }

        if config.show_cursor {
            draw_cursor_onto_dc(mem_dc, monitor.left, monitor.top);
        }

        // SAFETY: `bits_ptr` points to the DIB backing `byte_len` bytes, alive until DeleteObject.
        let slice = unsafe { std::slice::from_raw_parts(bits_ptr as *const u8, byte_len) };
        let idx = *frame_index;
        *frame_index = idx.wrapping_add(1);
        if !emit_bgra_frame(
            scaler,
            config,
            slice,
            monitor.width,
            monitor.height,
            idx,
            frame_tx,
        ) {
            exit = LoopExit::SinkClosed;
            break;
        }

        let elapsed = tick_start.elapsed();
        if elapsed < interval {
            thread::sleep(interval - elapsed);
        }
    }

    unsafe {
        let _ = SelectObject(mem_dc, old_obj);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(None, screen_dc);
    }
    exit
}

fn draw_cursor_onto_dc(hdc: HDC, origin_x: i32, origin_y: i32) {
    let mut ci = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    if unsafe { GetCursorInfo(&mut ci) }.is_err()
        || ci.flags != CURSOR_SHOWING
        || ci.hCursor.is_invalid()
    {
        return;
    }
    let mut ii = ICONINFO::default();
    let (hot_x, hot_y) = if unsafe { GetIconInfo(ci.hCursor.into(), &mut ii) }.is_ok() {
        let hx = ii.xHotspot as i32;
        let hy = ii.yHotspot as i32;
        unsafe {
            if !ii.hbmMask.is_invalid() {
                let _ = DeleteObject(ii.hbmMask.into());
            }
            if !ii.hbmColor.is_invalid() {
                let _ = DeleteObject(ii.hbmColor.into());
            }
        }
        (hx, hy)
    } else {
        (0, 0)
    };
    let x = ci.ptScreenPos.x - origin_x - hot_x;
    let y = ci.ptScreenPos.y - origin_y - hot_y;
    unsafe {
        let _ = DrawIconEx(hdc, x, y, ci.hCursor.into(), 0, 0, 0, None, DI_NORMAL);
    }
}
