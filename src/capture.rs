use std::path::Path;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, IDXGIFactory1,
    IDXGIOutput1, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, GetWindowRect, SM_CXSCREEN, SM_CYSCREEN,
};
use windows::core::Interface;

use crate::process::window_client_screen_rect;
use crate::protocol::{CaptureMethod, CaptureResult, ImageFormat};
use crate::provenance::{self, Area};

const PW_CLIENTONLY_FLAG: u32 = 0x0000_0001;
const PW_RENDERFULLCONTENT_FLAG: u32 = 0x0000_0002;

#[derive(Default)]
pub(crate) struct RawImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub method: &'static str,
    /// The screen area the image shows; `None` means the one the request
    /// named (the client area with `client_area`, else the window rect, or
    /// the screen).
    pub area: Option<Area>,
    /// Frames the target has presented (Windows.Graphics.Capture only).
    pub content_seq: Option<u64>,
    /// Region redrawn since the requested earlier frame, in image pixels
    /// before downscaling; `None` when unknown.
    pub changed: Option<RECT>,
}

/// The capture shows nothing: every pixel is the same near-black color,
/// which is what failed captures (PrintWindow or DXGI on a GPU window) look
/// like. Unlike a share of dark pixels, a dark but real scene is not blank.
fn is_blank(rgba: &[u8]) -> bool {
    let pixels = rgba.as_chunks::<4>().0;
    let Some(first) = pixels.first() else {
        return true;
    };
    if first[..3].iter().any(|&c| c > 8) {
        return false;
    }
    pixels
        .iter()
        .all(|p| (0..3).all(|i| p[i].abs_diff(first[i]) <= 2))
}

fn compute_non_black_ratio(rgba: &[u8]) -> f32 {
    let total_pixels = rgba.len() / 4;
    if total_pixels == 0 {
        return 0.0;
    }
    let mut non_black = 0usize;
    for px in rgba.as_chunks::<4>().0 {
        if px[0] > 4 || px[1] > 4 || px[2] > 4 {
            non_black += 1;
        }
    }
    non_black as f32 / total_pixels as f32
}

pub(crate) fn resize_rgba_bilinear(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
) -> Vec<u8> {
    if src_w == dst_w && src_h == dst_h {
        return src.to_vec();
    }
    // Source position and weight (0..=256) of each destination column or
    // row, in 8-bit fixed point.
    fn taps(src: u32, dst: u32) -> Vec<(usize, usize, u32)> {
        let ratio = src as f32 / dst as f32;
        (0..dst)
            .map(|d| {
                let s = ((d as f32 + 0.5) * ratio - 0.5).clamp(0.0, (src - 1) as f32);
                let i0 = s.floor() as u32;
                let i1 = (i0 + 1).min(src - 1);
                let w = ((s - i0 as f32) * 256.0).round() as u32;
                (i0 as usize, i1 as usize, w)
            })
            .collect()
    }

    let (src_w_us, dst_w_us) = (src_w as usize, dst_w as usize);
    let columns: Vec<(usize, usize, u32)> = taps(src_w, dst_w)
        .into_iter()
        .map(|(x0, x1, w)| (x0 * 4, x1 * 4, w))
        .collect();
    let mut dst = vec![0u8; dst_w_us * dst_h as usize * 4];
    for (out, (y0, y1, wy)) in dst.chunks_exact_mut(dst_w_us * 4).zip(taps(src_h, dst_h)) {
        let row0 = &src[y0 * src_w_us * 4..][..src_w_us * 4];
        let row1 = &src[y1 * src_w_us * 4..][..src_w_us * 4];
        for (px, &(a, b, wx)) in out.as_chunks_mut::<4>().0.iter_mut().zip(&columns) {
            for c in 0..3 {
                let top = row0[a + c] as u32 * (256 - wx) + row0[b + c] as u32 * wx;
                let bot = row1[a + c] as u32 * (256 - wx) + row1[b + c] as u32 * wx;
                px[c] = ((top * (256 - wy) + bot * wy + 32_768) >> 16) as u8;
            }
            px[3] = 255;
        }
    }
    dst
}

