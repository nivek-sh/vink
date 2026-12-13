//! Windows.Graphics.Capture engine: captures a window (or the primary
//! monitor) through DWM's composition, so it sees flip-model swap chains and
//! windows that DXGI desktop duplication returns black for inside a Child
//! Session.
//!
//! Setting up a capture costs ~200 ms (device, frame pool, session, first
//! frame), so captures stay alive per target. WGC only delivers a frame when
//! the target's content changes: a `FrameArrived` handler copies each new
//! frame on the GPU into a "latest" texture, and a request copies that
//! texture to the CPU. Captures unused for [`IDLE_TIMEOUT`] are closed.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint};
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};
use windows::core::Interface;

use crate::capture::{RawImage, crop_bgra_to_rgba};
use crate::provenance::Area;

/// How long to wait for the first frame of a new capture.
const FIRST_FRAME_TIMEOUT: Duration = Duration::from_millis(1500);
/// Captures unused for this long are closed.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// At most this many targets are captured at once; the least recently used
/// one is closed to make room.
const MAX_CAPTURES: usize = 8;
/// After a target fails, WGC is not retried on it for this long, so `auto`
/// falls back right away instead of waiting for a frame every time.
const RETRY_AFTER_FAILURE: Duration = Duration::from_secs(10);
const PIXEL_FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const BUFFERS: i32 = 2;
/// Least time between two frames Windows delivers. Its own default is about
/// one 60 Hz frame. The session composes every 15 ms, so that default drops
/// every other frame.
const MIN_UPDATE_INTERVAL: Duration = Duration::from_millis(1);
/// Frames whose redrawn region is remembered, for `changed since`.
const HISTORY: usize = 512;
/// Frame arrival timestamps kept per capture for FPS/frametime stats.
const TIMING_HISTORY: usize = 4096;
/// Grace period to keep a closed window's last GPU frame available for crash forensics.
const DEAD_WINDOW_GRACE: Duration = Duration::from_secs(5);
/// How often to ask Windows whether the session was connected again.
const RECONNECT_CHECK: Duration = Duration::from_millis(500);

/// Numbers every frame of every capture, so a number never names two
/// frames, even across captures that were closed and started again.
static FRAME_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn is_supported() -> bool {
    GraphicsCaptureSession::IsSupported().unwrap_or(false)
}

/// D3D11 objects shared by the request thread and WGC's frame threads. The
/// device is multithread-protected and the immediate context is only used
/// under `context`'s lock.
struct Gpu {
    device: ID3D11Device,
    context: Mutex<ID3D11DeviceContext>,
    winrt: IDirect3DDevice,
}

// SAFETY: the device is thread-safe (and multithread-protected), the context
// is only touched under its mutex, and IDirect3DDevice is agile.
unsafe impl Send for Gpu {}
unsafe impl Sync for Gpu {}

impl Gpu {
    fn new() -> Result<Self> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                Default::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .context("D3D11CreateDevice failed")?;
        }
        let device = device.context("D3D11CreateDevice returned no device")?;
        let context = context.context("D3D11CreateDevice returned no context")?;
        if let Ok(mt) = device.cast::<ID3D11Multithread>() {
            unsafe {
                let _ = mt.SetMultithreadProtected(true);
            }
        }
        let dxgi: IDXGIDevice = device.cast()?;
        let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .context("CreateDirect3D11DeviceFromDXGIDevice failed")?
            .cast()?;
        Ok(Self {
            device,
            context: Mutex::new(context),
            winrt,
        })
    }

    fn context(&self) -> MutexGuard<'_, ID3D11DeviceContext> {
        self.context.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn texture(&self, like: &D3D11_TEXTURE2D_DESC, staging: bool) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            MipLevels: 1,
            ArraySize: 1,
            Usage: if staging {
                D3D11_USAGE_STAGING
            } else {
                D3D11_USAGE_DEFAULT
            },
            BindFlags: 0,
            CPUAccessFlags: if staging {
                D3D11_CPU_ACCESS_READ.0 as u32
            } else {
                0
            },
            MiscFlags: 0,
            ..*like
        };
        let mut texture = None;
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture)) }
            .context("CreateTexture2D failed")?;
        texture.context("CreateTexture2D returned no texture")
    }
}

fn same_size(a: &D3D11_TEXTURE2D_DESC, b: &D3D11_TEXTURE2D_DESC) -> bool {
    a.Width == b.Width && a.Height == b.Height
}

