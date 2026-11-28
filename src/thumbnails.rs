//! Mod thumbnails: the descriptor's `picture` (usually `thumbnail.png`),
//! shown beside each mod in the load order and in the details pane.
//! Workshop previews the GTK version downloaded are reused from the cache;
//! missing ones stay a placeholder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use drukhal_core::mods::{Mod, archive};
use iced::widget::{container, image as image_widget, space};
use iced::{ContentFit, Element};

use crate::palette::Palette;
use crate::style::surface;

/// The largest side a decoded thumbnail is kept at, enough for the details
/// pane on a high-density screen.
const STORED: u32 = 160;

/// Decoded thumbnails by file, so rebuilding the list doesn't read them
/// again. `None`: missing or unreadable.
#[derive(Default)]
pub struct Cache {
    loaded: HashMap<PathBuf, Option<image_widget::Handle>>,
    /// Each mod's thumbnail file, by mod id, so rebuilding the list doesn't
    /// look for it again. `None`: it has none of its own.
    paths: HashMap<String, Option<PathBuf>>,
}

impl Cache {
    /// A thumbnail for the mod, `size` pixels square, or a placeholder.
    pub fn widget<'a, M: 'a>(&mut self, m: &Mod, size: u16, p: &'a Palette) -> Element<'a, M> {
        match self.handle(m) {
            Some(handle) => image_widget(handle).width(size as f32).height(size as f32).content_fit(ContentFit::Cover).border_radius(6).into(),
            None => container(space()).width(size as f32).height(size as f32).style(move |_| surface(p.container_high, p.muted, 6.0)).into(),
        }
    }

    /// The mod's thumbnail, decoded, if it has one.
    fn handle(&mut self, m: &Mod) -> Option<image_widget::Handle> {
        let path = match self.path(m) {
            Some(path) => path,
            None => preview(&m.descriptor.remote_file_id)?,
        };
        if let Some(known) = self.loaded.get(&path) {
            return known.clone();
        }
        let decoded = load(&path);
        self.loaded.insert(path, decoded.clone());
        decoded
    }

    /// Where a mod's thumbnail file is: the picture its descriptor names, or
    /// else `thumbnail.png`, which Steam and the launcher show when it names
    /// none. Zipped mods use their unpacked copy.
    fn path(&mut self, m: &Mod) -> Option<PathBuf> {
        if let Some(known) = self.paths.get(&m.id) {
            return known.clone();
        }
        let found = picture_path(m);
        // A zip not unpacked yet may still have one: only remember once it is.
        if m.content.as_deref().is_none_or(|c| archive::cached(c).is_some()) {
            self.paths.insert(m.id.clone(), found.clone());
        }
        found
    }
}

/// Where the GTK version kept downloaded Workshop previews.
fn previews_dir() -> PathBuf {
    drukhal_core::platform::cache_dir().join("previews")
}

fn preview(id: &Option<u64>) -> Option<PathBuf> {
    let path = previews_dir().join(id.as_ref()?.to_string());
    path.is_file().then_some(path)
}

fn picture_path(m: &Mod) -> Option<PathBuf> {
    let dir = archive::cached(m.content.as_deref()?)?;
    // A descriptor is untrusted input: `../…` and absolute paths mustn't
    // reach pictures outside the mod.
    let named = m.descriptor.picture.as_deref().map(str::trim).filter(|p| !p.is_empty() && drukhal_core::paradox::error_log::is_inside(p));
    named.into_iter().chain(["thumbnail.png", "thumbnail.jpg", "thumbnail.jpeg"]).find_map(|name| find(&dir, name))
}

/// `name` in `dir`, ignoring case: mods made on Windows often name a
/// `Thumbnail.png` as `thumbnail.png`.
fn find(dir: &Path, name: &str) -> Option<PathBuf> {
    let exact = dir.join(name);
    if exact.is_file() {
        return Some(exact);
    }
    let wanted = Path::new(name);
    let folder = dir.join(wanted.parent().unwrap_or(Path::new("")));
    let file = wanted.file_name()?;
    std::fs::read_dir(folder).ok()?.flatten().find(|e| e.file_name().eq_ignore_ascii_case(file) && e.path().is_file()).map(|e| e.path())
}

/// Reads the image as a square of [`STORED`] pixels, cropped from the centre
/// like a cover photo.
fn load(path: &Path) -> Option<image_widget::Handle> {
    let img = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    let (w, h) = (img.width(), img.height());
    let side = w.min(h);
    if side == 0 {
        return None;
    }
    let square = img.crop_imm((w - side) / 2, (h - side) / 2, side, side).thumbnail(STORED, STORED).to_rgba8();
    let (w, h) = square.dimensions();
    Some(image_widget::Handle::from_rgba(w, h, square.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_thumbnails_the_descriptor_doesnt_name() {
        let dir = std::env::temp_dir().join(format!("drukhal-thumb-find-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("gfx")).unwrap();
        std::fs::write(dir.join("Thumbnail.PNG"), b"").unwrap();
        std::fs::write(dir.join("gfx/Cover.png"), b"").unwrap();
        let found = |name: &str, expected: &str| find(&dir, name).is_some_and(|p| p.to_string_lossy().eq_ignore_ascii_case(&dir.join(expected).to_string_lossy()));
        assert!(found("thumbnail.png", "Thumbnail.PNG"), "ignores case");
        assert!(found("gfx/cover.png", "gfx/Cover.png"));
        assert_eq!(find(&dir, "missing.png"), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn crops_to_a_centred_square() {
        let path = std::env::temp_dir().join(format!("drukhal-thumb-{}.png", std::process::id()));
        let mut img: image::RgbaImage = image::ImageBuffer::new(300, 120);
        for (x, _, pixel) in img.enumerate_pixels_mut() {
            let (r, g, b) = if x < 100 { (230, 80, 40) } else if x < 200 { (250, 250, 250) } else { (40, 160, 60) };
            *pixel = image::Rgba([r, g, b, 255]);
        }
        img.save(&path).unwrap();
        let handle = load(&path).unwrap();
        assert!(matches!(handle, image_widget::Handle::Rgba { .. }));
        assert!(load(&path.with_extension("missing.png")).is_none());
        std::fs::remove_file(path).unwrap();
    }
}
