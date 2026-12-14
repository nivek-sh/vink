//! The pictures and the texts of a report. A picture is drawn again from its
//! pixels, so what goes in the page is a PNG made here, whatever the file was.

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::results::Shadow;
use crate::case::{DUMP, EVIDENCE, FRAME, IMAGES, LOGS, OUTPUT, Opened, Places};
use crate::instances::format_bytes;
use crate::recorder::Expect;
use crate::runs::RunOutput;
use crate::{base64, imagediff};

/// Most bytes of the file of a picture, and of all of them in the page.
const MAX_PICTURE: u64 = 32 * 1024 * 1024;
const MAX_PICTURES: usize = 64 * 1024 * 1024;
/// Most pixels of a picture: more than an 8K screen.
const MAX_PIXELS: u64 = 40_000_000;
/// Most bytes of a text. Its end stays: that is where a failure is.
pub const MAX_TEXT: usize = 256 * 1024;
const MAX_TEXTS: usize = 20;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Picture {
    pub name: String,
    /// What it shows, also for who cannot see it.
    pub what: String,
    /// The comparison it is of, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comparison: Option<String>,
    /// The steps that compare the window with it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<usize>,
    pub width: u32,
    pub height: u32,
    /// A `data:` URI.
    pub data: String,
}

impl Picture {
    /// One that still has no pixels.
    fn new(name: &str, what: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            what: what.into(),
            comparison: None,
            steps: Vec::new(),
            width: 0,
            height: 0,
            data: String::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Text {
    pub name: String,
    pub what: String,
    pub text: String,
    /// Bytes before `text` that are not here.
    pub cut: u64,
}

/// The pictures so far, and why others are not there.
pub struct Gallery {
    off: bool,
    pub pictures: Vec<Picture>,
    pub refused: Vec<String>,
    used: usize,
}

impl Gallery {
    pub fn new(off: bool) -> Self {
        let refused = off.then(|| "Pictures: the report was made without them".into());
        Self {
            off,
            pictures: Vec::new(),
            refused: refused.into_iter().collect(),
            used: 0,
        }
    }

    /// Adds `picture` with the pixels of a file of `bytes`, which `read` reads.
    fn add(&mut self, mut picture: Picture, bytes: u64, read: impl FnOnce() -> Result<Vec<u8>>) {
        if self.off {
            return;
        }
        let draw = || -> Result<()> {
            let size = format_bytes(bytes);
            ensure!(bytes <= MAX_PICTURE, "It is too large: {size}");
            let (width, height, png) = redraw(&read()?)?;
            (picture.width, picture.height) = (width, height);
            picture.data = format!("data:image/png;base64,{}", base64::encode(&png));
            ensure!(
                self.used + picture.data.len() <= MAX_PICTURES,
                "The ones before it already fill the report"
            );
            Ok(())
        };
        match draw() {
            Ok(()) => {
                self.used += picture.data.len();
                self.pictures.push(picture);
            }
            Err(e) => self.refused.push(format!(
                "A picture, {}, {}: {e:#}",
                picture.name, picture.what
            )),
        }
    }
}

/// The size and a new PNG of a PNG. Fails for anything else, and before
/// taking memory for one that says it is huge.
pub fn redraw(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let number = |at: usize| Some(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let is_png = bytes.starts_with(b"\x89PNG\r\n\x1a\n") && bytes.get(12..16) == Some(b"IHDR");
    let size = number(16).zip(number(20)).filter(|_| is_png);
    let (width, height) = size.context("It is not a PNG")?;
    ensure!(
        u64::from(width) * u64::from(height) <= MAX_PIXELS,
        "It is too large: {width}x{height}"
    );
    let image = imagediff::decode_png(bytes).context("It is damaged")?;
    Ok((image.width, image.height, imagediff::encode_png(&image)?))
}

/// Text in UTF-8, or in UTF-16 when it says so: what Windows PowerShell makes
/// of `>`.
pub fn decode(bytes: &[u8]) -> String {
    let wide = |bytes: &[u8], of: fn([u8; 2]) -> u16| {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|b| of(*b)).collect();
        String::from_utf16_lossy(&units)
    };
    match bytes {
        [0xFF, 0xFE, rest @ ..] => wide(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => wide(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

/// Keeps the last `MAX_TEXT` bytes of what is written to it.
#[derive(Default)]
struct Tail {
    bytes: Vec<u8>,
    cut: u64,
}

impl Tail {
    fn trim(&mut self) {
        let over = self.bytes.len().saturating_sub(MAX_TEXT);
        self.bytes.drain(..over);
        self.cut += over as u64;
    }

    /// The text, from the beginning of a line and without known folders.
    fn text(mut self, name: &str, what: &str, places: &Places) -> Text {
        self.trim();
        let end = self.bytes.iter().position(|b| *b == b'\n');
        if let Some(end) = end.filter(|_| self.cut > 0) {
            self.bytes.drain(..=end);
            self.cut += end as u64 + 1;
        }
        let mut text = Value::String(decode(&self.bytes));
        places.hide_to_read(&mut text);
        Text {
            name: name.into(),
            what: what.into(),
            text: text.as_str().unwrap_or_default().into(),
            cut: self.cut,
        }
    }
}

impl Write for Tail {
    fn write(&mut self, part: &[u8]) -> std::io::Result<usize> {
        self.bytes.extend_from_slice(part);
        if self.bytes.len() > 4 * MAX_TEXT {
            self.trim();
        }
        Ok(part.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Puts the pictures of a case in `gallery`, and answers what its app wrote.
pub fn of_case(
    opened: &mut Opened,
    places: &Places,
    gallery: &mut Gallery,
    missing: &mut Vec<String>,
) -> Result<Vec<Text>> {
    let case = opened.package.case.clone();
    let frame = format!("{EVIDENCE}{FRAME}");
    if case.outcome.crash.is_none() {
        missing.push("How the app looked at the end of the original run: a case only has a picture of that for a crash".into());
    } else if !case.files.iter().any(|f| f.path == frame)
        && !case.left_out.iter().any(|l| l.contains("image"))
    {
        missing.push("The last picture before the crash: it was not kept".into());
    }
    let mut texts = Vec::new();
    let mut more_logs = 0;
    for file in &case.files {
        let name = file.path.as_str();
        if name == frame || name.starts_with(IMAGES) {
            let mut picture = Picture::new(name, "the last picture before the crash");
            if name != frame {
                picture.steps = steps_with(opened, name);
                let steps: Vec<String> = picture.steps.iter().map(usize::to_string).collect();
                picture.what = match steps.is_empty() {
                    true => "a picture that no step uses".into(),
                    false => format!("what step {} expects to see", steps.join(" and ")),
                };
            }
            gallery.add(picture, file.bytes, || {
                let mut bytes = Vec::new();
                opened.copy(file, &mut bytes)?;
                Ok(bytes)
            });
            continue;
        }
        let Some(evidence) = name.strip_prefix(EVIDENCE) else {
            continue;
        };
        if evidence == DUMP {
            missing.push("The crash dump: the case has it, and it is not put in reports because it is a piece of the app's memory".into());
        } else if evidence == OUTPUT {
            ensure!(file.bytes <= MAX_PICTURE, "Its {name} is too long");
            let mut bytes = Vec::new();
            opened.copy(file, &mut bytes)?;
            texts.extend(output(&bytes, places, missing));
        } else if evidence.starts_with(LOGS) {
            if texts.len() == MAX_TEXTS {
                more_logs += 1;
                continue;
            }
            let mut tail = Tail::default();
            opened.copy(file, &mut tail)?;
            texts.push(tail.text(evidence, "What this log gained during the run", places));
        } else {
            missing.push(format!(
                "{name}: the case has it, and this vink does not know what it is"
            ));
        }
    }
    if more_logs > 0 {
        missing.push(format!("{more_logs} more logs, which the case has"));
    }
    Ok(texts)
}

/// The steps of a case that compare the window with `image`.
fn steps_with(opened: &Opened, image: &str) -> Vec<usize> {
    let uses =
        |on: &Expect| matches!(on, Expect::Image { file, .. } if file.to_str() == Some(image));
    let steps = opened.package.recorded.iter().enumerate();
    steps
        .filter(|(_, rec)| rec.wait.iter().any(|check| uses(&check.on)))
        .map(|(i, _)| i + 1)
        .collect()
}

/// What the app printed, one text for each way it did.
fn output(bytes: &[u8], places: &Places, missing: &mut Vec<String>) -> Vec<Text> {
    let Ok(output) = serde_json::from_slice::<RunOutput>(bytes) else {
        missing.push("What the app printed: the case has it, and it cannot be read".into());
        return Vec::new();
    };
    if output.truncated {
        missing.push("The beginning of what the app printed: only its end was kept".into());
    }
    let kinds = [
        ("What the app printed (stdout)", &output.stdout),
        ("What the app printed as errors (stderr)", &output.stderr),
        ("What the app told debuggers", &output.debug_output),
    ];
    let mut texts: Vec<Text> = kinds
        .into_iter()
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(what, lines)| {
            let mut tail = Tail::default();
            let _ = tail.write_all(lines.join("\n").as_bytes());
            tail.text(OUTPUT, what, places)
        })
        .collect();
    if texts.is_empty() {
        texts.push(Tail::default().text(OUTPUT, "The app printed nothing", places));
    }
    texts
}

/// The pictures that `vink shadow` keeps next to its report.json. That file
/// also says in which folder, but it may be somebody else's: following it
/// would let it choose what to take from this computer.
pub fn of_shadow(shadow: &Shadow, folder: &Path, gallery: &mut Gallery, missing: &mut Vec<String>) {
    if shadow.outcome == "equal" || gallery.off {
        return;
    }
    let mut none = true;
    for (file, what) in [
        ("a.png", "copy a"),
        ("b.png", "copy b"),
        ("diff.png", "what differs between the two copies, in red"),
    ] {
        let path = folder.join(file);
        let Ok(found) = std::fs::metadata(&path) else {
            continue;
        };
        none = false;
        let mut picture = Picture::new(file, what);
        picture.comparison = Some(shadow.name.clone());
        gallery.add(picture, found.len(), || Ok(std::fs::read(&path)?));
    }
    if none {
        missing.push(format!(
            "The pictures of {}: there are none next to that file. They are with the report.json in the folder that `vink shadow` kept",
            shadow.name
        ));
    }
}
