//! Pixel comparison of two screenshots: `vink diff`, visual checks in
//! `vink test`, and the `diff` option of screenshots.

use std::collections::HashMap;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// An 8-bit RGBA image.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(test, derive(schemars::JsonSchema))]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn contains(&self, x: u32, y: u32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }
}

impl std::str::FromStr for Rect {
    type Err = String;

    /// `x,y,width,height`
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let parts: Vec<u32> = s
            .split(',')
            .map(|p| p.trim().parse::<u32>())
            .collect::<Result<_, _>>()
            .map_err(|_| format!("expected x,y,width,height, got '{s}'"))?;
        match parts[..] {
            [x, y, width, height] if width > 0 && height > 0 => Ok(Rect {
                x,
                y,
                width,
                height,
            }),
            _ => Err(format!(
                "expected x,y,width,height with a non-zero size, got '{s}'"
            )),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct DiffOptions {
    /// Largest per-channel difference (0-255) still counted as equal. Absorbs
    /// compression noise and anti-aliasing.
    pub threshold: u8,
    /// Regions to ignore, such as clocks or animated areas.
    pub masks: Vec<Rect>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DiffResult {
    pub width: u32,
    pub height: u32,
    pub changed_pixels: u64,
    pub compared_pixels: u64,
    /// changed_pixels / compared_pixels
    pub changed_ratio: f64,
    /// Smallest rectangle containing every changed pixel.
    pub changed_region: Option<Rect>,
}

pub fn load_png(path: &Path) -> Result<Image> {
    let file = File::open(path).with_context(|| format!("Could not open {}", path.display()))?;
    decode(BufReader::new(file), &path.display().to_string())
}

/// Decodes PNG bytes held in memory.
pub fn decode_png(bytes: &[u8]) -> Result<Image> {
    decode(std::io::Cursor::new(bytes), "the image")
}

fn decode<R: std::io::BufRead + std::io::Seek>(input: R, what: &str) -> Result<Image> {
    let mut decoder = png::Decoder::new(input);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .with_context(|| format!("{what} is not a PNG file"))?;
    let mut buf = vec![0; reader.output_buffer_size().context("PNG is too large")?];
    let info = reader
        .next_frame(&mut buf)
        .with_context(|| format!("Could not decode {what}"))?;
    buf.truncate(info.buffer_size());
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => buf
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        png::ColorType::Indexed => bail!("Indexed PNG was not expanded"),
    };
    Ok(Image {
        width: info.width,
        height: info.height,
        rgba,
    })
}

pub fn write_png(path: &Path, img: &Image) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    let file =
        File::create(path).with_context(|| format!("Could not create {}", path.display()))?;
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), img.width, img.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&img.rgba)?;
    Ok(())
}