fn crop_rgba(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    x0: u32,
    y0: u32,
    w: u32,
    h: u32,
) -> Result<Vec<u8>> {
    if w == 0 || h == 0 || x0 + w > src_w || y0 + h > src_h {
        bail!("RGBA crop rectangle out of bounds");
    }
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    let row_bytes = (w as usize) * 4;
    for row in 0..h {
        let src_start = (((y0 + row) * src_w + x0) * 4) as usize;
        let dst_start = (row * w * 4) as usize;
        out[dst_start..dst_start + row_bytes]
            .copy_from_slice(&src[src_start..src_start + row_bytes]);
    }
    Ok(out)
}

/// Encodes an opaque RGBA image as an RGB PNG. `Fast` compression is ~6x
/// faster than the default on photographic content (4.6 vs 29 ms for a
/// 1280x720 desktop) with a similar size; flat UI grows a little, which does
/// not change what an image costs a vision model.
pub(crate) fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>> {
    let rgb: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[0], p[1], p[2]])
        .collect();
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder.write_header().context("Writing PNG header")?;
        writer.write_image_data(&rgb).context("Writing PNG data")?;
    }
    Ok(out)
}

/// Resizes (if `max_width` is set) and encodes a `RawImage` to PNG or JPEG.
pub(crate) fn encode_raw_image(
    img: &RawImage,
    max_width: Option<u32>,
    format: ImageFormat,
    quality: Option<u8>,
) -> Result<(u32, u32, Vec<u8>)> {
    let (w, h, owned): (u32, u32, Option<Vec<u8>>) = match max_width {
        Some(mw) if mw > 0 && img.width > mw => {
            let sh = ((img.height as u64 * mw as u64) / img.width as u64).max(1) as u32;
            (
                mw,
                sh,
                Some(resize_rgba_bilinear(
                    &img.rgba, img.width, img.height, mw, sh,
                )),
            )
        }
        _ => (img.width, img.height, None),
    };
    let rgba = owned.as_deref().unwrap_or(&img.rgba);
    let bytes = match format {
        ImageFormat::Png => encode_png(w, h, rgba)?,
        ImageFormat::Jpeg => {
            crate::wic::encode_jpeg(w, h, rgba, quality.unwrap_or(crate::wic::DEFAULT_QUALITY))?
        }
    };
    Ok((w, h, bytes))
}

/// Writes PNG bytes to `out_path`, creating its folder.
pub fn write_png_file(out_path: &str, png: &[u8]) -> Result<()> {
    let path = Path::new(out_path);
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("Creating parent directory {}", parent.display()))?;
    }
    std::fs::write(path, png).with_context(|| format!("Writing PNG file {}", path.display()))
}

pub(crate) fn crop_bgra_to_rgba(
    src: &[u8],
    src_pitch: usize,
    src_w: u32,
    src_h: u32,
    crop: Option<RECT>,
) -> Result<(u32, u32, Vec<u8>)> {
    let (x0, y0, x1, y1) = match crop {
        Some(r) => {
            let l = r.left.clamp(0, src_w as i32) as u32;
            let t = r.top.clamp(0, src_h as i32) as u32;
            let ri = r.right.clamp(0, src_w as i32) as u32;
            let b = r.bottom.clamp(0, src_h as i32) as u32;
            if ri <= l || b <= t {
                bail!("Crop rectangle is empty or out of bounds");
            }
            (l, t, ri, b)
        }
        None => (0, 0, src_w, src_h),
    };

    let w = x1 - x0;
    let h = y1 - y0;
    let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    for row in 0..h {
        let src_row = &src[((y0 + row) as usize) * src_pitch..];
        let dst_row = &mut rgba[(row as usize) * (w as usize) * 4..];
        for col in 0..w {
            let si = ((x0 + col) as usize) * 4;
            let di = (col as usize) * 4;
            dst_row[di] = src_row[si + 2];
            dst_row[di + 1] = src_row[si + 1];
            dst_row[di + 2] = src_row[si];
            dst_row[di + 3] = 255;
        }
    }
    Ok((w, h, rgba))
}

