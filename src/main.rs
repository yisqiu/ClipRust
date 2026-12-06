#![windows_subsystem = "windows"]

mod instance;
mod theme;
mod ui;

fn main() {
    if let Err(error) = run() {
        instance::show_error(&error.to_string());
    }
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let Some(_instance) = instance::Instance::acquire()? else {
        return Ok(());
    };

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/cliprust.png"))?;
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([480.0, 560.0])
            .with_min_inner_size([320.0, 300.0])
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native(
        instance::TITLE,
        options,
        Box::new(|cc| {
            theme::apply(&cc.egui_ctx);
            Ok(Box::new(ui::MainView))
        }),
    )?;
    Ok(())
}