/// Compares two images of the same size pixel by pixel.
pub fn diff(a: &Image, b: &Image, opts: &DiffOptions) -> Result<DiffResult> {
    if (a.width, a.height) != (b.width, b.height) {
        bail!(
            "Images differ in size: {}x{} vs {}x{}. Capture both with the same window and max_width.",
            a.width,
            a.height,
            b.width,
            b.height
        );
    }
    let mut changed = 0u64;
    let mut compared = 0u64;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (u32::MAX, u32::MAX, 0u32, 0u32);
    for y in 0..a.height {
        for x in 0..a.width {
            if opts.masks.iter().any(|m| m.contains(x, y)) {
                continue;
            }
            compared += 1;
            let i = ((y * a.width + x) * 4) as usize;
            let differs = (0..4).any(|c| a.rgba[i + c].abs_diff(b.rgba[i + c]) > opts.threshold);
            if differs {
                changed += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    Ok(DiffResult {
        width: a.width,
        height: a.height,
        changed_pixels: changed,
        compared_pixels: compared,
        changed_ratio: if compared == 0 {
            0.0
        } else {
            changed as f64 / compared as f64
        },
        changed_region: (changed > 0).then(|| Rect {
            x: min_x,
            y: min_y,
            width: max_x - min_x + 1,
            height: max_y - min_y + 1,
        }),
    })
}

/// `b` dimmed to gray, with changed pixels in red and masked regions in blue.
pub fn highlight(a: &Image, b: &Image, opts: &DiffOptions) -> Image {
    let mut out = Vec::with_capacity(b.rgba.len());
    for y in 0..b.height {
        for x in 0..b.width {
            let i = ((y * b.width + x) * 4) as usize;
            let px = &b.rgba[i..i + 4];
            let gray = ((px[0] as u32 * 3 + px[1] as u32 * 6 + px[2] as u32) / 10) as u8 / 3 + 40;
            let masked = opts.masks.iter().any(|m| m.contains(x, y));
            let changed =
                !masked && (0..4).any(|c| a.rgba[i + c].abs_diff(b.rgba[i + c]) > opts.threshold);
            out.extend_from_slice(&if changed {
                [255, 0, 0, 255]
            } else if masked {
                [gray / 2, gray / 2, 160, 255]
            } else {
                [gray, gray, gray, 255]
            });
        }
    }
    Image {
        width: b.width,
        height: b.height,
        rgba: out,
    }
}

/// Whether every pixel of an image is the same color, up to `threshold`.
pub fn is_flat(img: &Image, threshold: u8) -> bool {
    let Some((first, rest)) = img.rgba.as_chunks::<4>().0.split_first() else {
        return true;
    };
    rest.iter()
        .all(|p| (0..4).all(|c| p[c].abs_diff(first[c]) <= threshold))
}

/// Where `part` is in `img`, the best match first: the places where at most
/// `max_ratio` of its pixels differ by more than `threshold`, and most of
/// those that are least like its background do not: an icon is not found where
/// only its background is. Matches that overlap by more than half count as one.
pub fn find(img: &Image, part: &Image, threshold: u8, max_ratio: f64) -> Vec<Rect> {
    /// A part that is in so many places is in no place of its own.
    const ENOUGH: usize = 1_000;
    /// How many pixels have to say that it is there.
    const TELLING: usize = 64;
    let (w, h) = (part.width, part.height);
    if w == 0 || h == 0 || w > img.width || h > img.height {
        return Vec::new();
    }
    let pixels = part.rgba.as_chunks::<4>().0;
    let window = img.rgba.as_chunks::<4>().0;
    let mut count: HashMap<[u8; 4], usize> = HashMap::new();
    for p in pixels {
        *count.entry(*p).or_default() += 1;
    }
    let common = count.iter().max_by_key(|(color, n)| (**n, **color));
    let common = common.map_or([0; 4], |(color, _)| *color);
    // Those pixels go first: a wrong place is given up after a few of them.
    let mut order: Vec<usize> = (0..pixels.len()).collect();
    let stands_out = |p: &[u8; 4]| (0..4).map(|c| u32::from(p[c].abs_diff(common[c]))).sum();
    order.sort_by_key(|&i| std::cmp::Reverse::<u32>(stands_out(&pixels[i])));
    let allowed = (max_ratio * pixels.len() as f64) as usize;
    let telling = TELLING.min(pixels.len());

    let mut found: Vec<(usize, Rect)> = Vec::new();
    'rows: for y in 0..=img.height - h {
        'places: for x in 0..=img.width - w {
            let start = (y * img.width + x) as usize;
            let mut wrong = 0;
            for (n, &i) in order.iter().enumerate() {
                let (row, column) = (i / w as usize, i % w as usize);
                let here = &window[start + row * img.width as usize + column];
                if (0..4).any(|c| here[c].abs_diff(pixels[i][c]) > threshold) {
                    wrong += 1;
                    if wrong > allowed || (n < telling && wrong > telling / 2) {
                        continue 'places;
                    }
                }
            }
            let place = Rect {
                x,
                y,
                width: w,
                height: h,
            };
            found.push((wrong, place));
            if found.len() >= ENOUGH {
                break 'rows;
            }
        }
    }
    found.sort_by_key(|f| f.0);
    let mut out: Vec<Rect> = Vec::new();
    for (_, r) in found {
        let same =
            |o: &Rect| o.x.abs_diff(r.x) < w.div_ceil(2) && o.y.abs_diff(r.y) < h.div_ceil(2);
        if !out.iter().any(same) {
            out.push(r);
        }
    }
    out
}

/// Copies a region out of an image.
pub fn crop(img: &Image, r: Rect) -> Result<Image> {
    if r.x + r.width > img.width || r.y + r.height > img.height {
        bail!(
            "Crop {r:?} is outside the {}x{} image",
            img.width,
            img.height
        );
    }
    let mut rgba = Vec::with_capacity((r.width * r.height * 4) as usize);
    for y in r.y..r.y + r.height {
        let start = ((y * img.width + r.x) * 4) as usize;
        rgba.extend_from_slice(&img.rgba[start..start + (r.width * 4) as usize]);
    }
    Ok(Image {
        width: r.width,
        height: r.height,
        rgba,
    })
}

/// Grows a rectangle by `pad` pixels on each side, clamped to the image.
pub fn pad(r: Rect, pad: u32, width: u32, height: u32) -> Rect {
    let x = r.x.saturating_sub(pad);
    let y = r.y.saturating_sub(pad);
    Rect {
        x,
        y,
        width: (r.x + r.width + pad).min(width) - x,
        height: (r.y + r.height + pad).min(height) - y,
    }
}

/// PNG bytes of an image.
pub fn encode_png(img: &Image) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, img.width, img.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&img.rgba)?;
    }
    Ok(out)
}
/// Compares two PNG files and optionally writes a highlighted diff image.
pub fn compare_files(
    a: &Path,
    b: &Path,
    opts: &DiffOptions,
    highlight_out: Option<&Path>,
) -> Result<DiffResult> {
    let (ia, ib) = (load_png(a)?, load_png(b)?);
    let result = diff(&ia, &ib, opts)?;
    if let Some(out) = highlight_out {
        write_png(out, &highlight(&ia, &ib, opts))?;
    }
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, px: [u8; 4]) -> Image {
        Image {
            width: w,
            height: h,
            rgba: px.repeat((w * h) as usize),
        }
    }

    fn set(img: &mut Image, x: u32, y: u32, px: [u8; 4]) {
        let i = ((y * img.width + x) * 4) as usize;
        img.rgba[i..i + 4].copy_from_slice(&px);
    }

    #[test]
    fn identical_images_have_no_changes() {
        let a = solid(4, 3, [10, 20, 30, 255]);
        let r = diff(&a, &a.clone(), &DiffOptions::default()).unwrap();
        assert_eq!(r.changed_pixels, 0);
        assert_eq!(r.compared_pixels, 12);
        assert_eq!(r.changed_region, None);
    }

    #[test]
    fn reports_the_changed_region() {
        let a = solid(10, 10, [0, 0, 0, 255]);
        let mut b = a.clone();
        set(&mut b, 2, 3, [255, 255, 255, 255]);
        set(&mut b, 6, 4, [255, 255, 255, 255]);
        let r = diff(&a, &b, &DiffOptions::default()).unwrap();
        assert_eq!(r.changed_pixels, 2);
        assert_eq!(
            r.changed_region,
            Some(Rect {
                x: 2,
                y: 3,
                width: 5,
                height: 2
            })
        );
    }

    #[test]
    fn threshold_and_masks_ignore_noise() {
        let a = solid(10, 10, [100, 100, 100, 255]);
        let mut b = a.clone();
        set(&mut b, 0, 0, [105, 100, 100, 255]); // noise
        set(&mut b, 9, 9, [0, 0, 0, 255]); // masked clock
        let opts = DiffOptions {
            threshold: 8,
            masks: vec!["8,8,2,2".parse().unwrap()],
        };
        let r = diff(&a, &b, &opts).unwrap();
        assert_eq!(r.changed_pixels, 0);
        assert_eq!(r.compared_pixels, 96);
        let hl = highlight(&a, &b, &opts);
        assert_eq!(hl.rgba.len(), b.rgba.len());
    }

    #[test]
    fn size_mismatch_is_an_error() {
        let err = diff(
            &solid(2, 2, [0; 4]),
            &solid(3, 2, [0; 4]),
            &DiffOptions::default(),
        )
        .unwrap_err();
        assert!(err.to_string().contains("differ in size"));
    }

    #[test]
    fn finds_a_part_where_it_is_now() {
        let mark = |img: &mut Image, (x, y): (u32, u32)| {
            for i in 0..4 {
                set(img, x + i, y + i, [200, 40, 40, 255]);
            }
        };
        let mut was = solid(60, 40, [20, 20, 20, 255]);
        mark(&mut was, (8, 8));
        let part = crop(&was, "4,4,12,12".parse().unwrap()).unwrap();
        assert!(!is_flat(&part, 8));
        let places = |img: &Image, max_ratio| {
            let found = find(img, &part, 8, max_ratio);
            found.iter().map(|r| (r.x, r.y)).collect::<Vec<_>>()
        };
        assert_eq!(places(&was, 0.0), [(4, 4)]);

        let mut now = solid(60, 40, [22, 20, 20, 255]);
        mark(&mut now, (41, 23));
        assert_eq!(places(&now, 0.0), [(37, 19)]);
        // Places next to the best one are not others.
        assert_eq!(places(&now, 0.05)[0], (37, 19));
        assert_eq!(places(&now, 0.02), [(37, 19)]);
        // Two of them: the caller decides what that means.
        mark(&mut now, (10, 10));
        assert_eq!(places(&now, 0.0).len(), 2);
        assert!(places(&solid(60, 40, [20, 20, 20, 255]), 0.02).is_empty());
        assert!(places(&solid(5, 5, [20, 20, 20, 255]), 0.0).is_empty());
        assert!(is_flat(&solid(4, 4, [9, 9, 9, 255]), 0));
    }

    #[test]
    fn parses_rects() {
        assert!("1,2,3".parse::<Rect>().is_err());
        assert!("1,2,0,4".parse::<Rect>().is_err());
        assert_eq!(
            "1, 2, 3, 4".parse::<Rect>().unwrap(),
            Rect {
                x: 1,
                y: 2,
                width: 3,
                height: 4
            }
        );
    }

    #[test]
    fn png_round_trip() {
        let dir = std::env::temp_dir().join(format!("vink-imagediff-{}", std::process::id()));
        let path = dir.join("a.png");
        let mut img = solid(5, 4, [1, 2, 3, 255]);
        set(&mut img, 3, 2, [9, 9, 9, 255]);
        write_png(&path, &img).unwrap();
        assert_eq!(load_png(&path).unwrap(), img);
        let _ = std::fs::remove_dir_all(dir);
    }
}