fn capture_dxgi(crop: Option<RECT>) -> Result<RawImage> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().context("CreateDXGIFactory1 failed")?;

        let mut last_err = anyhow::anyhow!("No DXGI output available for duplication");
        let mut adapter_idx = 0u32;

        while let Ok(adapter) = factory.EnumAdapters1(adapter_idx) {
            let mut output_idx = 0u32;
            while let Ok(output) = adapter.EnumOutputs(output_idx) {
                let output1: IDXGIOutput1 = match output.cast() {
                    Ok(o) => o,
                    Err(e) => {
                        last_err = e.into();
                        output_idx += 1;
                        continue;
                    }
                };

                let mut device: Option<ID3D11Device> = None;
                let mut context: Option<ID3D11DeviceContext> = None;
                let feature_levels = [D3D_FEATURE_LEVEL_11_0];
                if let Err(e) = D3D11CreateDevice(
                    &adapter,
                    D3D_DRIVER_TYPE_UNKNOWN,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                ) {
                    last_err = e.into();
                    output_idx += 1;
                    continue;
                }
                let device = device.context("D3D11CreateDevice returned null device")?;
                let context = context.context("D3D11CreateDevice returned null context")?;

                let duplication = match output1.DuplicateOutput(&device) {
                    Ok(d) => d,
                    Err(e) => {
                        last_err = e.into();
                        output_idx += 1;
                        continue;
                    }
                };

                let mut frame_info = DXGI_OUTDUPL_FRAME_INFO::default();
                let mut resource: Option<IDXGIResource> = None;
                let mut acquired = false;
                for _attempt in 0..8 {
                    match duplication.AcquireNextFrame(250, &mut frame_info, &mut resource) {
                        Ok(()) => {
                            acquired = true;
                            break;
                        }
                        Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                            thread::sleep(Duration::from_millis(40));
                            continue;
                        }
                        Err(e) => {
                            last_err = e.into();
                            break;
                        }
                    }
                }

                if !acquired {
                    output_idx += 1;
                    continue;
                }

                let result = (|| -> Result<RawImage> {
                    let res = resource.context("AcquireNextFrame returned null resource")?;
                    let tex: ID3D11Texture2D = res.cast().context("Cast resource to Texture2D")?;
                    let mut desc = D3D11_TEXTURE2D_DESC::default();
                    tex.GetDesc(&mut desc);

                    let staging_desc = D3D11_TEXTURE2D_DESC {
                        Width: desc.Width,
                        Height: desc.Height,
                        MipLevels: 1,
                        ArraySize: 1,
                        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                        SampleDesc: desc.SampleDesc,
                        Usage: D3D11_USAGE_STAGING,
                        BindFlags: 0,
                        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                        MiscFlags: 0,
                    };

                    let mut staging: Option<ID3D11Texture2D> = None;
                    device
                        .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                        .context("CreateTexture2D staging failed")?;
                    let staging = staging.context("CreateTexture2D returned null")?;

                    context.CopyResource(&staging, &tex);

                    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
                    context
                        .Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                        .context("Map staging texture failed")?;

                    let total_bytes = (mapped.RowPitch as usize) * (desc.Height as usize);
                    let src_slice =
                        std::slice::from_raw_parts(mapped.pData as *const u8, total_bytes);
                    let cropped = crop_bgra_to_rgba(
                        src_slice,
                        mapped.RowPitch as usize,
                        desc.Width,
                        desc.Height,
                        crop,
                    );
                    context.Unmap(&staging, 0);

                    let (w, h, rgba) = cropped?;
                    Ok(RawImage {
                        width: w,
                        height: h,
                        rgba,
                        method: "dxgi",
                        ..Default::default()
                    })
                })();

                let _ = duplication.ReleaseFrame();
                match result {
                    Ok(img) => return Ok(img),
                    Err(e) => last_err = e,
                }
                output_idx += 1;
            }
            adapter_idx += 1;
        }

        Err(last_err)
    }
}