/// Timestamp of one frame delivered by WGC.
#[derive(Clone, Copy, Debug)]
pub struct FrameSample {
    /// `Direct3D11CaptureFrame::SystemRelativeTime` in 100 ns ticks (DWM clock).
    pub sys_rel_100ns: Option<i64>,
    /// Wall monotonic instant when `FrameArrived` fired.
    pub arrived: Instant,
}

/// Snapshot of WGC frame timing and session health for a captured window.
#[derive(Clone, Debug)]
pub struct WgcTimingSnapshot {
    pub hwnd: isize,
    pub total_frames: u64,
    pub samples: Vec<FrameSample>,
    pub last_frame_ago_ms: Option<u64>,
    pub last_read_ago_ms: Option<u64>,
    pub capture_error: Option<String>,
}

/// The newest frame of one capture, kept on the GPU.
#[derive(Default)]
struct Latest {
    texture: Option<ID3D11Texture2D>,
    desc: D3D11_TEXTURE2D_DESC,
    /// Visible part of the texture (the window can be smaller than the pool).
    width: u32,
    height: u32,
    /// Frames received so far; 0 until the first one.
    frames: u64,
    /// Number of the newest frame (see [`FRAME_SEQ`]).
    seq: u64,
    /// Region each recent frame redrew (texture pixels), by frame number;
    /// `None` when unknown.
    history: VecDeque<(u64, Option<RECT>)>,
    /// Recent frame arrival timestamps for FPS / frametime calculations.
    frame_times: VecDeque<FrameSample>,
    last_frame_at: Option<Instant>,
    error: Option<String>,
}

impl Latest {
    /// Region redrawn by the frames after frame `since` (texture pixels):
    /// an empty rectangle when none came, `None` when unknown (`since` is
    /// not one of this capture's recent frames).
    fn changed_since(&self, since: u64) -> Option<RECT> {
        if since == self.seq {
            return Some(RECT::default());
        }
        let at = self.history.iter().position(|(n, _)| *n == since)?;
        self.history
            .iter()
            .skip(at + 1)
            .try_fold(RECT::default(), |acc, (_, r)| Some(union(acc, (*r)?)))
    }
}

fn is_empty(r: &RECT) -> bool {
    r.right <= r.left || r.bottom <= r.top
}

fn union(a: RECT, b: RECT) -> RECT {
    if is_empty(&a) {
        return b;
    }
    if is_empty(&b) {
        return a;
    }
    RECT {
        left: a.left.min(b.left),
        top: a.top.min(b.top),
        right: a.right.max(b.right),
        bottom: a.bottom.max(b.bottom),
    }
}

/// The part of `r` inside `crop`, relative to `crop`.
fn clip_to(r: RECT, crop: RECT) -> RECT {
    let c = RECT {
        left: r.left.max(crop.left) - crop.left,
        top: r.top.max(crop.top) - crop.top,
        right: r.right.min(crop.right) - crop.left,
        bottom: r.bottom.min(crop.bottom) - crop.top,
    };
    if is_empty(&c) { RECT::default() } else { c }
}

/// Union of the regions a frame redrew, when Windows reports them
/// (Windows 11 24H2 and later).
fn dirty_region(frame: &Direct3D11CaptureFrame) -> Option<RECT> {
    let regions = frame.DirtyRegions().ok()?;
    let mut acc = RECT::default();
    for i in 0..regions.Size().ok()? {
        let r = regions.GetAt(i).ok()?;
        acc = union(
            acc,
            RECT {
                left: r.X,
                top: r.Y,
                right: r.X + r.Width,
                bottom: r.Y + r.Height,
            },
        );
    }
    Some(acc)
}

struct Shared {
    gpu: Arc<Gpu>,
    latest: Mutex<Latest>,
    arrived: Condvar,
}

// SAFETY: the texture in `latest` is only used under its mutex together with
// the context lock.
unsafe impl Send for Shared {}
unsafe impl Sync for Shared {}

