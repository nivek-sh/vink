//! Text recognition with the OCR engine built into Windows
//! (`Windows.Media.Ocr`). It runs on a captured frame in the calling process,
//! so it works for any app, including games that expose no accessibility
//! tree.

use anyhow::{Context, Result, bail};
use serde::Serialize;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize};
use windows::core::HSTRING;

use crate::imagediff::Image;

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Bounds {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Bounds {
    fn union(&self, other: &Bounds) -> Bounds {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Bounds {
            x,
            y,
            width: (self.x + self.width).max(other.x + other.width) - x,
            height: (self.y + self.height).max(other.y + other.height) - y,
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Word {
    pub text: String,
    #[serde(flatten)]
    pub bounds: Bounds,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Line {
    pub text: String,
    #[serde(flatten)]
    pub bounds: Bounds,
    pub words: Vec<Word>,
}

#[derive(Debug, Clone, Serialize)]
pub struct OcrOutput {
    pub language: String,
    pub width: u32,
    pub height: u32,
    pub text: String,
    pub lines: Vec<Line>,
}

/// A match of `find` text, with the point to click.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Match {
    pub text: String,
    #[serde(flatten)]
    pub bounds: Bounds,
    pub center_x: i32,
    pub center_y: i32,
}

fn engine(language: Option<&str>) -> Result<OcrEngine> {
    match language {
        Some(tag) => {
            let lang = Language::CreateLanguage(&HSTRING::from(tag))
                .with_context(|| format!("'{tag}' is not a language tag"))?;
            if !OcrEngine::IsLanguageSupported(&lang)? {
                bail!(
                    "Windows has no OCR language pack for '{tag}'. Add it in Settings > Time & language > Language & region."
                );
            }
            Ok(OcrEngine::TryCreateFromLanguage(&lang)?)
        }
        None => OcrEngine::TryCreateFromUserProfileLanguages().context(
            "Windows has no OCR language pack for your display languages. Add one in Settings > Time & language > Language & region.",
        ),
    }
}

/// How much larger the engine gets the image. It misses all the text of some
/// small windows, or reads nonsense, and finds it at twice the size.
fn enlarge(width: u32, height: u32, max: u32) -> u32 {
    const SMALL: u32 = 1280 * 800;
    let small = width.saturating_mul(height) <= SMALL;
    if small && width.max(height) <= max / 2 {
        2
    } else {
        1
    }
}

/// Where a word at `[x, y, width, height]` is in an image of `size`, if that
/// is where it is after turning the image back by `degrees`.
fn tilted_back([x, y, w, h]: [f64; 4], degrees: f64, size: (u32, u32)) -> Bounds {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let (mid_x, mid_y) = (f64::from(size.0) / 2.0, f64::from(size.1) / 2.0);
    let (dx, dy) = (x + w / 2.0 - mid_x, y + h / 2.0 - mid_y);
    let (cx, cy) = (mid_x + dx * cos - dy * sin, mid_y + dx * sin + dy * cos);
    Bounds {
        x: (cx - w / 2.0).round() as i32,
        y: (cy - h / 2.0).round() as i32,
        width: w.round() as i32,
        height: h.round() as i32,
    }
}

/// Recognizes the text in an image. Coordinates are in image pixels.
pub fn recognize(img: &Image, language: Option<&str>) -> Result<OcrOutput> {
    // Already initialized (in either apartment) is fine.
    let _ = unsafe { RoInitialize(RO_INIT_MULTITHREADED) };

    let max = OcrEngine::MaxImageDimension()?;
    if img.width > max || img.height > max {
        bail!(
            "Image is {}x{}; Windows OCR accepts at most {max} pixels per side. Capture a window or use max_width.",
            img.width,
            img.height
        );
    }

    let times = enlarge(img.width, img.height, max);
    let (width, height) = (img.width * times, img.height * times);
    let larger;
    let rgba = if times == 1 {
        &img.rgba
    } else {
        larger =
            crate::capture::resize_rgba_bilinear(&img.rgba, img.width, img.height, width, height);
        &larger
    };
    let bgra: Vec<u8> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[2], p[1], p[0], p[3]])
        .collect();
    let writer = DataWriter::new()?;
    writer.WriteBytes(&bgra)?;
    let buffer = writer.DetachBuffer()?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(
        &buffer,
        BitmapPixelFormat::Bgra8,
        width as i32,
        height as i32,
    )?;

    let engine = engine(language)?;
    let result = engine.RecognizeAsync(&bitmap)?.join()?;

    // It straightens the image when it takes the text for tilted, also when it
    // is not, and says where the words are in that one.
    let angle = result.TextAngle().and_then(|a| a.Value()).unwrap_or(0.0);
    let mut lines = Vec::new();
    for line in result.Lines()? {
        let mut words = Vec::new();
        for word in line.Words()? {
            let r = word.BoundingRect()?;
            let scaled = [r.X, r.Y, r.Width, r.Height].map(|v| f64::from(v) / f64::from(times));
            words.push(Word {
                text: word.Text()?.to_string(),
                bounds: tilted_back(scaled, angle, (img.width, img.height)),
            });
        }
        let Some(first) = words.first() else {
            continue;
        };
        let bounds = words
            .iter()
            .skip(1)
            .fold(first.bounds.clone(), |acc, w| acc.union(&w.bounds));
        lines.push(Line {
            text: line.Text()?.to_string(),
            bounds,
            words,
        });
    }

    Ok(OcrOutput {
        language: engine.RecognizerLanguage()?.LanguageTag()?.to_string(),
        width: img.width,
        height: img.height,
        text: result.Text()?.to_string(),
        lines,
    })
}

fn normalize(s: &str) -> String {
    s.trim_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase()
}

/// Finds `needle` (case-insensitive, whole words) in the recognized lines.
pub fn find(out: &OcrOutput, needle: &str) -> Vec<Match> {
    let tokens: Vec<String> = needle
        .split_whitespace()
        .map(normalize)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut matches = Vec::new();
    for line in &out.lines {
        let words: Vec<String> = line.words.iter().map(|w| normalize(&w.text)).collect();
        if words.len() < tokens.len() {
            continue;
        }
        for start in 0..=words.len() - tokens.len() {
            if words[start..start + tokens.len()] != tokens[..] {
                continue;
            }
            let span = &line.words[start..start + tokens.len()];
            let bounds = span
                .iter()
                .skip(1)
                .fold(span[0].bounds.clone(), |acc, w| acc.union(&w.bounds));
            matches.push(Match {
                text: span
                    .iter()
                    .map(|w| w.text.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                center_x: bounds.x + bounds.width / 2,
                center_y: bounds.y + bounds.height / 2,
                bounds,
            });
        }
    }
    matches
}

/// Captures a window (or the screen) and recognizes its text.
pub fn read(shot: &crate::frames::Shot, language: Option<&str>) -> Result<OcrOutput> {
    let frame = crate::frames::capture(shot, None)?;
    let out = recognize(&frame.image, language);
    let _ = std::fs::remove_file(&frame.path);
    out
}

/// `None` when `needle` is in the recognized text, or the start of the text
/// that is there instead.
pub fn missing(out: &OcrOutput, needle: &str) -> Option<String> {
    find(out, needle)
        .is_empty()
        .then(|| out.text.chars().take(300).collect())
}

/// Where the text comes from.
pub enum OcrSource {
    /// A PNG file on disk.
    File(std::path::PathBuf),
    /// A fresh capture of a window or the desktop.
    Capture(crate::frames::Shot),
}

/// Recognizes text from a file or a fresh capture. With `find`, returns the
/// matches and their click points instead of every line.
pub fn run(
    source: OcrSource,
    language: Option<&str>,
    find_text: Option<&str>,
) -> Result<serde_json::Value> {
    let (img, path, frame_id) = match source {
        OcrSource::File(p) => {
            let path = p.display().to_string();
            (crate::imagediff::load_png(&p)?, path, None)
        }
        OcrSource::Capture(shot) => {
            let frame = crate::frames::capture(&shot, None)?;
            (frame.image, frame.path, frame.frame_id)
        }
    };
    let out = recognize(&img, language)?;
    let mut read = match find_text {
        Some(needle) => {
            let matches = find(&out, needle);
            serde_json::json!({
                "image": path,
                "language": out.language,
                "found": !matches.is_empty(),
                "matches": matches,
                "text": out.text,
            })
        }
        None => serde_json::json!({ "image": path, "ocr": out }),
    };
    if let Some(id) = frame_id {
        read["frame_id"] = id.into();
    }
    Ok(read)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, x: i32) -> Word {
        Word {
            text: text.into(),
            bounds: Bounds {
                x,
                y: 10,
                width: 40,
                height: 20,
            },
        }
    }

    fn sample() -> OcrOutput {
        let words = vec![word("Save", 0), word("as...", 50), word("Cancel", 120)];
        OcrOutput {
            language: "en-US".into(),
            width: 200,
            height: 50,
            text: "Save as... Cancel".into(),
            lines: vec![Line {
                text: "Save as... Cancel".into(),
                bounds: Bounds {
                    x: 0,
                    y: 10,
                    width: 160,
                    height: 20,
                },
                words,
            }],
        }
    }

    #[test]
    fn only_small_images_are_enlarged_and_never_past_the_limit() {
        assert_eq!(enlarge(640, 400, 10_000), 2);
        assert_eq!(enlarge(1280, 720, 10_000), 2);
        assert_eq!(enlarge(1920, 1080, 10_000), 1);
        assert_eq!(enlarge(6_000, 20, 10_000), 1);
        assert_eq!(enlarge(u32::MAX, u32::MAX, 10_000), 1);
    }

    #[test]
    fn words_are_where_the_image_shows_them_when_it_is_taken_for_tilted() {
        let at = |word, degrees| {
            let b = tilted_back(word, degrees, (640, 400));
            (b.x, b.y)
        };
        assert_eq!(at([41.0, 47.0, 46.0, 14.0], 0.0), (41, 47));
        // What Windows said of a level window. The words are at 41, 47 and at
        // 42, 306.
        let near = |(x, y): (i32, i32), (a, b): (i32, i32)| x.abs_diff(a) < 3 && y.abs_diff(b) < 3;
        assert!(near(at([38.0, 53.0, 46.0, 14.0], 1.4), (41, 47)));
        assert!(near(at([44.0, 310.0, 98.0, 18.0], 1.4), (42, 305)));
    }

    #[test]
    fn finds_phrases_ignoring_case_and_punctuation() {
        let m = find(&sample(), "save AS");
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].text, "Save as...");
        assert_eq!(m[0].bounds.width, 90);
        assert_eq!((m[0].center_x, m[0].center_y), (45, 20));
    }

    #[test]
    fn only_whole_words_match() {
        assert!(find(&sample(), "Canc").is_empty());
        assert_eq!(find(&sample(), "cancel")[0].center_x, 140);
        assert!(find(&sample(), "  ").is_empty());
    }

    #[test]
    fn recognizes_a_blank_image_without_text() {
        // Windows Server CI images may have no OCR language pack.
        if OcrEngine::AvailableRecognizerLanguages().is_ok_and(|l| l.Size().unwrap_or(0) == 0) {
            eprintln!("skipped: no OCR language pack installed");
            return;
        }
        let img = Image {
            width: 64,
            height: 32,
            rgba: [255, 255, 255, 255].repeat(64 * 32),
        };
        let out = recognize(&img, None).unwrap();
        assert!(out.lines.is_empty());
        assert!(!out.language.is_empty());
    }
}