fn capture_print_window_raw(hwnd: HWND, w: u32, h: u32, flags: u32) -> Result<Vec<u8>> {
    unsafe {
        let hdc_screen = GetDC(None);
        if hdc_screen.is_invalid() {
            bail!("GetDC(NULL) failed");
        }
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        let hbmp = CreateCompatibleBitmap(hdc_screen, w as i32, h as i32);
        let old = SelectObject(hdc_mem, hbmp.into());

        let ok = PrintWindow(hwnd, hdc_mem, PRINT_WINDOW_FLAGS(flags)).as_bool();
        let rgba = if ok {
            read_dib_rgba(hdc_mem, hbmp, w, h)
        } else {
            Err(anyhow::anyhow!(
                "PrintWindow(flags=0x{flags:X}) returned FALSE"
            ))
        };

        SelectObject(hdc_mem, old);
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);

        rgba
    }
}

fn capture_print_window(hwnd_val: isize, client_area: bool) -> Result<RawImage> {
    let hwnd = HWND(hwnd_val as *mut _);
    let mut win_rect = RECT::default();
    unsafe {
        GetWindowRect(hwnd, &mut win_rect).context("GetWindowRect failed")?;
    }
    let win_w = (win_rect.right - win_rect.left).max(0) as u32;
    let win_h = (win_rect.bottom - win_rect.top).max(0) as u32;
    if win_w == 0 || win_h == 0 {
        bail!("Target window has zero size ({win_w}x{win_h})");
    }

    if client_area {
        let cr = window_client_screen_rect(hwnd_val)?;
        let cw = (cr.right - cr.left).max(0) as u32;
        let ch = (cr.bottom - cr.top).max(0) as u32;
        if cw > 0 && ch > 0 {
            if let Ok(rgba) = capture_print_window_raw(
                hwnd,
                cw,
                ch,
                PW_CLIENTONLY_FLAG | PW_RENDERFULLCONTENT_FLAG,
            ) && !is_blank(&rgba)
            {
                return Ok(RawImage {
                    width: cw,
                    height: ch,
                    rgba,
                    method: "print_window_client",
                    ..Default::default()
                });
            }

            // Fallback: capture full window with PW_RENDERFULLCONTENT and crop to client rect.
            let full_rgba =
                capture_print_window_raw(hwnd, win_w, win_h, PW_RENDERFULLCONTENT_FLAG)?;
            let ox = (cr.left - win_rect.left).clamp(0, win_w as i32) as u32;
            let oy = (cr.top - win_rect.top).clamp(0, win_h as i32) as u32;
            let cw_clamped = cw.min(win_w.saturating_sub(ox));
            let ch_clamped = ch.min(win_h.saturating_sub(oy));
            let cropped = crop_rgba(&full_rgba, win_w, win_h, ox, oy, cw_clamped, ch_clamped)?;
            return Ok(RawImage {
                width: cw_clamped,
                height: ch_clamped,
                rgba: cropped,
                method: "print_window_cropped",
                ..Default::default()
            });
        }
    }

    let rgba = capture_print_window_raw(hwnd, win_w, win_h, PW_RENDERFULLCONTENT_FLAG)?;
    Ok(RawImage {
        width: win_w,
        height: win_h,
        rgba,
        method: "print_window",
        ..Default::default()
    })
}

fn capture_gdi_screen(crop: Option<RECT>) -> Result<RawImage> {
    unsafe {
        let screen_w = GetSystemMetrics(SM_CXSCREEN).max(1);
        let screen_h = GetSystemMetrics(SM_CYSCREEN).max(1);

        let (x, y, w, h) = match crop {
            Some(r) => {
                let l = r.left.clamp(0, screen_w);
                let t = r.top.clamp(0, screen_h);
                let ri = r.right.clamp(0, screen_w);
                let b = r.bottom.clamp(0, screen_h);
                if ri <= l || b <= t {
                    bail!("GDI crop rect is empty");
                }
                (l, t, (ri - l) as u32, (b - t) as u32)
            }
            None => (0, 0, screen_w as u32, screen_h as u32),
        };

        let hdc_screen = GetDC(None);
        if hdc_screen.is_invalid() {
            bail!("GetDC(NULL) failed");
        }
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        let hbmp = CreateCompatibleBitmap(hdc_screen, w as i32, h as i32);
        let old = SelectObject(hdc_mem, hbmp.into());

        let bitblt_res = BitBlt(
            hdc_mem,
            0,
            0,
            w as i32,
            h as i32,
            Some(hdc_screen),
            x,
            y,
            SRCCOPY,
        );
        let rgba = if bitblt_res.is_ok() {
            read_dib_rgba(hdc_mem, hbmp, w, h)
        } else {
            Err(anyhow::anyhow!("BitBlt failed"))
        };

        SelectObject(hdc_mem, old);
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(hdc_mem);
        ReleaseDC(None, hdc_screen);

        let rgba = rgba?;
        Ok(RawImage {
            width: w,
            height: h,
            rgba,
            method: "gdi_bitblt",
            ..Default::default()
        })
    }
}

