use eframe::egui::{Color32, Context, Stroke, Visuals};

pub fn apply(ctx: &Context) {
    let mut visuals = Visuals::dark();
    visuals.panel_fill = Color32::from_rgb(17, 17, 19);
    visuals.window_stroke = Stroke::new(1.0_f32, Color32::from_rgb(38, 38, 42));
    ctx.set_visuals(visuals);
}
