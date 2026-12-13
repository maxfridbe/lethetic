//! User-attached images.
//!
//! An attachment is resized (long edge <= 1024 by default), stored as a PNG under
//! `<cwd>/.lethetic/images/` and referenced from the user message text by a marker
//! `[[lethetic-image:<relative path>|<width>x<height>]]`. The marker is turned into
//! an OpenAI `image_url` part when the request is built (see `context::api`), is
//! counted by the token estimator as `ceil(w/32) * ceil(h/32)` image tokens, and is
//! replaced by `[image omitted]` when the context must shrink.

use base64::Engine as _;
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::path::Path;

pub const DEFAULT_LONG_EDGE: u32 = 1024;
pub const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;
const PREFIX: &str = "[[lethetic-image:";
const SUFFIX: &str = "]]";
pub const OMITTED: &str = "[image omitted]";
/// Pixels per vision token side (nextcuda's tower uses 32x32 patches).
const TOKEN_SIDE: u32 = 32;

/// A prepared (resized, PNG-encoded) image.
pub struct PreparedImage {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Decode png/jpeg/webp/gif bytes, bound the long edge, and re-encode as PNG.
pub fn prepare(bytes: &[u8], long_edge: u32) -> Result<PreparedImage, String> {
    if bytes.is_empty() {
        return Err("image is empty".to_string());
    }
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(format!(
            "image exceeds the {} MB limit",
            MAX_UPLOAD_BYTES / 1024 / 1024
        ));
    }
    let image = image::load_from_memory(bytes)
        .map_err(|error| format!("unsupported or corrupt image: {error}"))?;
    let image = if image.width() > long_edge || image.height() > long_edge {
        image.resize(
            long_edge,
            long_edge,
            image::imageops::FilterType::CatmullRom,
        )
    } else {
        image
    };
    let mut png = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|error| format!("could not encode image: {error}"))?;
    Ok(PreparedImage {
        png,
        width: image.width(),
        height: image.height(),
    })
}

/// Persist a prepared image under `<cwd>/.lethetic/images/` and return its marker.
pub fn store(cwd: &Path, image: &PreparedImage) -> Result<String, String> {
    let digest = Sha256::digest(&image.png);
    let name = format!(
        "{}.png",
        digest[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let relative = format!(".lethetic/images/{name}");
    let directory = cwd.join(".lethetic/images");
    std::fs::create_dir_all(&directory)
        .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    std::fs::write(directory.join(&name), &image.png)
        .map_err(|error| format!("cannot store image: {error}"))?;
    Ok(marker(&relative, image.width, image.height))
}

/// Attach an image file: prepare it, store it, return the marker.
pub fn attach_file(cwd: &Path, path: &str) -> Result<(String, u32, u32), String> {
    let full = cwd.join(path.trim());
    let bytes =
        std::fs::read(&full).map_err(|error| format!("cannot read {}: {error}", full.display()))?;
    let image = prepare(&bytes, DEFAULT_LONG_EDGE)?;
    let marker = store(cwd, &image)?;
    Ok((marker, image.width, image.height))
}

/// Attach raw uploaded bytes (e.g. from the browser).
pub fn attach_bytes(cwd: &Path, bytes: &[u8]) -> Result<(String, u32, u32), String> {
    let image = prepare(bytes, DEFAULT_LONG_EDGE)?;
    let marker = store(cwd, &image)?;
    Ok((marker, image.width, image.height))
}

/// Read an image from the host clipboard with `wl-paste` (Wayland) or `xclip` (X11).
pub fn clipboard_png() -> Result<Vec<u8>, String> {
    let attempts: [(&str, &[&str]); 2] = [
        ("wl-paste", &["--type", "image/png"]),
        (
            "xclip",
            &["-selection", "clipboard", "-t", "image/png", "-o"],
        ),
    ];
    let mut found_tool = false;
    for (program, args) in attempts {
        match std::process::Command::new(program).args(args).output() {
            Ok(output) => {
                found_tool = true;
                if output.status.success() && !output.stdout.is_empty() {
                    return Ok(output.stdout);
                }
            }
            Err(_) => continue,
        }
    }
    Err(if found_tool {
        "the clipboard does not contain an image".to_string()
    } else {
        "no clipboard tool found: install wl-clipboard (wl-paste) or xclip to paste images"
            .to_string()
    })
}

pub fn marker(relative_path: &str, width: u32, height: u32) -> String {
    format!("{PREFIX}{relative_path}|{width}x{height}{SUFFIX}")
}

#[derive(Debug, PartialEq, Eq)]
pub struct Marker<'a> {
    pub start: usize,
    pub end: usize,
    pub path: &'a str,
    pub width: u32,
    pub height: u32,
}

/// All image markers in `text`, in order.
pub fn markers(text: &str) -> Vec<Marker<'_>> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find(PREFIX) {
        let start = from + offset;
        let body_start = start + PREFIX.len();
        let Some(close) = text[body_start..].find(SUFFIX) else {
            break;
        };
        let end = body_start + close + SUFFIX.len();
        let body = &text[body_start..body_start + close];
        if let Some((path, dims)) = body.rsplit_once('|')
            && let Some((w, h)) = dims.split_once('x')
            && let (Ok(width), Ok(height)) = (w.parse(), h.parse())
            && !path.contains("..")
            && !path.starts_with('/')
        {
            found.push(Marker {
                start,
                end,
                path,
                width,
                height,
            });
        }
        from = end;
    }
    found
}