unsafe fn read_dib_rgba(
    hdc: windows::Win32::Graphics::Gdi::HDC,
    hbmp: windows::Win32::Graphics::Gdi::HBITMAP,
    w: u32,
    h: u32,
) -> Result<Vec<u8>> {
    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    let lines = unsafe {
        GetDIBits(
            hdc,
            hbmp,
            0,
            h,
            Some(bgra.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        bail!("GetDIBits failed");
    }

    let mut rgba = vec![0u8; bgra.len()];
    for (src, dst) in bgra
        .as_chunks::<4>()
        .0
        .iter()
        .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
    {
        dst[0] = src[2];
        dst[1] = src[1];
        dst[2] = src[0];
        dst[3] = 255;
    }
    Ok(rgba)
}

/// Used when Windows.Graphics.Capture cannot capture the target: PrintWindow,
/// then a GDI screen copy, then DXGI duplication (black inside a Child
/// Session), keeping the first that is not blank.
fn capture_fallback(
    hwnd: Option<isize>,
    client_area: bool,
    crop_rect: Option<RECT>,
) -> Result<RawImage> {
    let shows_something = |img: &RawImage| !is_blank(&img.rgba);
    let mut best: Option<RawImage> = None;
    if let Some(h) = hwnd
        && let Ok(img) = capture_print_window(h, client_area)
    {
        if shows_something(&img) {
            return Ok(img);
        }
        best = Some(img);
    }
    if let Ok(img) = capture_gdi_screen(crop_rect) {
        if shows_something(&img) {
            return Ok(img);
        }
        best.get_or_insert(img);
    }
    if let Ok(img) = capture_dxgi(crop_rect)
        && (best.is_none() || shows_something(&img))
    {
        return Ok(img);
    }
    best.context("All capture methods (Windows.Graphics.Capture, PrintWindow, GDI, DXGI) failed")
}

/// One screenshot request, as the agent received it.
pub struct CaptureRequest<'a> {
    pub hwnd: Option<isize>,
    pub client_area: bool,
    pub max_width: Option<u32>,
    pub method: CaptureMethod,
    pub format: ImageFormat,
    pub quality: Option<u8>,
    /// An earlier frame id: answer `unchanged` when nothing new was drawn.
    pub since_frame: Option<&'a str>,
    /// Keep only the newest frame of this chain (see `AgentRequest::Screenshot`).
    pub transient: bool,
}

impl CaptureRequest<'_> {
    fn key(&self) -> provenance::Request {
        provenance::Request {
            hwnd: self.hwnd,
            client_area: self.client_area,
            max_width: self.max_width,
            method: self.method,
            format: self.format,
            quality: self.quality,
        }
    }

    fn uses_wgc(&self) -> bool {
        matches!(self.method, CaptureMethod::Auto | CaptureMethod::Wgc)
    }
}

/// The screen area a non-WGC capture of the request shows.
fn requested_area(hwnd: Option<isize>, client_area: bool) -> Area {
    match (hwnd, client_area) {
        (None, _) => Area::Screen,
        (Some(_), true) => Area::Client,
        (Some(_), false) => Area::Window,
    }
}