impl Shared {
    fn latest(&self) -> MutexGuard<'_, Latest> {
        self.latest.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait_for_frame(&self) -> Result<()> {
        let deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
        let mut latest = self.latest();
        while latest.frames == 0 {
            if let Some(e) = &latest.error {
                bail!("Windows.Graphics.Capture failed: {e}");
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("Windows.Graphics.Capture delivered no frame within {FIRST_FRAME_TIMEOUT:?}");
            }
            latest = self
                .arrived
                .wait_timeout(latest, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        Ok(())
    }

    /// Called on a WGC thread for every new frame.
    fn on_frame(&self, pool: &Direct3D11CaptureFramePool) {
        let Ok(frame) = pool.TryGetNextFrame() else {
            return;
        };
        let result = self.store(&frame, pool);
        let _ = frame.Close();
        let mut latest = self.latest();
        match result {
            Ok(()) => latest.error = None,
            Err(e) => latest.error = Some(format!("{e:#}")),
        }
        drop(latest);
        self.arrived.notify_all();
    }

    fn store(
        &self,
        frame: &Direct3D11CaptureFrame,
        pool: &Direct3D11CaptureFramePool,
    ) -> Result<()> {
        let content = frame.ContentSize()?;
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let source: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { source.GetDesc(&mut desc) };

        let mut latest = self.latest();
        let texture = match &latest.texture {
            Some(t) if same_size(&latest.desc, &desc) => t.clone(),
            _ => {
                let t = self.gpu.texture(&desc, false)?;
                latest.texture = Some(t.clone());
                latest.desc = desc;
                t
            }
        };
        unsafe { self.gpu.context().CopyResource(&texture, &source) };
        let width = (content.Width.max(0) as u32).min(desc.Width);
        let height = (content.Height.max(0) as u32).min(desc.Height);
        let resized = (width, height) != (latest.width, latest.height);
        latest.width = width;
        latest.height = height;
        latest.frames += 1;
        let n = FRAME_SEQ.fetch_add(1, Ordering::Relaxed);
        latest.seq = n;
        let arrived = Instant::now();
        let sys_rel_100ns = frame.SystemRelativeTime().ok().map(|t| t.Duration);
        latest.last_frame_at = Some(arrived);
        if latest.frame_times.len() >= TIMING_HISTORY {
            latest.frame_times.pop_front();
        }
        latest.frame_times.push_back(FrameSample {
            sys_rel_100ns,
            arrived,
        });
        let dirty = if resized { None } else { dirty_region(frame) };
        if latest.history.len() >= HISTORY {
            latest.history.pop_front();
        }
        latest.history.push_back((n, dirty));
        drop(latest);

        // The window was resized: later frames use buffers of the new size.
        if content.Width as u32 != desc.Width || content.Height as u32 != desc.Height {
            pool.Recreate(&self.gpu.winrt, PIXEL_FORMAT, BUFFERS, content)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Target {
    Monitor,
    Window(isize),
}

struct Capture {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    shared: Arc<Shared>,
    staging: Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)>,
    created: Instant,
    last_used: Instant,
    last_read_at: Option<Instant>,
    pid: Option<u32>,
    pinned_run: Option<String>,
    dead_since: Option<Instant>,
}

impl Capture {
    fn start(gpu: &Arc<Gpu>, target: Target) -> Result<Self> {
        let pid = match target {
            Target::Window(h) => {
                let mut pid = 0u32;
                unsafe { GetWindowThreadProcessId(HWND(h as *mut _), Some(&mut pid)) };
                (pid != 0).then_some(pid)
            }
            Target::Monitor => None,
        };
        let item = item_for(target)?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &gpu.winrt,
            PIXEL_FORMAT,
            BUFFERS,
            item.Size()?,
        )
        .context("Creating the capture frame pool failed")?;
        let shared = Arc::new(Shared {
            gpu: gpu.clone(),
            latest: Mutex::new(Latest::default()),
            arrived: Condvar::new(),
        });
        let handler_shared = shared.clone();
        pool.FrameArrived(&TypedEventHandler::new(
            move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
                if let Some(pool) = pool.as_ref() {
                    handler_shared.on_frame(pool);
                }
                Ok(())
            },
        ))?;
        let session = pool.CreateCaptureSession(&item)?;
        // Optional features of newer Windows builds.
        let _ = session.SetIsCursorCaptureEnabled(false);
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetMinUpdateInterval(MIN_UPDATE_INTERVAL.into());
        session.StartCapture().context("StartCapture failed")?;
        let now = Instant::now();
        Ok(Self {
            pool,
            session,
            shared,
            staging: None,
            created: now,
            last_used: now,
            last_read_at: None,
            pid,
            pinned_run: None,
            dead_since: None,
        })
    }

    /// Copies whatever frame is already cached on the GPU to CPU without
    /// waiting. Works even after the target window has closed.
    fn read_cached(&mut self) -> Result<RawImage> {
        let latest = self.shared.latest();
        if latest.frames == 0 {
            bail!("No cached WGC frame yet");
        }
        let texture = latest.texture.clone().context("No frame texture")?;
        let desc = latest.desc;
        let (width, height, seq) = (latest.width, latest.height, latest.seq);

        let gpu = &self.shared.gpu;
        let staging = match &self.staging {
            Some((t, d)) if same_size(d, &desc) => t.clone(),
            _ => {
                let t = gpu.texture(&desc, true)?;
                self.staging = Some((t.clone(), desc));
                t
            }
        };
        let context = gpu.context();
        unsafe { context.CopyResource(&staging, &texture) };
        drop(latest);

        let crop = RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .context("Mapping the staging texture failed")?;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                mapped.pData as *const u8,
                mapped.RowPitch as usize * desc.Height as usize,
            )
        };
        let cropped = crop_bgra_to_rgba(bytes, mapped.RowPitch as usize, width, height, Some(crop));
        unsafe { context.Unmap(&staging, 0) };
        let (width, height, rgba) = cropped?;
        self.last_read_at = Some(Instant::now());
        Ok(RawImage {
            width,
            height,
            rgba,
            method: "wgc",
            area: Some(Area::FrameBounds),
            content_seq: Some(seq),
            changed: None,
        })
    }

