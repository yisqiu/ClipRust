use crate::config::Theme;
use eframe::egui::{Color32, Context, FontData, FontDefinitions, FontFamily, Stroke, Visuals};
use memmap2::{Mmap, MmapOptions};
use std::{
    env,
    fs::{File, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::OnceLock,
};
use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

pub const ACCENT: Color32 = Color32::from_rgb(217, 145, 63);

pub struct Palette {
    pub surface: Color32,
    pub chrome: Color32,
    pub border: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub ink: Color32,
    pub muted: Color32,
}

impl Palette {
    pub fn new(theme: Theme) -> Self {
        if theme == Theme::Dark {
            Self {
                surface: Color32::from_rgb(17, 17, 19),
                chrome: Color32::from_rgb(22, 23, 26),
                border: Color32::from_rgb(38, 38, 42),
                hover: Color32::from_rgb(28, 29, 32),
                selected: Color32::from_rgb(38, 38, 42),
                ink: Color32::from_gray(230),
                muted: Color32::from_rgb(156, 159, 168),
            }
        } else {
            Self {
                surface: Color32::from_gray(248),
                chrome: Color32::from_gray(240),
                border: Color32::from_gray(215),
                hover: Color32::from_gray(235),
                selected: Color32::from_gray(227),
                ink: Color32::from_gray(29),
                muted: Color32::from_gray(82),
            }
        }
    }
}

pub fn icons() -> FontFamily {
    static ICONS: OnceLock<FontFamily> = OnceLock::new();
    ICONS
        .get_or_init(|| FontFamily::Name("win-icons".into()))
        .clone()
}

pub fn apply(ctx: &Context, theme: Theme) {
    let mut visuals = match theme {
        Theme::Dark => Visuals::dark(),
        Theme::Light => Visuals::light(),
    };
    let colors = Palette::new(theme);
    visuals.panel_fill = colors.surface;
    visuals.window_stroke = Stroke::new(1.0_f32, colors.border);
    visuals.override_text_color = Some(colors.ink);
    visuals.selection.bg_fill = colors.selected;
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    ctx.set_visuals(visuals);
}

const MAX_FONT_BYTES: u64 = 64 * 1024 * 1024;
const SYSTEM_FONTS: [&str; 3] = ["msyh.ttc", "seguiemj.ttf", "segmdl2.ttf"];

struct FontMapping {
    bytes: Mmap,
    // Keep other processes from opening this file for write or delete while
    // egui holds borrowed bytes. The mappings live as long as the process.
    _file: File,
}

impl FontMapping {
    fn open(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(path)?;
        let len = file.metadata()?.len();
        if !(1..=MAX_FONT_BYTES).contains(&len) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "system font length out of bounds",
            ));
        }
        // SAFETY: the read-only file handle denies writes and replacement for
        // the lifetime of the mapping, and the map is bounded by its length.
        let bytes = unsafe { MmapOptions::new().len(len as usize).map(&file)? };
        Ok(Self { bytes, _file: file })
    }
}

static MAPPED_FONTS: OnceLock<[Option<FontMapping>; 3]> = OnceLock::new();

fn system_fonts() -> &'static [Option<FontMapping>; 3] {
    MAPPED_FONTS.get_or_init(|| {
        let root = env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
            .join("Fonts");
        SYSTEM_FONTS.map(|file| match FontMapping::open(&root.join(file)) {
            Ok(font) => Some(font),
            Err(error) => {
                tracing::warn!(font = file, %error, "using built-in font fallback");
                None
            }
        })
    })
}

fn font_definitions(mappings: &'static [Option<FontMapping>; 3]) -> FontDefinitions {
    let mut defs = FontDefinitions::default();
    let icon_fallback = defs.families[&FontFamily::Proportional].clone();
    defs.families.insert(icons(), icon_fallback);
    for (mapping, (key, family, first)) in mappings.iter().zip([
        ("yahei", FontFamily::Proportional, true),
        ("emoji", FontFamily::Proportional, false),
        ("win-icons", icons(), true),
    ]) {
        if let Some(font) = mapping {
            defs.font_data
                .insert(key.into(), FontData::from_static(&font.bytes).into());
            let family_fonts = defs.families.entry(family).or_default();
            if first {
                family_fonts.insert(0, key.into());
            } else {
                family_fonts.push(key.into());
            }
        }
    }
    defs
}

pub fn install_fonts(ctx: &Context) {
    ctx.set_fonts(font_definitions(system_fonts()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{FontId, RawInput};
    use std::{borrow::Cow, mem::size_of};
    use windows_sys::Win32::System::Memory::{MEM_MAPPED, MEMORY_BASIC_INFORMATION, VirtualQuery};

    #[test]
    fn system_fonts_remain_file_mapped_and_render_required_glyphs() {
        let fonts = system_fonts();
        let defs = font_definitions(fonts);
        for (key, font) in ["yahei", "emoji", "win-icons"].into_iter().zip(fonts) {
            let Some(font) = font else { continue };
            let Cow::Borrowed(bytes) = defs.font_data[key].font else {
                panic!("font copied to heap")
            };
            assert_eq!(bytes.as_ptr(), font.bytes.as_ptr());
            let mut info = MEMORY_BASIC_INFORMATION::default();
            let result = unsafe {
                VirtualQuery(
                    bytes.as_ptr().cast(),
                    &mut info,
                    size_of::<MEMORY_BASIC_INFORMATION>(),
                )
            };
            assert_ne!(result, 0);
            assert_eq!(info.Type, MEM_MAPPED);
        }
        let ctx = Context::default();
        ctx.set_fonts(defs);
        let _ = ctx.run(RawInput::default(), |ctx| {
            ctx.fonts_mut(|font| {
                let text = FontId::proportional(14.0);
                assert!(font.has_glyphs(&text, "ClipRust"));
                if fonts[0].is_some() {
                    assert!(font.has_glyphs(&text, "中文剪贴板"));
                }
                if fonts[1].is_some() {
                    assert!(font.has_glyphs(&text, "😀🧪"));
                }
                if fonts[2].is_some() {
                    assert!(
                        font.has_glyphs(&FontId::new(16.0, icons()), "\u{e713}\u{e718}\u{e735}")
                    );
                }
            });
        });
    }

    #[test]
    fn missing_system_fonts_keep_builtin_family_fallbacks() {
        let defs = font_definitions(&[None, None, None]);
        assert_eq!(
            defs.families[&icons()],
            defs.families[&FontFamily::Proportional]
        );
        assert!(!defs.families[&FontFamily::Proportional].is_empty());
        assert!(!defs.families[&FontFamily::Monospace].is_empty());
    }
}
