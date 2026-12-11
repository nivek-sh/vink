//! JPEG encoding and image decoding through the Windows Imaging Component, so
//! large frames (the desktop, games) travel smaller and encode faster than as
//! PNG without another image dependency, and `vink view` decodes JPEG/PNG
//! frames directly into 32-bit BGRA for GDI. Windows ships no WebP encoder,
//! only a decoder, so WebP is not offered.

use anyhow::{Context, Result, bail};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
    GUID_WICPixelFormat32bppBGRA, IWICImagingFactory, WICBitmapDitherTypeNone,
    WICBitmapEncoderNoCache, WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::StructuredStorage::{IPropertyBag2, PROPBAG2};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, STATFLAG_NONAME,
    STATSTG, STREAM_SEEK_SET,
};
use windows::Win32::System::Variant::{VARIANT, VT_R4};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{GUID, PWSTR, w};

pub const DEFAULT_QUALITY: u8 = 85;

/// Reusable WIC decoder for one worker thread. Keeping the factory alive
/// avoids recreating COM objects on every live-view frame.
pub struct WicDecoder {
    factory: IWICImagingFactory,
}

impl WicDecoder {
    pub fn new() -> Result<Self> {
        unsafe {
            // Worker threads may not have initialized COM yet; an existing
            // apartment of another kind is fine too.
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let factory: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                    .context("Creating the WIC imaging factory failed")?;
            Ok(Self { factory })
        }
    }

    /// Decodes JPEG or PNG bytes into top-down 32-bit BGRA pixels ready for
    /// Win32 GDI (`StretchDIBits` with negative height).
    pub fn decode_bgra(&self, bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
        if bytes.is_empty() {
            bail!("Empty image buffer");
        }
        unsafe {
            let stream = SHCreateMemStream(Some(bytes)).context("SHCreateMemStream failed")?;
            let decoder = self
                .factory
                .CreateDecoderFromStream(
                    &stream,
                    std::ptr::null(),
                    WICDecodeMetadataCacheOnDemand,
                )
                .context("WIC could not decode image stream")?;
            let frame = decoder.GetFrame(0).context("WIC image has no frame 0")?;
            let (mut width, mut height) = (0u32, 0u32);
            frame
                .GetSize(&mut width, &mut height)
                .context("WIC GetSize failed")?;
            if width == 0 || height == 0 {
                bail!("Decoded image has zero dimensions ({width}x{height})");
            }
            let converter = self
                .factory
                .CreateFormatConverter()
                .context("WIC CreateFormatConverter failed")?;
            converter
                .Initialize(
                    &frame,
                    &GUID_WICPixelFormat32bppBGRA,
                    WICBitmapDitherTypeNone,
                    None,
                    0.0,
                    WICBitmapPaletteTypeMedianCut,
                )
                .context("WIC format conversion to 32bpp BGRA failed")?;
            let stride = width
                .checked_mul(4)
                .context("Image width overflows BGRA stride")?;
            let byte_len = (stride as usize)
                .checked_mul(height as usize)
                .context("Image size overflows buffer length")?;
            let mut bgra = vec![0u8; byte_len];
            converter
                .CopyPixels(std::ptr::null(), stride, &mut bgra)
                .context("WIC CopyPixels failed")?;
            Ok((width, height, bgra))
        }
    }
}

/// Decodes JPEG or PNG bytes into top-down 32-bit BGRA pixels.
#[cfg(test)]
pub fn decode_bgra(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    WicDecoder::new()?.decode_bgra(bytes)
}