    /// Copies the newest frame to the CPU after the first one arrived.
    fn read(&mut self, crop: Option<RECT>, since: Option<u64>) -> Result<RawImage> {
        let latest = self.shared.latest();
        let texture = latest.texture.clone().context("No frame texture")?;
        let desc = latest.desc;
        let (width, height, seq) = (latest.width, latest.height, latest.seq);
        let changed = since.and_then(|n| latest.changed_since(n));

        let gpu = &self.shared.gpu;
        let staging = match &self.staging {
            Some((t, d)) if same_size(d, &desc) => t.clone(),
            _ => {
                let t = gpu.texture(&desc, true)?;
                self.staging = Some((t.clone(), desc));
                t
            }
        };
        let context = gpu.context();
        unsafe { context.CopyResource(&staging, &texture) };
        // The frame thread may now replace `latest`; the copy is queued.
        drop(latest);

        let crop = crop.unwrap_or(RECT {
            left: 0,
            top: 0,
            right: width as i32,
            bottom: height as i32,
        });
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)) }
            .context("Mapping the staging texture failed")?;
        let bytes = unsafe {
            std::slice::from_raw_parts(
                mapped.pData as *const u8,
                mapped.RowPitch as usize * desc.Height as usize,
            )
        };
        let cropped = crop_bgra_to_rgba(bytes, mapped.RowPitch as usize, width, height, Some(crop));
        unsafe { context.Unmap(&staging, 0) };
        let (width, height, rgba) = cropped?;
        self.last_read_at = Some(Instant::now());
        Ok(RawImage {
            width,
            height,
            rgba,
            method: "wgc",
            area: None,
            content_seq: Some(seq),
            changed: changed.map(|r| clip_to(r, crop)),
        })
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn item_for(target: Target) -> Result<GraphicsCaptureItem> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    unsafe {
        match target {
            Target::Window(h) => interop
                .CreateForWindow(HWND(h as *mut _))
                .context("Could not capture the window with Windows.Graphics.Capture"),
            Target::Monitor => interop
                .CreateForMonitor(MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY))
                .context("Could not capture the primary monitor with Windows.Graphics.Capture"),
        }
    }
}

/// Where the window's client area sits inside a window capture, which
/// covers the DWM frame bounds (no invisible resize borders).
fn client_crop(hwnd: isize) -> Result<RECT> {
    let mut frame = RECT::default();
    unsafe {
        DwmGetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&mut frame as *mut RECT).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
        .context("DwmGetWindowAttribute(EXTENDED_FRAME_BOUNDS) failed")?;
    }
    let client = crate::process::window_client_screen_rect(hwnd)?;
    Ok(RECT {
        left: client.left - frame.left,
        top: client.top - frame.top,
        right: client.right - frame.left,
        bottom: client.bottom - frame.top,
    })
}