fn unchanged_result(rec: provenance::Record) -> CaptureResult {
    let (orig_width, orig_height) = rec.source_size();
    CaptureResult {
        width: rec.image_size.0,
        height: rec.image_size.1,
        orig_width,
        orig_height,
        method_used: rec.method_used,
        non_black_ratio: rec.non_black_ratio,
        blank: rec.blank,
        frame: Some(rec.info),
        unchanged: true,
        changed_region: Some(crate::imagediff::Rect {
            x: 0,
            y: 0,
            width: 0,
            height: 0,
        }),
    }
}

/// What `hwnd` (or the screen) shows now, without registering a frame, so
/// frame ids stay valid.
fn grab(hwnd: Option<isize>) -> Result<RawImage> {
    let crop_rect = match hwnd {
        Some(h) => unsafe {
            let mut r = RECT::default();
            GetWindowRect(HWND(h as *mut _), &mut r).context("GetWindowRect failed")?;
            Some(r)
        },
        None => None,
    };
    match crate::wgc::capture(hwnd, false, None) {
        Ok(img) => Ok(img),
        Err(_) => capture_fallback(hwnd, false, crop_rect),
    }
}

/// A small grayscale copy of what `hwnd` (or the screen) shows, to compare
/// frames cheaply.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    /// One byte of brightness per pixel.
    pub luma: Vec<u8>,
    /// Size of the full image, to map a region back to it.
    pub source: (u32, u32),
    /// Frames the target had presented (Windows.Graphics.Capture only).
    pub content_seq: Option<u64>,
}

pub fn thumbnail(hwnd: Option<isize>, max_width: u32) -> Result<Thumb> {
    let img = grab(hwnd)?;
    let w = img.width.min(max_width).max(1);
    let h = ((img.height as u64 * w as u64) / img.width.max(1) as u64).max(1) as u32;
    let small = resize_rgba_bilinear(&img.rgba, img.width, img.height, w, h);
    let luma = small
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| ((p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29) >> 8) as u8)
        .collect();
    Ok(Thumb {
        width: w,
        height: h,
        luma,
        source: (img.width, img.height),
        content_seq: img.content_seq,
    })
}

/// A cheap fingerprint of what `hwnd` (or the screen) shows now, to notice
/// when it stops changing. Registers no frame, so frame ids stay valid.
pub fn fingerprint(hwnd: Option<isize>) -> Result<u64> {
    use std::hash::{Hash, Hasher};
    let img = grab(hwnd)?;
    // Small enough to be cheap, big enough to see a cursor blink or a
    // progress bar move.
    let w = img.width.min(320);
    let h = ((img.height as u64 * w as u64) / img.width.max(1) as u64).max(1) as u32;
    let small = resize_rgba_bilinear(&img.rgba, img.width, img.height, w, h);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (w, h).hash(&mut hasher);
    small.hash(&mut hasher);
    Ok(hasher.finish())
}

/// `changed` (source pixels) scaled to the output image.
fn scale_region(r: RECT, from: (u32, u32), to: (u32, u32)) -> crate::imagediff::Rect {
    let sx = to.0 as f64 / from.0.max(1) as f64;
    let sy = to.1 as f64 / from.1.max(1) as f64;
    let x0 = (r.left.max(0) as f64 * sx).floor() as u32;
    let y0 = (r.top.max(0) as f64 * sy).floor() as u32;
    let x1 = ((r.right.max(0) as f64 * sx).ceil() as u32).min(to.0);
    let y1 = ((r.bottom.max(0) as f64 * sy).ceil() as u32).min(to.1);
    crate::imagediff::Rect {
        x: x0.min(x1),
        y: y0.min(y1),
        width: x1.saturating_sub(x0),
        height: y1.saturating_sub(y0),
    }
}

