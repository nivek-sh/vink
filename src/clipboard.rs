//! The Child Session's clipboard: text and images, to paste long blocks
//! instead of typing them.

use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::{CF_DIB, CF_UNICODETEXT};
use windows::core::w;

use crate::imagediff::Image;

/// What the clipboard holds.
#[derive(Debug, Clone, Default, serde::Serialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Contents {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Size of the image, which travels as the answer's PNG attachment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image: Option<(u32, u32)>,
    /// Changes each time anything is copied.
    pub sequence: u32,
}

/// The clipboard, open until dropped.
struct Open;

impl Open {
    /// Another process may hold the clipboard for a moment.
    fn new() -> Result<Self> {
        let deadline = Instant::now() + Duration::from_millis(1_000);
        loop {
            match unsafe { OpenClipboard(None) } {
                Ok(()) => return Ok(Open),
                Err(e) if Instant::now() >= deadline => {
                    return Err(e).context("Another app keeps the clipboard open");
                }
                Err(_) => std::thread::sleep(Duration::from_millis(20)),
            }
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn png_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("PNG")) }
}

/// The bytes of a clipboard format, when present.
fn read(format: u32) -> Option<Vec<u8>> {
    unsafe {
        IsClipboardFormatAvailable(format).ok()?;
        let h = GetClipboardData(format).ok()?;
        let mem = HGLOBAL(h.0);
        let size = GlobalSize(mem);
        let ptr = GlobalLock(mem) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let bytes = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(mem);
        Some(bytes)
    }
}

/// Puts `bytes` on the open, emptied clipboard as `format`.
fn write(format: u32, bytes: &[u8]) -> Result<()> {
    unsafe {
        let mem = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1))?;
        let ptr = GlobalLock(mem) as *mut u8;
        if ptr.is_null() {
            bail!("GlobalLock failed");
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        let _ = GlobalUnlock(mem);
        // The clipboard owns the memory from here on.
        SetClipboardData(format, Some(HANDLE(mem.0))).context("SetClipboardData failed")?;
    }
    Ok(())
}

/// What the clipboard holds now: its text, and its image when `image`.
pub fn get(image: bool) -> Result<(Contents, Option<Image>)> {
    let _open = Open::new()?;
    let mut out = Contents {
        sequence: unsafe { GetClipboardSequenceNumber() },
        ..Default::default()
    };
    out.text = read(CF_UNICODETEXT.0 as u32).map(|b| utf16_text(&b));
    let dib = read(CF_DIB.0 as u32);
    out.image = dib.as_deref().and_then(dib_size);
    let img = if image {
        read(png_format())
            .and_then(|png| crate::imagediff::decode_png(&png).ok())
            .or_else(|| dib.and_then(|d| dib_to_image(&d).ok()))
    } else {
        None
    };
    if let Some(i) = &img {
        out.image = Some((i.width, i.height));
    }
    Ok((out, img))
}

/// Width and height of a CF_DIB.
fn dib_size(dib: &[u8]) -> Option<(u32, u32)> {
    let w = u32_at(dib, 4)? as i32;
    let h = u32_at(dib, 8)? as i32;
    (w > 0 && h != 0).then_some((w as u32, h.unsigned_abs()))
}

/// Replaces what the clipboard holds with `text`, an image, or both.
pub fn set(text: Option<&str>, image: Option<&Image>) -> Result<u32> {
    if text.is_none() && image.is_none() {
        bail!("Nothing to put on the clipboard: give text or an image");
    }
    let _open = Open::new()?;
    unsafe { EmptyClipboard() }.context("EmptyClipboard failed")?;
    if let Some(text) = text {
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        wide.push(0);
        let bytes: Vec<u8> = wide.iter().flat_map(|c| c.to_le_bytes()).collect();
        write(CF_UNICODETEXT.0 as u32, &bytes)?;
    }
    if let Some(img) = image {
        write(CF_DIB.0 as u32, &image_to_dib(img))?;
        // Apps that read PNG keep the transparency.
        write(png_format(), &crate::imagediff::encode_png(img)?)?;
    }
    Ok(unsafe { GetClipboardSequenceNumber() })
}

/// UTF-16 text up to its terminating NUL.
fn utf16_text(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    String::from_utf16_lossy(&units)
}