#[derive(Default)]
struct Engine {
    gpu: Option<Arc<Gpu>>,
    captures: HashMap<Target, Capture>,
    failed: HashMap<Target, Instant>,
    /// When the session was last connected, and when that was asked.
    connected: Option<(Option<i64>, Instant)>,
}

impl Engine {
    /// After the session was disconnected and connected again, a capture
    /// keeps its last frame and gets no new ones, though the app still draws.
    /// Starts every capture over then, pinned ones included.
    fn restart_after_reconnect(&mut self, now: Instant) {
        if let Some((_, asked)) = self.connected
            && now.duration_since(asked) < RECONNECT_CHECK
        {
            return;
        }
        let session = crate::setup::current_session_id();
        let time = crate::setup::session_connect_time(session);
        let before = self.connected.replace((time, now)).map(|(t, _)| t);
        if before.is_none() || before == Some(time) || self.captures.is_empty() {
            return;
        }
        let pinned: Vec<(Target, String)> = self
            .captures
            .iter()
            .filter_map(|(t, c)| Some((*t, c.pinned_run.clone()?)))
            .collect();
        self.captures.clear();
        self.failed.clear();
        // The connection may have brought another display adapter.
        self.gpu = None;
        let Ok(gpu) = self.gpu() else {
            return;
        };
        for (target, run) in pinned {
            if let Ok(mut capture) = Capture::start(&gpu, target) {
                capture.pinned_run = Some(run);
                self.captures.insert(target, capture);
            }
        }
    }

    fn gpu(&mut self) -> Result<Arc<Gpu>> {
        if let Some(gpu) = &self.gpu {
            return Ok(gpu.clone());
        }
        let gpu = Arc::new(Gpu::new()?);
        self.gpu = Some(gpu.clone());
        Ok(gpu)
    }

    /// Closes idle captures and captures of windows that are gone.
    fn prune(&mut self, now: Instant) {
        self.captures.retain(|target, capture| {
            let alive = match target {
                Target::Window(h) => unsafe { IsWindow(Some(HWND(*h as *mut _))).as_bool() },
                Target::Monitor => true,
            };
            if !alive {
                let dead_since = *capture.dead_since.get_or_insert(now);
                return now.duration_since(dead_since) < DEAD_WINDOW_GRACE;
            }
            capture.dead_since = None;
            capture.pinned_run.is_some() || now.duration_since(capture.last_used) < IDLE_TIMEOUT
        });
        while self.captures.len() >= MAX_CAPTURES {
            let Some(oldest) = self
                .captures
                .iter()
                .filter(|(_, c)| c.pinned_run.is_none())
                .min_by_key(|(_, c)| c.last_used)
                .or_else(|| self.captures.iter().min_by_key(|(_, c)| c.last_used))
                .map(|(t, _)| *t)
            else {
                break;
            };
            self.captures.remove(&oldest);
        }
    }

    fn prepare_capture(&mut self, target: Target) -> Result<Arc<Shared>> {
        let now = Instant::now();
        self.restart_after_reconnect(now);
        self.failed
            .retain(|_, at| now.duration_since(*at) < RETRY_AFTER_FAILURE);
        if self.failed.contains_key(&target) {
            bail!("Windows.Graphics.Capture failed on this target moments ago");
        }
        if !self.captures.contains_key(&target) {
            self.prune(now);
            match self.gpu().and_then(|gpu| Capture::start(&gpu, target)) {
                Ok(capture) => self.captures.insert(target, capture),
                Err(err) => {
                    self.failed.insert(target, Instant::now());
                    return Err(err);
                }
            };
        }
        let capture = self.captures.get_mut(&target).context("capture vanished")?;
        capture.last_used = now;
        Ok(Arc::clone(&capture.shared))
    }
}

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);

/// Keeps the process's multithreaded COM apartment alive until it exits.
///
/// Request threads join the MTA (WIC, UI Automation, OCR) and end. When the
/// last one ends, COM tears the MTA down and unloads the DLLs loaded in it,
/// GraphicsCapture.dll among them, while long-lived objects such as the
/// captures here still point into it: the next frame callback or `Close`
/// then crashes the agent. Holding one MTA usage for good prevents that.
pub(crate) fn keep_mta_alive() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // The cookie is never released on purpose.
        let _ = unsafe { CoIncrementMTAUsage() };
    });
}

