#![windows_subsystem = "windows"]

mod admin;
mod config;
pub mod db;
mod diagnostics;
pub mod history;
mod hotkey;
mod instance;
mod monitor;
mod paste;
mod placement;
mod runtime;
mod search;
mod system_settings;
mod theme;
mod tray;
mod ui;

#[cfg(not(any(feature = "renderer-wgpu", feature = "renderer-glow")))]
compile_error!("Enable renderer-glow or renderer-wgpu.");

fn renderer() -> eframe::Renderer {
    #[cfg(feature = "renderer-glow")]
    {
        eframe::Renderer::Glow
    }
    #[cfg(all(feature = "renderer-wgpu", not(feature = "renderer-glow")))]
    {
        eframe::Renderer::Wgpu
    }
}

fn log_renderer(cc: &eframe::CreationContext<'_>) {
    let accesskit = cfg!(feature = "accesskit");
    #[cfg(feature = "renderer-glow")]
    if let Some(gl) = &cc.gl {
        use eframe::glow::HasContext;
        // eframe has made the OpenGL context current for this callback.
        let (driver, device) = unsafe {
            (
                gl.get_parameter_string(eframe::glow::VERSION),
                gl.get_parameter_string(eframe::glow::RENDERER),
            )
        };
        tracing::info!(backend = "OpenGL", %driver, %device, accesskit, "renderer ready");
    }
    #[cfg(feature = "renderer-wgpu")]
    if let Some(state) = &cc.wgpu_render_state {
        let info = state.adapter.get_info();
        tracing::info!(backend = ?info.backend, device = %info.name, accesskit, "renderer ready");
    }
}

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
    admin::accept()?;
    let Some(_instance) = instance::Instance::acquire()? else {
        return Ok(());
    };
    let target = paste::previous_window();
    let mut store = config::Store::system()?;
    store.initialize_log()?;
    diagnostics::event(if paste::is_admin() {
        "runtime_mode=admin"
    } else {
        "runtime_mode=standard"
    });
    let (config, recovered, database) = initialize_data(&mut store)?;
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
        renderer: renderer(),
        ..Default::default()
    };
    eframe::run_native(
        instance::TITLE,
        options,
        Box::new(move |cc| {
            log_renderer(cc);
            theme::apply(&cc.egui_ctx, config.theme);
            theme::install_fonts(&cc.egui_ctx);
            let mut view = ui::MainView::new(store, config, database, target)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
            view.attach_system(&cc.egui_ctx)
                .map_err(|e| std::io::Error::other(e.to_string()))?;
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
    let database = db::Database::open(&config.storage_dir)?;
    Ok((config, recovered, database))
}

#[cfg(test)]
mod startup_tests {
    use super::*;

    #[test]
    fn initializing_database_does_not_run_retention_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let data = temp.path().join("db");
        let db = db::Database::open(&data).unwrap();
        let id = db.capture("expired startup fixture", "").unwrap();
        let raw = rusqlite::Connection::open(data.join(config::DATABASE)).unwrap();
        raw.execute("UPDATE clips SET last_used_at=0 WHERE id=?1", [id])
            .unwrap();
        let mut store = config::Store::new(temp.path().join("conf"), data);
        let (_, _, initialized) = initialize_data(&mut store).unwrap();
        assert!(initialized.content(id).unwrap().is_some());
    }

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
