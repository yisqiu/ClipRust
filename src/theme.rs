use crate::config::Theme;
use eframe::egui::{Color32, Context, Stroke, Visuals};

pub fn apply(ctx: &Context, theme: Theme) {
    let mut visuals = match theme {
        Theme::Dark => Visuals::dark(),
        Theme::Light => Visuals::light(),
    };
    if theme == Theme::Dark {
        visuals.panel_fill = Color32::from_rgb(17, 17, 19);
        visuals.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(38, 38, 42));
    }
    ctx.set_visuals(visuals);
}