/// Estimated vision tokens for one image.
pub fn image_tokens(width: u32, height: u32) -> usize {
    (width.div_ceil(TOKEN_SIDE) as usize) * (height.div_ceil(TOKEN_SIDE) as usize)
}

/// Total vision tokens of all markers in `text`.
pub fn text_image_tokens(text: &str) -> usize {
    markers(text)
        .iter()
        .map(|m| image_tokens(m.width, m.height))
        .sum()
}

/// Replace every marker with `[image omitted]`; true when anything changed.
pub fn omit_images(text: &mut String) -> bool {
    let found = markers(text);
    if found.is_empty() {
        return false;
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for m in &found {
        out.push_str(&text[last..m.start]);
        out.push_str(OMITTED);
        last = m.end;
    }
    out.push_str(&text[last..]);
    *text = out;
    true
}

/// Split a user message into its text (markers removed) and `data:` URIs for the
/// images that can still be read from `cwd`; unreadable ones become a text note.
pub fn split_for_request(text: &str, cwd: &Path) -> (String, Vec<String>) {
    let found = markers(text);
    let mut out = String::new();
    let mut uris = Vec::new();
    let mut last = 0;
    for m in &found {
        out.push_str(&text[last..m.start]);
        last = m.end;
        match std::fs::read(cwd.join(m.path)) {
            Ok(bytes) => uris.push(base64::engine::general_purpose::STANDARD.encode(bytes)),
            Err(_) => out.push_str("[image unavailable]"),
        }
    }
    out.push_str(&text[last..]);
    (out, uris)
}

/// `data:image/png;base64,...` thumbnail (long edge <= 96) of a prepared PNG.
pub fn thumbnail_data_uri(png: &[u8]) -> Result<String, String> {
    let thumb = prepare(png, 96)?;
    Ok(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(thumb.png)
    ))
}

/// Short label shown in the input line for a pending attachment.
pub fn label(width: u32, height: u32) -> String {
    format!("[image: {width}x{height}]")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32) -> Vec<u8> {
        let image = image::DynamicImage::new_rgb8(width, height);
        let mut out = Vec::new();
        image
            .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    #[test]
    fn prepare_bounds_the_long_edge() {
        let prepared = prepare(&png(2048, 1024), 1024).unwrap();
        assert_eq!((prepared.width, prepared.height), (1024, 512));
        assert!(prepare(b"not an image", 1024).is_err());
        assert!(prepare(&[], 1024).is_err());
    }

    #[test]
    fn marker_round_trip_tokens_and_omission() {
        let m = marker(".lethetic/images/ab.png", 1024, 768);
        let mut text = format!("look {m} and {m} done");
        let found = markers(&text);
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].width, found[0].height), (1024, 768));
        assert_eq!(image_tokens(1024, 768), 768);
        assert_eq!(text_image_tokens(&text), 1536);
        assert!(omit_images(&mut text));
        assert_eq!(text, "look [image omitted] and [image omitted] done");
        assert!(!omit_images(&mut text));
        // unsafe paths are not markers
        assert!(markers("[[lethetic-image:../../etc/passwd|1x1]]").is_empty());
        assert!(markers("[[lethetic-image:/etc/passwd|1x1]]").is_empty());
    }

    #[test]
    fn attach_stores_by_reference_and_request_gets_data() {
        let dir = tempfile::tempdir().unwrap();
        let (marker, w, h) = attach_bytes(dir.path(), &png(64, 32)).unwrap();
        assert_eq!((w, h), (64, 32));
        assert!(marker.starts_with("[[lethetic-image:.lethetic/images/"));
        let (text, uris) = split_for_request(&format!("hi {marker}"), dir.path());
        assert_eq!(text.trim(), "hi");
        assert_eq!(uris.len(), 1);
        let (text, uris) =
            split_for_request("[[lethetic-image:.lethetic/images/zz.png|1x1]]", dir.path());
        assert_eq!(text, "[image unavailable]");
        assert!(uris.is_empty());
    }
}
