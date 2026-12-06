use crate::config::Theme;
use eframe::egui::{Color32, Context, FontData, FontDefinitions, FontFamily, Stroke, Visuals};
use std::{env, fs, path::PathBuf};

pub const ACCENT: Color32 = Color32::from_rgb(217, 145, 63);

pub struct Palette {
    pub surface: Color32,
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
                border: Color32::from_rgb(38, 38, 42),
                hover: Color32::from_rgb(28, 29, 32),
                selected: Color32::from_rgb(38, 38, 42),
                ink: Color32::from_gray(230),
                muted: Color32::from_rgb(156, 159, 168),
            }
        } else {
            Self {
                surface: Color32::from_gray(248),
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
    FontFamily::Name("win-icons".into())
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

pub fn install_fonts(ctx: &Context) {
    let mut defs = FontDefinitions::default();
    let root = env::var_os("WINDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("Fonts");
    for (key, file, family, first) in [
        ("yahei", "msyh.ttc", FontFamily::Proportional, true),
        ("emoji", "seguiemj.ttf", FontFamily::Proportional, false),
        ("win-icons", "segmdl2.ttf", icons(), true),
    ] {
        if let Ok(bytes) = fs::read(root.join(file)) {
            defs.font_data
                .insert(key.into(), FontData::from_owned(bytes).into());
            let fonts = defs.families.entry(family).or_default();
            if first {
                fonts.insert(0, key.into());
            } else {
                fonts.push(key.into());
            }
        }
    }
    defs.families.entry(icons()).or_default();
    ctx.set_fonts(defs);
}
