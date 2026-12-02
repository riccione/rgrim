//! Screenshot destination, filename resolution, and clipboard export.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow};
use chrono::Local;
use image::{ImageEncoder, RgbaImage};

static SCREENSHOT_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Determines where to save screenshots.
/// Priority: `RGRIM_DIR` env var => `~/Pictures/Screenshots` => `XDG_PICTURES_DIR/Screenshots` => `./screenshots`
///
/// The resolution runs once; the returned reference is backed by the
/// process-lifetime `OnceLock`, so callers borrow instead of cloning.
pub fn get_screenshot_directory() -> &'static Path {
    SCREENSHOT_DIR
        .get_or_init(|| {
            if let Ok(env_path) = std::env::var("RGRIM_DIR") {
                return PathBuf::from(env_path);
            }

            let home_screenshots = dirs::home_dir().map(|p| p.join("Pictures").join("Screenshots"));
            let pictures_screenshots = dirs::picture_dir().map(|p| p.join("Screenshots"));
            let local_fallback = PathBuf::from("screenshots");

            if let Some(path) = home_screenshots.as_ref().filter(|p| p.exists()) {
                return path.clone();
            }
            if let Some(path) = pictures_screenshots.as_ref().filter(|p| p.exists()) {
                return path.clone();
            }

            home_screenshots
                .or(pictures_screenshots)
                .unwrap_or(local_fallback)
        })
        .as_path()
}

/// Generates a filename: `screenshot_YYYY-MM-DD_HH-MM-SS.png`
pub fn generate_screenshot_filename() -> String {
    let now = Local::now();
    now.format("screenshot_%Y-%m-%d_%H-%M-%S.png").to_string()
}

/// Copies `image` to the system clipboard.
///
/// `arboard` is tried first; if it cannot take the pixels, the image is
/// encoded as PNG and piped to `wl-copy`, which covers pure Wayland
/// compositors where `arboard` has no working backend.
pub fn copy_to_clipboard(image: &RgbaImage) -> Result<()> {
    let w = image.width() as usize;
    let h = image.height() as usize;

    // arboard borrows the pixels (encodes to PNG internally); a `to_vec()`
    // here would be a full-frame copy that every backend then ignores.
    let img_data = arboard::ImageData {
        width: w,
        height: h,
        bytes: std::borrow::Cow::Borrowed(image.as_raw()),
    };

    let clipboard = arboard::Clipboard::new();
    if let Ok(mut cb) = clipboard
        && cb.set_image(img_data).is_ok()
    {
        return Ok(());
    }

    let mut png_bytes: Vec<u8> = Vec::new();
    let mut cursor = std::io::Cursor::new(&mut png_bytes);
    image::codecs::png::PngEncoder::new(&mut cursor)
        .write_image(
            image.as_raw(),
            w as u32,
            h as u32,
            image::ExtendedColorType::Rgba8,
        )
        .context("Failed to encode clipboard buffer to PNG")?;

    let mut child = Command::new("wl-copy")
        .arg("--type")
        .arg("image/png")
        .stdin(Stdio::piped())
        .spawn()
        .context(
            "Both arboard and 'wl-copy' failed. \
             If on a pure Wayland compositor, ensure 'wl-clipboard' is installed",
        )?;

    if let Some(mut stdin) = child.stdin.take()
        && let Err(error) = stdin.write_all(&png_bytes)
    {
        drop(stdin);
        let _ = child.kill();
        let _ = child.wait();
        return Err(error).context("Failed to send PNG to 'wl-copy'");
    }

    let wl_status = child.wait()?;
    if !wl_status.success() {
        return Err(anyhow!("wl-copy exited with an error status code"));
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::get_screenshot_directory;

    #[test]
    fn screenshot_directory_is_cached_for_the_process_lifetime() {
        let first = get_screenshot_directory();
        let second = get_screenshot_directory();
        assert!(
            std::ptr::eq(first, second),
            "the OnceLock must hand back the same address every call"
        );
    }
}
