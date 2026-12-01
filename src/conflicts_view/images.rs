//! The copies of an overridden image file, read for a side-by-side preview.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};

use iced::widget::image::Handle;

/// Copies bigger than this aren't previewed.
const MAX_BYTES: usize = 64 << 20;
/// The longest side a preview keeps; bigger textures are scaled down so a
/// few of them don't fill the memory.
const PREVIEW_SIDE: u32 = 1024;

/// Whether `path` is an image the conflict view previews instead of
/// comparing as text.
pub fn is_image(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".dds", ".png", ".jpg", ".jpeg", ".tga", ".bmp"].iter().any(|ext| lower.ends_with(ext))
}

/// A decoded image copy.
#[derive(Debug, Clone)]
pub struct Picture {
    pub handle: Handle,
    /// The size of the image itself, not of its preview.
    pub width: u32,
    pub height: u32,
    /// The file's size.
    pub bytes: usize,
    /// Tells identical copies apart without keeping every file.
    digest: u64,
}

/// One copy of the file.
#[derive(Debug, Clone)]
pub struct ImageCopy {
    pub label: String,
    /// The mod's scanned position; `None` for the base game.
    pub position: Option<usize>,
    /// The picture, or why it can't be shown.
    pub picture: Result<Picture, String>,
}

/// Every copy of one file, the base game's first, then the mods' in load order.
#[derive(Debug, Clone, Default)]
pub struct Copies {
    pub path: String,
    pub copies: Vec<ImageCopy>,
}

impl Copies {
    /// How many copies decoded.
    pub fn readable(&self) -> usize {
        self.copies.iter().filter(|copy| copy.picture.is_ok()).count()
    }

    /// Whether two copies are the same file.
    pub fn identical(&self, a: usize, b: usize) -> bool {
        match (self.copies.get(a).map(|c| &c.picture), self.copies.get(b).map(|c| &c.picture)) {
            (Some(Ok(a)), Some(Ok(b))) => a.digest == b.digest && a.bytes == b.bytes,
            _ => false,
        }
    }
}

/// A file size for a caption.
pub fn size_label(bytes: usize) -> String {
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KIB {
        format!("{bytes} B")
    } else if b < KIB * KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{:.1} MiB", b / (KIB * KIB))
    }
}

/// Reads `path` from the base game and from each mod's folder. Blocking.
pub fn load(path: &str, game_dir: Option<&Path>, mods: Vec<(String, usize, Option<PathBuf>)>) -> Copies {
    let mut copies = Vec::new();
    if let Some(dir) = game_dir.filter(|dir| dir.join(path).is_file()) {
        copies.push(ImageCopy {
            label: t!("Base Game"),
            position: None,
            picture: read(&dir.join(path)),
        });
    }
    for (label, position, root) in mods {
        let picture = root.map_or_else(|| Err(t!("The mod's files weren't found")), |root| read(&root.join(path)));
        copies.push(ImageCopy {
            label,
            position: Some(position),
            picture,
        });
    }
    Copies { path: path.to_owned(), copies }
}

fn read(file: &Path) -> Result<Picture, String> {
    let unread = |_| t!("Could not read this copy");
    if std::fs::metadata(file).map_err(unread)?.len() > MAX_BYTES as u64 {
        return Err(t!("Too big to show"));
    }
    let bytes = std::fs::read(file).map_err(unread)?;
    if bytes.len() > MAX_BYTES {
        return Err(t!("Too big to show"));
    }
    let (width, height, rgba) = decode(&bytes, file)?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let preview = scaled(width, height, rgba)?;
    Ok(Picture {
        handle: Handle::from_rgba(preview.0, preview.1, preview.2),
        width,
        height,
        bytes: bytes.len(),
        digest: hasher.finish(),
    })
}

/// The pixels of an image file. The format comes from the file's extension
/// where it names one, since TGA has no signature to find it by.
fn decode(bytes: &[u8], file: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    if bytes.starts_with(b"DDS ") {
        let image = drukhal_core::dds::decode(bytes).map_err(str::to_owned)?;
        return Ok((image.width, image.height, image.rgba));
    }
    let unreadable = |_| t!("This image can't be read");
    let image = match image::ImageFormat::from_path(file) {
        Ok(format) => image::ImageReader::with_format(std::io::Cursor::new(bytes), format)
            .decode()
            .map_err(unreadable)?,
        Err(_) => image::load_from_memory(bytes).map_err(unreadable)?,
    }
    .to_rgba8();
    Ok((image.width(), image.height(), image.into_raw()))
}