/// Captures the request's target, encodes it and registers the frame's
/// provenance: its description and the encoded image. With `since_frame`, a
/// target that drew nothing new since that frame is answered `unchanged`,
/// with no image, without capturing or encoding.
pub fn capture_frame(req: &CaptureRequest) -> Result<(CaptureResult, Vec<u8>)> {
    let key = req.key();
    let since = req.since_frame.and_then(provenance::lookup);
    if let Some(since_id) = req.since_frame
        && req.uses_wgc()
        && let Some(rec) =
            provenance::unchanged_since(since_id, &key, crate::wgc::content_seq(req.hwnd))
    {
        return Ok((unchanged_result(rec), Vec::new()));
    }
    // Only a frame of the same request has a comparable content counter.
    let since_seq = since
        .as_ref()
        .filter(|r| r.request == key)
        .and_then(|r| r.info.content_seq);

    let (hwnd, client_area) = (req.hwnd, req.client_area);
    let crop_rect = match hwnd {
        Some(h) if client_area => Some(window_client_screen_rect(h)?),
        Some(h) => unsafe {
            let mut r = RECT::default();
            GetWindowRect(HWND(h as *mut _), &mut r).context("GetWindowRect failed")?;
            Some(r)
        },
        None => None,
    };

    let img = match req.method {
        CaptureMethod::Dxgi => capture_dxgi(crop_rect)?,
        CaptureMethod::PrintWindow => {
            let h =
                hwnd.context("PrintWindow requires a target window (--hwnd/--process/--title)")?;
            capture_print_window(h, client_area)?
        }
        CaptureMethod::Gdi => capture_gdi_screen(crop_rect)?,
        CaptureMethod::Wgc => crate::wgc::capture(hwnd, client_area, since_seq)?,
        // WGC sees what DWM composes, so a dark frame is a dark scene, not a
        // failed capture; blankness only guides the fallbacks.
        CaptureMethod::Auto => match crate::wgc::capture(hwnd, client_area, since_seq) {
            Ok(img) => img,
            Err(_) => capture_fallback(hwnd, client_area, crop_rect)?,
        },
    };
    encode_capture(req, key, since, img)
}

