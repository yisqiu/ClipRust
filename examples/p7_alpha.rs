//! P7 visual probe; not included in the ClipRust EXE.
#![windows_subsystem = "windows"]

use eframe::egui::{Color32, Context, Stroke, StrokeKind, ViewportBuilder};

struct Probe;

impl eframe::App for Probe {
    fn clear_color(&self, _: &eframe::egui::Visuals) -> [f32; 4] {
        [0.0; 4]
    }

    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        // Leave the perimeter unpainted so the real desktop underneath can
        // prove whether transparent composition works in this backend.
        let rect = ctx.content_rect().shrink(16.0);
        let painter = ctx.layer_painter(eframe::egui::LayerId::background());
        painter.rect_filled(rect, 9, Color32::from_rgb(17, 17, 19));
        painter.rect_stroke(
            rect,
            9,
            Stroke::new(1.0_f32, Color32::from_rgb(217, 145, 63)),
            StrokeKind::Inside,
        );
    }
}

fn main() -> eframe::Result {
    #[cfg(feature = "renderer-glow")]
    let renderer = eframe::Renderer::Glow;
    #[cfg(all(feature = "renderer-wgpu", not(feature = "renderer-glow")))]
    let renderer = eframe::Renderer::Wgpu;
    eframe::run_native(
        "ClipRust P7 Alpha Probe",
        eframe::NativeOptions {
            viewport: ViewportBuilder::default()
                .with_inner_size([180.0, 100.0])
                .with_decorations(false)
                .with_transparent(true)
                .with_always_on_top()
                .with_active(false),
            renderer,
            ..Default::default()
        },
        Box::new(|_| Ok(Box::new(Probe))),
    )
}