/// The pixels, scaled to fit the preview if they are bigger.
fn scaled(width: u32, height: u32, rgba: Vec<u8>) -> Result<(u32, u32, Vec<u8>), String> {
    if width.max(height) <= PREVIEW_SIDE {
        return Ok((width, height, rgba));
    }
    let full = image::RgbaImage::from_raw(width, height, rgba).ok_or_else(|| t!("This image can't be read"))?;
    let small = image::DynamicImage::ImageRgba8(full).thumbnail(PREVIEW_SIDE, PREVIEW_SIDE).to_rgba8();
    Ok((small.width(), small.height(), small.into_raw()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(width: u32, height: u32, shade: u8) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba([shade, 0, 0, 255]))
            .write_to(&mut out, image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    fn mod_with(dir: &Path, name: &str, file: &[u8]) -> (String, usize, Option<PathBuf>) {
        let root = dir.join(name);
        std::fs::create_dir_all(root.join("gfx")).unwrap();
        std::fs::write(root.join("gfx/icon.png"), file).unwrap();
        (name.to_owned(), 0, Some(root))
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("drukhal-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_image_kinds_the_game_ships_are_previewed() {
        assert!(is_image("gfx/interface/icons/a.DDS"));
        assert!(is_image("gfx/flag.tga"));
        assert!(is_image("gfx/loading.png"));
        assert!(!is_image("common/buildings/a.txt"));
        assert!(!is_image("sound/bang.wav"));
    }

    #[test]
    fn copies_load_with_their_size_and_say_when_two_are_the_same_file() {
        let dir = scratch("image-copies");
        let mods = vec![
            mod_with(&dir, "first", &png(4, 2, 10)),
            mod_with(&dir, "second", &png(4, 2, 10)),
            mod_with(&dir, "third", &png(4, 2, 200)),
        ];

        let loaded = load("gfx/icon.png", None, mods);

        assert_eq!(loaded.copies.len(), 3);
        let first = loaded.copies[0].picture.as_ref().unwrap();
        assert_eq!((first.width, first.height), (4, 2));
        assert!(loaded.identical(0, 1));
        assert!(!loaded.identical(0, 2));
    }

    #[test]
    fn a_copy_that_is_not_an_image_says_so_and_the_others_still_load() {
        let dir = scratch("image-broken");
        let mods = vec![
            mod_with(&dir, "good", &png(2, 2, 1)),
            mod_with(&dir, "bad", b"not an image"),
            ("gone".to_owned(), 2, None),
        ];

        let loaded = load("gfx/icon.png", None, mods);

        assert_eq!(loaded.readable(), 1);
        assert!(loaded.copies[0].picture.is_ok());
        assert!(loaded.copies[1].picture.is_err());
        assert!(loaded.copies[2].picture.is_err());
    }

    #[test]
    fn a_big_texture_previews_scaled_down_but_reports_its_real_size() {
        let dir = scratch("image-big");
        let mods = vec![mod_with(&dir, "big", &png(2048, 512, 5))];

        let loaded = load("gfx/icon.png", None, mods);

        let picture = loaded.copies[0].picture.as_ref().unwrap();
        assert_eq!((picture.width, picture.height), (2048, 512));
        let (w, h, _) = scaled(2048, 512, vec![0; 2048 * 512 * 4]).unwrap();
        assert_eq!((w, h), (1024, 256));
        assert!(
            scaled(2048, 512, vec![0; 16]).is_err(),
            "pixels that don't fit the size are an error, not a blank preview"
        );
    }

    #[test]
    fn a_tga_decodes_though_it_has_no_signature_to_find_it_by() {
        let dir = scratch("image-tga");
        std::fs::create_dir_all(dir.join("mod/gfx")).unwrap();
        let mut tga = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(6, 3, image::Rgba([1, 2, 3, 255]))
            .write_to(&mut tga, image::ImageFormat::Tga)
            .unwrap();
        std::fs::write(dir.join("mod/gfx/flag.tga"), tga.get_ref()).unwrap();

        let loaded = load("gfx/flag.tga", None, vec![("mod".to_owned(), 0, Some(dir.join("mod")))]);

        let picture = loaded.copies[0].picture.as_ref().unwrap();
        assert_eq!((picture.width, picture.height), (6, 3));
    }
}
