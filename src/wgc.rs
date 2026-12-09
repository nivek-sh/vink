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

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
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
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
use windows::core::Interface;

use crate::capture::{RawImage, crop_bgra_to_rgba};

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
    error: Option<String>,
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
        latest.width = (content.Width.max(0) as u32).min(desc.Width);
        latest.height = (content.Height.max(0) as u32).min(desc.Height);
        latest.frames += 1;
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
    last_used: Instant,
}

impl Capture {
    fn start(gpu: &Arc<Gpu>, target: Target) -> Result<Self> {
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
        session.StartCapture().context("StartCapture failed")?;
        Ok(Self {
            pool,
            session,
            shared,
            staging: None,
            last_used: Instant::now(),
        })
    }

    /// Copies the newest frame to the CPU, waiting for the first one.
    fn read(&mut self, crop: Option<RECT>) -> Result<(RawImage, u64)> {
        let deadline = Instant::now() + FIRST_FRAME_TIMEOUT;
        let mut latest = self.shared.latest();
        while latest.frames == 0 {
            if let Some(e) = &latest.error {
                bail!("Windows.Graphics.Capture failed: {e}");
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                bail!("Windows.Graphics.Capture delivered no frame within {FIRST_FRAME_TIMEOUT:?}");
            }
            latest = self
                .shared
                .arrived
                .wait_timeout(latest, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let texture = latest.texture.clone().context("No frame texture")?;
        let desc = latest.desc;
        let (width, height, frames) = (latest.width, latest.height, latest.frames);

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
        Ok((
            RawImage {
                width,
                height,
                rgba,
                method: "wgc",
            },
            frames,
        ))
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
}

impl Engine {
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
            alive && now.duration_since(capture.last_used) < IDLE_TIMEOUT
        });
        while self.captures.len() >= MAX_CAPTURES {
            let Some(oldest) = self
                .captures
                .iter()
                .min_by_key(|(_, c)| c.last_used)
                .map(|(t, _)| *t)
            else {
                break;
            };
            self.captures.remove(&oldest);
        }
    }

    fn capture(&mut self, target: Target, client_area: bool) -> Result<(RawImage, u64)> {
        let now = Instant::now();
        self.failed
            .retain(|_, at| now.duration_since(*at) < RETRY_AFTER_FAILURE);
        if self.failed.contains_key(&target) {
            bail!("Windows.Graphics.Capture failed on this target moments ago");
        }
        let result = self.capture_now(target, client_area, now);
        if result.is_err() {
            self.failed.insert(target, now);
        }
        result
    }

    fn capture_now(
        &mut self,
        target: Target,
        client_area: bool,
        now: Instant,
    ) -> Result<(RawImage, u64)> {
        if !self.captures.contains_key(&target) {
            self.prune(now);
            let gpu = self.gpu()?;
            let capture = Capture::start(&gpu, target)?;
            self.captures.insert(target, capture);
        }
        let crop = match target {
            Target::Window(h) if client_area => Some(client_crop(h)?),
            _ => None,
        };
        let capture = self.captures.get_mut(&target).context("capture vanished")?;
        capture.last_used = now;
        let result = capture.read(crop);
        if result.is_err() {
            // Start over next time (the window may have been recreated).
            self.captures.remove(&target);
        }
        result
    }
}

static ENGINE: Mutex<Option<Engine>> = Mutex::new(None);

/// Captures the newest frame of `hwnd` (or the primary monitor when `None`).
/// Also returns how many frames the target has presented since vink started
/// capturing it, which grows only when its content changes.
pub fn capture(hwnd: Option<isize>, client_area: bool) -> Result<(RawImage, u64)> {
    if !is_supported() {
        bail!("Windows.Graphics.Capture is not supported on this system");
    }
    let target = hwnd.map_or(Target::Monitor, Target::Window);
    let mut engine = ENGINE.lock().unwrap_or_else(|e| e.into_inner());
    engine
        .get_or_insert_with(Engine::default)
        .capture(target, client_area)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a desktop with a compositor; run with `--ignored` locally.
    #[test]
    #[ignore]
    fn captures_the_primary_monitor_and_reuses_the_session() {
        let started = Instant::now();
        let (img, _) = capture(None, false).unwrap();
        let first = started.elapsed();
        assert!(img.width > 0 && img.height > 0);
        assert_eq!(img.rgba.len(), (img.width * img.height * 4) as usize);
        let started = Instant::now();
        let (again, _) = capture(None, false).unwrap();
        let second = started.elapsed();
        assert_eq!((again.width, again.height), (img.width, img.height));
        assert!(
            second < first,
            "second capture {second:?} not faster than {first:?}"
        );
    }
}
