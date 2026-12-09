//! JPEG encoding through the Windows Imaging Component, so large frames
//! (the desktop, games) travel smaller and encode faster than as PNG
//! without another image dependency. Windows ships no WebP encoder, only a
//! decoder, so WebP is not offered.

use anyhow::{Context, Result, bail};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatJpeg, GUID_WICPixelFormat24bppBGR,
    IWICImagingFactory, WICBitmapEncoderNoCache,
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
    }
}