fn encode_capture(
    req: &CaptureRequest,
    key: provenance::Request,
    since: Option<provenance::Record>,
    img: RawImage,
) -> Result<(CaptureResult, Vec<u8>)> {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let (hwnd, client_area) = (req.hwnd, req.client_area);
    let area = img
        .area
        .unwrap_or_else(|| requested_area(hwnd, client_area));
    let rect = provenance::area_rect(hwnd, area).unwrap_or(RECT {
        left: 0,
        top: 0,
        right: img.width as i32,
        bottom: img.height as i32,
    });
    // PrintWindow and GDI may clamp the area; the image is what was shown.
    let rect = RECT {
        right: rect.left + img.width as i32,
        bottom: rect.top + img.height as i32,
        ..rect
    };

    let orig_width = img.width;
    let orig_height = img.height;
    let (final_w, final_h, final_rgba) = match req.max_width {
        Some(mw) if mw > 0 && img.width > mw => {
            let scaled_h = ((img.height as u64 * mw as u64) / img.width as u64).max(1) as u32;
            let resized = resize_rgba_bilinear(&img.rgba, img.width, img.height, mw, scaled_h);
            (mw, scaled_h, resized)
        }
        _ => (img.width, img.height, img.rgba),
    };
    // PrintWindow has no presentation counter. Compare the pixels the viewer
    // would receive so a static window needs no encoding or transfer.
    let pixel_hash = (req.transient && img.content_seq.is_none()).then(|| {
        let mut hash = DefaultHasher::new();
        final_rgba.hash(&mut hash);
        hash.finish()
    });
    if let Some(previous) = since
        && pixel_hash.is_some()
        && previous.pixel_hash == pixel_hash
        && previous.request == key
        && previous.rect == rect
        && previous.area == area
        && previous.method_used == img.method
        && previous.image_size == (final_w, final_h)
        && hwnd.and_then(provenance::identity)
            == previous.info.pid.map(|pid| (pid, previous.info.generation))
    {
        return Ok((unchanged_result(previous), Vec::new()));
    }
    let changed_region = img
        .changed
        .map(|r| scale_region(r, (orig_width, orig_height), (final_w, final_h)));

    let non_black_ratio = compute_non_black_ratio(&final_rgba);
    let blank = is_blank(&final_rgba);
    let bytes = match req.format {
        ImageFormat::Png => encode_png(final_w, final_h, &final_rgba)?,
        ImageFormat::Jpeg => crate::wic::encode_jpeg(
            final_w,
            final_h,
            &final_rgba,
            req.quality.unwrap_or(crate::wic::DEFAULT_QUALITY),
        )?,
    };
    let frame = provenance::register(
        key,
        area,
        rect,
        (final_w, final_h),
        img.method,
        blank,
        non_black_ratio,
        img.content_seq,
        req.transient.then_some(provenance::TransientFrame {
            replaces: req.since_frame,
            pixel_hash,
        }),
    );
    let result = CaptureResult {
        width: final_w,
        height: final_h,
        orig_width,
        orig_height,
        method_used: img.method.to_string(),
        non_black_ratio,
        blank,
        frame: Some(frame),
        unchanged: false,
        changed_region,
    };
    Ok((result, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unchanged_print_window_pixels_send_no_attachment_to_the_view() {
        let mut request = CaptureRequest {
            hwnd: None,
            client_area: false,
            max_width: None,
            method: CaptureMethod::PrintWindow,
            format: ImageFormat::Png,
            quality: None,
            since_frame: None,
            transient: true,
        };
        let image = |red| RawImage {
            width: 2,
            height: 2,
            rgba: [red, 0, 0, 255].repeat(4),
            method: "print_window",
            area: Some(Area::Window),
            content_seq: None,
            changed: None,
        };

        let (first, attachment) =
            encode_capture(&request, request.key(), None, image(120)).unwrap();
        assert!(!attachment.is_empty());
        let first_id = first.frame.unwrap().id;
        request.since_frame = Some(&first_id);
        let previous = || provenance::lookup(&first_id);

        let (same, attachment) =
            encode_capture(&request, request.key(), previous(), image(120)).unwrap();
        assert!(same.unchanged);
        assert!(attachment.is_empty());
        assert_eq!(same.frame.unwrap().id, first_id);

        let (changed, attachment) =
            encode_capture(&request, request.key(), previous(), image(121)).unwrap();
        assert!(!changed.unchanged);
        assert!(!attachment.is_empty());
        assert!(previous().is_none());
    }

    #[test]
    fn bilinear_resize_preserves_solid_color_and_dimensions() {
        let mut src = Vec::with_capacity(4 * 4 * 4);
        for _ in 0..16 {
            src.extend_from_slice(&[100, 150, 200, 255]);
        }
        let dst = resize_rgba_bilinear(&src, 4, 4, 2, 2);
        assert_eq!(dst.len(), 2 * 2 * 4);
        for px in dst.as_chunks::<4>().0 {
            assert_eq!(px, &[100, 150, 200, 255]);
        }
        assert!((compute_non_black_ratio(&dst) - 1.0).abs() < f32::EPSILON);
    }

    #[test]
    fn crop_rgba_extracts_exact_subregion() {
        // 2x2 image: TL red, TR green, BL blue, BR white
        let src = vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
        ];
        let br = crop_rgba(&src, 2, 2, 1, 1, 1, 1).unwrap();
        assert_eq!(br, vec![255, 255, 255, 255]);
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;

    #[test]
    fn fixed_point_resize_blends_neighbours() {
        // 2x1 black and white, scaled to 4x1: ends stay put, middle blends.
        let src = [0, 0, 0, 255, 255, 255, 255, 255];
        let dst = resize_rgba_bilinear(&src, 2, 1, 4, 1);
        let reds: Vec<u8> = dst.chunks(4).map(|p| p[0]).collect();
        assert_eq!(reds[0], 0);
        assert_eq!(reds[3], 255);
        assert!(
            reds[1] > 0 && reds[1] < reds[2] && reds[2] < 255,
            "{reds:?}"
        );
        assert!(dst.chunks(4).all(|p| p[3] == 255));
    }

    #[test]
    #[ignore]
    fn resize_speed() {
        let src = vec![128u8; 1280 * 701 * 4];
        let t = std::time::Instant::now();
        for _ in 0..20 {
            std::hint::black_box(resize_rgba_bilinear(&src, 1280, 701, 1024, 560));
        }
        println!("resize 1280x701 -> 1024x560: {:?}", t.elapsed() / 20);
    }
}