const BI_RGB: u32 = 0;
const BI_BITFIELDS: u32 = 3;

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// A CF_DIB (BITMAPINFOHEADER and pixels) of 24 or 32 bits per pixel.
pub fn dib_to_image(dib: &[u8]) -> Result<Image> {
    let header = u32_at(dib, 0).context("Short bitmap")? as usize;
    let width = u32_at(dib, 4).context("Short bitmap")? as i32;
    let height = u32_at(dib, 8).context("Short bitmap")? as i32;
    let bits = u16::from_le_bytes(dib.get(14..16).context("Short bitmap")?.try_into()?);
    let compression = u32_at(dib, 16).context("Short bitmap")?;
    if width <= 0 || height == 0 {
        bail!("Empty bitmap");
    }
    if !(bits == 24 || bits == 32) || !(compression == BI_RGB || compression == BI_BITFIELDS) {
        bail!("Unsupported bitmap: {bits} bits per pixel, compression {compression}");
    }
    let masks = if compression == BI_BITFIELDS && header == 40 {
        12
    } else {
        0
    };
    let (w, h) = (width as usize, height.unsigned_abs() as usize);
    let bpp = bits as usize / 8;
    let stride = (w * bpp).div_ceil(4) * 4;
    let pixels = dib
        .get(header + masks..header + masks + stride * h)
        .context("Bitmap pixels are cut short")?;
    let mut rgba = vec![0u8; w * h * 4];
    for y in 0..h {
        // Positive heights are stored bottom row first.
        let src_row = if height > 0 { h - 1 - y } else { y };
        let row = &pixels[src_row * stride..];
        for x in 0..w {
            let p = &row[x * bpp..];
            let o = (y * w + x) * 4;
            rgba[o] = p[2];
            rgba[o + 1] = p[1];
            rgba[o + 2] = p[0];
            rgba[o + 3] = if bpp == 4 { p[3] } else { 255 };
        }
    }
    // Most apps leave the alpha byte of 32-bit bitmaps at 0.
    if bpp == 4 && rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        rgba.as_chunks_mut::<4>()
            .0
            .iter_mut()
            .for_each(|p| p[3] = 255);
    }
    Ok(Image {
        width: w as u32,
        height: h as u32,
        rgba,
    })
}

/// A 32-bit, bottom-up CF_DIB of `img`.
pub fn image_to_dib(img: &Image) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let mut dib = Vec::with_capacity(40 + w * h * 4);
    dib.extend_from_slice(&40u32.to_le_bytes());
    dib.extend_from_slice(&(img.width as i32).to_le_bytes());
    dib.extend_from_slice(&(img.height as i32).to_le_bytes());
    dib.extend_from_slice(&1u16.to_le_bytes());
    dib.extend_from_slice(&32u16.to_le_bytes());
    dib.extend_from_slice(&BI_RGB.to_le_bytes());
    dib.extend_from_slice(&((w * h * 4) as u32).to_le_bytes());
    dib.extend_from_slice(&[0u8; 16]);
    for y in (0..h).rev() {
        for p in img.rgba[y * w * 4..(y + 1) * w * 4].as_chunks::<4>().0 {
            dib.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
        }
    }
    dib
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_survive_the_bitmap_format() {
        let img = Image {
            width: 3,
            height: 2,
            rgba: (0..24).map(|i| (i * 10) as u8).collect(),
        };
        let back = dib_to_image(&image_to_dib(&img)).unwrap();
        assert_eq!(back, img);
    }

    #[test]
    fn reads_24_bit_bitmaps_with_padded_rows() {
        // 1x2, bottom-up: the first stored row is the bottom one.
        let mut dib = Vec::new();
        dib.extend_from_slice(&40u32.to_le_bytes());
        dib.extend_from_slice(&1i32.to_le_bytes());
        dib.extend_from_slice(&2i32.to_le_bytes());
        dib.extend_from_slice(&1u16.to_le_bytes());
        dib.extend_from_slice(&24u16.to_le_bytes());
        dib.extend_from_slice(&[0u8; 24]);
        dib.extend_from_slice(&[1, 2, 3, 0]); // bottom: B G R + padding
        dib.extend_from_slice(&[4, 5, 6, 0]); // top
        let img = dib_to_image(&dib).unwrap();
        assert_eq!(img.rgba, vec![6, 5, 4, 255, 3, 2, 1, 255]);
    }

    #[test]
    fn text_stops_at_the_terminator() {
        let bytes: Vec<u8> = "hola\0basura"
            .encode_utf16()
            .flat_map(|u| u.to_le_bytes())
            .collect();
        assert_eq!(utf16_text(&bytes), "hola");
    }
}
