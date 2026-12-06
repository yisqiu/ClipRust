#![windows_subsystem = "windows"]

mod config;
pub mod db;
mod diagnostics;
mod hotkey;
mod instance;
mod monitor;
mod paste;
mod placement;
mod runtime;
mod system_settings;
mod theme;
mod tray;
mod ui;

fn main() {
    match run() {
        Ok(()) => diagnostics::finish("exit_normal"),
        Err(error) => {
            tracing::error!(%error, "application stopped with an error");
            diagnostics::finish("exit_error");
            instance::show_error(&error.to_string());
        }
    }
}

fn run() -> config::Result<()> {
    let Some(_instance) = instance::Instance::acquire()? else {
        return Ok(());
    };
    let target = paste::previous_window();
    let mut store = config::Store::system()?;
    store.initialize_log()?;
    let (config, recovered, database) = initialize_data(&mut store)?;
    let cleanup = db::CleanupWorker::start(
        config.storage_dir.clone(),
        config.retention_days,
        config.max_items,
    )?;
    if recovered {
        instance::show_warning(
            "配置文件已损坏。原文件已备份为 config.toml.bak，本次使用默认设置。\nConfiguration restored from defaults. The original was saved as config.toml.bak.",
        );
    }

    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/cliprust.png"))?;
    let mut viewport = eframe::egui::ViewportBuilder::default()
        .with_inner_size([config.window.width, config.window.height])
        .with_min_inner_size([320.0, 300.0])
        .with_active(false)
        .with_icon(icon)
        .with_decorations(config.show_title_bar)
        .with_resizable(true);
    if let (Some(x), Some(y)) = (config.window.x, config.window.y) {
        viewport = viewport.with_position([x, y]);
    }
    tracing::info!(
        theme = ?config.theme,
        window = ?config.window,
        retention_days = config.retention_days,
        max_items = config.max_items,
        "configuration loaded"
    );
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };
    eframe::run_native(
        instance::TITLE,
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx, config.theme);
            theme::install_fonts(&cc.egui_ctx);
            let monitor = monitor::Monitor::start(&config, cc.egui_ctx.clone())
                .map_err(|error| std::io::Error::other(error.to_string()))?;
            let mut view = ui::MainView::new(store, config, monitor, database, target);
            view.attach_system(&cc.egui_ctx, cleanup)?;
            diagnostics::event("ui_ready");
            Ok(Box::new(view))
        }),
    )?;
    Ok(())
}

fn initialize_data(
    store: &mut config::Store,
) -> config::Result<(config::Config, bool, db::Database)> {
    let (config, recovered) = store.load()?;
    let mut database = db::Database::open(&config.storage_dir)?;
    let removed = database.cleanup(config.retention_days, config.max_items)?;
    tracing::info!(removed, "startup cleanup finished");
    Ok((config, recovered, database))
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn clean_start_creates_configuration_and_empty_sqlite() {
        let temp = tempfile::tempdir().unwrap();
        let roaming = temp.path().join("roaming").join("ClipRust");
        let local = temp.path().join("local").join("ClipRust");
        assert!(!roaming.exists());
        assert!(!local.exists());
        let mut store = config::Store::new(roaming.clone(), local.clone());
        let (config, recovered, database) = initialize_data(&mut store).unwrap();
        assert!(!recovered);
        assert_eq!(config, config::Config::defaults(local.clone()));
        let path = roaming.join("config.toml");
        let persisted: config::Config =
            toml::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        assert_eq!(persisted, config);
        assert!(local.join(config::DATABASE).is_file());
        assert!(database.search("", db::Filter::All).unwrap().is_empty());
        drop(database);
        let (reopened, recovered, database) = initialize_data(&mut store).unwrap();
        assert!(!recovered);
        assert_eq!(reopened, config);
        assert!(database.search("", db::Filter::All).unwrap().is_empty());
    }
}