/// Captures the newest frame of `hwnd` (or the primary monitor when `None`).
/// The image's `content_seq` counts the frames the target has presented
/// since vink began capturing it, which grows only when its content
/// changes. With `since` (an earlier `content_seq`), `changed` is the
/// region redrawn after it, when known.
pub fn capture(hwnd: Option<isize>, client_area: bool, since: Option<u64>) -> Result<RawImage> {
    if !is_supported() {
        bail!("Windows.Graphics.Capture is not supported on this system");
    }
    keep_mta_alive();
    let target = hwnd.map_or(Target::Monitor, Target::Window);
    let shared = ENGINE
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(Engine::default)
        .prepare_capture(target)?;
    // The first frame may take over a second. Other targets can capture while
    // this request waits for its own frame pool.
    let ready = shared.wait_for_frame();
    let (crop, area) = match target {
        Target::Window(h) if client_area => (Some(client_crop(h)?), Area::Client),
        Target::Window(_) => (None, Area::FrameBounds),
        Target::Monitor => (None, Area::Screen),
    };
    let mut engine = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    let engine = engine.get_or_insert_with(Engine::default);
    let capture = engine
        .captures
        .get_mut(&target)
        .filter(|capture| Arc::ptr_eq(&capture.shared, &shared))
        .context("capture vanished")?;
    let result = ready.and_then(|()| capture.read(crop, since));
    if result.is_err() {
        // Start over next time (the window may have been recreated).
        engine.captures.remove(&target);
        engine.failed.insert(target, Instant::now());
    }
    result.map(|img| RawImage {
        area: Some(area),
        ..img
    })
}

/// How many frames the target has presented, when vink is already capturing
/// it; does not start a capture.
pub fn content_seq(hwnd: Option<isize>) -> Option<u64> {
    let target = hwnd.map_or(Target::Monitor, Target::Window);
    let mut engine = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    let capture = engine.as_mut()?.captures.get_mut(&target)?;
    capture.last_used = Instant::now();
    let latest = capture.shared.latest();
    (latest.frames > 0 && latest.error.is_none()).then_some(latest.seq)
}

/// Starts (or pins) a persistent WGC session for `hwnd` without waiting for
/// the first frame, so its latest GPU frame and frame arrival timestamps are
/// tracked continuously in the background for crash forensics and FPS stats.
pub fn arm_window(hwnd: isize, run_id: Option<&str>) -> bool {
    if !is_supported() {
        return false;
    }
    keep_mta_alive();
    let target = Target::Window(hwnd);
    let mut guard = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    let engine = guard.get_or_insert_with(Engine::default);
    let now = Instant::now();
    engine.restart_after_reconnect(now);
    if let Some(cap) = engine.captures.get_mut(&target) {
        let stuck_empty = cap.shared.latest().frames == 0
            && now.duration_since(cap.created) > Duration::from_secs(2);
        if !stuck_empty {
            cap.last_used = now;
            if let Some(id) = run_id {
                cap.pinned_run = Some(id.to_string());
            }
            return true;
        }
        // Session armed before the window created its swap chain / painted: recreate it.
        engine.captures.remove(&target);
    }
    engine.prune(now);
    let Ok(gpu) = engine.gpu() else {
        return false;
    };
    let Ok(mut cap) = Capture::start(&gpu, target) else {
        return false;
    };
    if let Some(id) = run_id {
        cap.pinned_run = Some(id.to_string());
    }
    engine.captures.insert(target, cap);
    true
}

/// Releases any WGC capture pinned to `run_id` so idle pruning can reclaim it.
pub fn unpin_run(run_id: &str) {
    let mut guard = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(engine) = guard.as_mut() {
        for cap in engine.captures.values_mut() {
            if cap.pinned_run.as_deref() == Some(run_id) {
                cap.pinned_run = None;
            }
        }
    }
}

/// Reads the newest GPU-cached frame belonging to any PID in `pids`, even if
/// the window has already closed. Prefers the capture with the most frames.
pub fn snapshot_last_frame_for_pids(pids: &[u32]) -> Option<RawImage> {
    if pids.is_empty() {
        return None;
    }
    let mut guard = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    let engine = guard.as_mut()?;
    let best_target = engine
        .captures
        .iter()
        .filter(|(_, c)| c.pid.is_some_and(|p| pids.contains(&p)))
        .max_by_key(|(_, c)| c.shared.latest().frames)
        .map(|(t, _)| *t)?;
    let cap = engine.captures.get_mut(&best_target)?;
    cap.read_cached().ok()
}