/// Encodes an RGBA image as a JPEG of `quality` (1-100).
pub fn encode_jpeg(width: u32, height: u32, rgba: &[u8], quality: u8) -> Result<Vec<u8>> {
    if rgba.len() != width as usize * height as usize * 4 {
        bail!("RGBA buffer does not match {width}x{height}");
    }
    // WIC's JPEG encoder takes 24-bit BGR.
    let mut bgr = Vec::with_capacity(width as usize * height as usize * 3);
    for px in rgba.as_chunks::<4>().0 {
        bgr.extend_from_slice(&[px[2], px[1], px[0]]);
    }
    let quality = quality.clamp(1, 100) as f32 / 100.0;
    unsafe {
        // The agent's request threads have no apartment yet; an existing one
        // of another kind is fine too.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .context("Creating the WIC imaging factory failed")?;
        let stream = SHCreateMemStream(None).context("SHCreateMemStream failed")?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;

        let mut frame = None;
        let mut options: Option<IPropertyBag2> = None;
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let frame = frame.context("WIC returned no JPEG frame")?;
        let options = options.context("WIC returned no JPEG options")?;
        let name = w!("ImageQuality");
        let prop = PROPBAG2 {
            vt: VT_R4,
            pstrName: PWSTR(name.as_ptr() as *mut u16),
            ..Default::default()
        };
        options.Write(1, &prop, &VARIANT::from(quality))?;
        frame.Initialize(&options)?;
        frame.SetSize(width, height)?;
        let mut format: GUID = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        if format != GUID_WICPixelFormat24bppBGR {
            bail!("WIC's JPEG encoder does not take 24-bit BGR");
        }
        frame.WritePixels(height, width * 3, &bgr)?;
        frame.Commit()?;
        encoder.Commit()?;

        let mut stat = STATSTG::default();
        stream.Stat(&mut stat, STATFLAG_NONAME)?;
        let mut out = vec![0u8; stat.cbSize as usize];
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut read = 0u32;
        stream
            .Read(out.as_mut_ptr().cast(), out.len() as u32, Some(&mut read))
            .ok()?;
        out.truncate(read as usize);
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_a_decodable_jpeg() {
        let (w, h) = (64u32, 32u32);
        let rgba: Vec<u8> = (0..w * h)
            .flat_map(|i| [(i % 256) as u8, 128, 255 - (i % 256) as u8, 255])
            .collect();
        let jpeg = encode_jpeg(w, h, &rgba, 80).unwrap();
        // SOI marker first, EOI last.
        assert_eq!(&jpeg[..2], &[0xFF, 0xD8]);
        assert_eq!(&jpeg[jpeg.len() - 2..], &[0xFF, 0xD9]);
        let small = encode_jpeg(w, h, &rgba, 10).unwrap();
        assert!(small.len() < jpeg.len());

        let (dw, dh, bgra) = decode_bgra(&jpeg).unwrap();
        assert_eq!((dw, dh), (w, h));
        assert_eq!(bgra.len(), (w * h * 4) as usize);
        assert!(bgra.chunks_exact(4).all(|px| px[3] == 255));
    }

    #[test]
    fn decodes_png_into_exact_bgra_pixels() {
        // 2x1: pure red (R=255,G=0,B=0) then pure blue (R=0,G=0,B=255).
        let rgba = [255, 0, 0, 255, 0, 0, 255, 255];
        let png = crate::capture::encode_png(2, 1, &rgba).unwrap();
        let (w, h, bgra) = decode_bgra(&png).unwrap();
        assert_eq!((w, h), (2, 1));
        assert_eq!(bgra, [0, 0, 255, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn rejects_empty_and_corrupt_image_bytes() {
        let decoder = WicDecoder::new().unwrap();
        assert!(decoder.decode_bgra(&[]).is_err());
        assert!(decoder.decode_bgra(b"not an image").is_err());
    }

    #[test]
    #[ignore]
    fn bench_720p_jpeg_and_png_roundtrip() {
        let (w, h) = (1280u32, 720u32);
        // Mixed gradient + high-frequency texture to approximate a real app/game frame.
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let hash = ((x.wrapping_mul(374761393) ^ y.wrapping_mul(668265263)) >> 20) as u8;
                rgba[idx] = ((x * 255 / w) as u8).wrapping_add(hash & 31);
                rgba[idx + 1] = ((y * 255 / h) as u8).wrapping_add((hash >> 2) & 31);
                rgba[idx + 2] = (((x + y) * 127 / (w + h)) as u8).wrapping_add((hash >> 4) & 31);
                rgba[idx + 3] = 255;
            }
        }
        let decoder = WicDecoder::new().unwrap();
        let iters = 20u32;

        let t0 = std::time::Instant::now();
        let mut jpeg = Vec::new();
        for _ in 0..iters {
            jpeg = encode_jpeg(w, h, &rgba, DEFAULT_QUALITY).unwrap();
        }
        let jpeg_enc = t0.elapsed() / iters;

        let t1 = std::time::Instant::now();
        for _ in 0..iters {
            let _ = std::hint::black_box(decoder.decode_bgra(&jpeg).unwrap());
        }
        let jpeg_dec = t1.elapsed() / iters;

        let t2 = std::time::Instant::now();
        let mut png = Vec::new();
        for _ in 0..iters {
            png = crate::capture::encode_png(w, h, &rgba).unwrap();
        }
        let png_enc = t2.elapsed() / iters;

        let t3 = std::time::Instant::now();
        for _ in 0..iters {
            let _ = std::hint::black_box(decoder.decode_bgra(&png).unwrap());
        }
        let png_dec = t3.elapsed() / iters;

        println!(
            "720p JPEG (q={DEFAULT_QUALITY}): size={} KB, encode={jpeg_enc:?}, decode={jpeg_dec:?}, total={:?}",
            jpeg.len() / 1024,
            jpeg_enc + jpeg_dec
        );
        println!(
            "720p PNG (fast): size={} KB, encode={png_enc:?}, decode={png_dec:?}, total={:?}",
            png.len() / 1024,
            png_enc + png_dec
        );
    }
}
