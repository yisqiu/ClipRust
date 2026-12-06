use eframe::egui::{CentralPanel, Context};

pub struct MainView;

impl eframe::App for MainView {
    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        CentralPanel::default().show(ctx, |_| {});
    }
}