/// Frame timing snapshot from WGC for the most active window of `pids`.
pub fn timing_stats_for_pids(pids: &[u32], window: Option<Duration>) -> Option<WgcTimingSnapshot> {
    if pids.is_empty() {
        return None;
    }
    let mut guard = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    let engine = guard.as_mut()?;
    let (target, cap) = engine
        .captures
        .iter_mut()
        .filter(|(_, c)| c.pid.is_some_and(|p| pids.contains(&p)))
        .max_by_key(|(_, c)| c.shared.latest().frames)?;
    let Target::Window(hwnd) = *target else {
        return None;
    };
    let now = Instant::now();
    cap.last_used = now;
    let latest = cap.shared.latest();
    let samples: Vec<FrameSample> = match window {
        Some(w) => latest
            .frame_times
            .iter()
            .copied()
            .filter(|s| now.saturating_duration_since(s.arrived) <= w)
            .collect(),
        None => latest.frame_times.iter().copied().collect(),
    };
    Some(WgcTimingSnapshot {
        hwnd,
        total_frames: latest.frames,
        samples,
        last_frame_ago_ms: latest
            .last_frame_at
            .map(|t| now.saturating_duration_since(t).as_millis() as u64),
        last_read_ago_ms: cap
            .last_read_at
            .map(|t| now.saturating_duration_since(t).as_millis() as u64),
        capture_error: latest.error.clone(),
    })
}

/// Clears collected WGC frame timestamps for all captures of `pids` (used at
/// the start of a benchmark measurement window).
pub fn reset_timing_for_pids(pids: &[u32]) {
    if pids.is_empty() {
        return;
    }
    let mut guard = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(engine) = guard.as_mut() {
        for cap in engine.captures.values_mut() {
            if cap.pid.is_some_and(|p| pids.contains(&p)) {
                cap.shared.latest().frame_times.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a desktop with a compositor; run with `--ignored` locally.
    #[test]
    #[ignore]
    fn captures_the_primary_monitor_and_reuses_the_session() {
        let started = Instant::now();
        let img = capture(None, false, None).unwrap();
        let first = started.elapsed();
        assert!(img.width > 0 && img.height > 0);
        assert_eq!(img.rgba.len(), (img.width * img.height * 4) as usize);
        let started = Instant::now();
        let again = capture(None, false, img.content_seq).unwrap();
        let second = started.elapsed();
        assert_eq!((again.width, again.height), (img.width, img.height));
        assert!(
            second < first,
            "second capture {second:?} not faster than {first:?}"
        );
        assert!(again.content_seq >= img.content_seq);
        assert_eq!(content_seq(None), again.content_seq.or(content_seq(None)));
    }

    fn r(l: i32, t: i32, rr: i32, b: i32) -> RECT {
        RECT {
            left: l,
            top: t,
            right: rr,
            bottom: b,
        }
    }

    #[test]
    fn changed_regions_accumulate_over_frames() {
        let mut latest = Latest {
            frames: 4,
            seq: 50,
            ..Default::default()
        };
        latest.history.extend([
            (20, None),
            (30, Some(r(0, 0, 10, 10))),
            (40, Some(RECT::default())),
            (50, Some(r(20, 20, 30, 40))),
        ]);
        assert_eq!(latest.changed_since(50), Some(RECT::default()));
        assert_eq!(latest.changed_since(40), Some(r(20, 20, 30, 40)));
        assert_eq!(latest.changed_since(20), Some(r(0, 0, 30, 40)));
        // Not a frame of this capture, or too old: unknown.
        assert_eq!(latest.changed_since(10), None);
        assert_eq!(latest.changed_since(35), None);
        latest.history.push_back((60, None));
        latest.seq = 60;
        assert_eq!(latest.changed_since(40), None);
    }

    #[test]
    fn changed_regions_are_clipped_to_the_crop() {
        let crop = r(8, 30, 108, 130);
        assert_eq!(clip_to(r(0, 0, 50, 40), crop), r(0, 0, 42, 10));
        assert_eq!(clip_to(r(0, 0, 5, 5), crop), RECT::default());
    }
}
