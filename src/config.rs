use rusqlite::{Connection, OpenFlags, backup::Backup};
use serde::{Deserialize, Serialize};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};
use tracing_subscriber::{Layer, filter::Targets, layer::SubscriberExt, util::SubscriberInitExt};

pub const DATABASE: &str = "clipboard.sqlite3";
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Config {
    pub storage_dir: PathBuf,
    pub listen_enabled: bool,
    pub retention_days: i64,
    pub max_items: i64,
    pub max_text_kb: i64,
    pub ignore_blank: bool,
    pub autostart: bool,
    pub auto_paste: bool,
    pub hotkey: String,
    pub plain_paste_hotkey: String,
    pub theme: Theme,
    pub language: Language,
    pub hide_on_blur: bool,
    pub show_title_bar: bool,
    pub window: Window,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Language {
    #[default]
    #[serde(rename = "zh-CN")]
    Chinese,
    #[serde(rename = "en")]
    English,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Window {
    pub width: f32,
    pub height: f32,
    pub x: Option<f32>,
    pub y: Option<f32>,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            width: 520.0,
            height: 560.0,
            x: None,
            y: None,
        }
    }
}

impl Config {
    pub fn defaults(storage_dir: PathBuf) -> Self {
        Self {
            storage_dir,
            listen_enabled: true,
            retention_days: 30,
            max_items: 5000,
            max_text_kb: 1024,
            ignore_blank: true,
            autostart: false,
            auto_paste: true,
            hotkey: "Ctrl+Shift+X".into(),
            plain_paste_hotkey: "Ctrl+Shift+V".into(),
            theme: Theme::Dark,
            language: Language::Chinese,
            hide_on_blur: true,
            show_title_bar: false,
            window: Window::default(),
        }
    }

    fn parse(source: &str, default_dir: &Path) -> Result<(Self, bool)> {
        // Seed serde's input with dynamic defaults (LOCALAPPDATA is provided by the store).
        let mut base = toml::Value::try_from(Self::defaults(default_dir.to_path_buf()))?;
        let supplied: toml::Table = toml::from_str(source)?;
        for (field, value) in supplied {
            base.as_table_mut()
                .expect("config serializes as a table")
                .insert(field, value);
        }
        let mut config: Self = base.try_into()?;
        let warnings = config.normalize(default_dir);
        for warning in &warnings {
            tracing::warn!(%warning, "configuration value corrected");
        }
        Ok((config, !warnings.is_empty()))
    }

    fn normalize(&mut self, default_dir: &Path) -> Vec<String> {
        let mut warnings = Vec::new();
        macro_rules! clamp {
            ($field:ident, $min:expr, $max:expr) => {
                let old = self.$field;
                self.$field = old.clamp($min, $max);
                if old != self.$field {
                    warnings.push(format!("{}: {old} -> {}", stringify!($field), self.$field));
                }
            };
        }
        // Zero is an explicit opt-out; invalid negative values still clamp to one.
        if self.retention_days != 0 {
            clamp!(retention_days, 1, 3650);
        }
        clamp!(max_items, 100, 100_000);
        clamp!(max_text_kb, 1, 10_240);
        if !self.storage_dir.is_absolute() {
            self.storage_dir = default_dir.to_path_buf();
            warnings.push("storage_dir was not absolute; restored default".into());
        }
        if crate::hotkey::Shortcut::parse(&self.hotkey).is_none() {
            self.hotkey = "Ctrl+Shift+X".into();
            warnings.push("hotkey was invalid; restored Ctrl+Shift+X".into());
        }
        if crate::hotkey::Shortcut::parse(&self.plain_paste_hotkey).is_none() {
            self.plain_paste_hotkey = "Ctrl+Shift+V".into();
            warnings.push("plain_paste_hotkey was invalid; restored Ctrl+Shift+V".into());
        }
        if crate::hotkey::Shortcut::parse(&self.hotkey)
            == crate::hotkey::Shortcut::parse(&self.plain_paste_hotkey)
        {
            self.plain_paste_hotkey = if crate::hotkey::Shortcut::parse(&self.hotkey)
                == crate::hotkey::Shortcut::parse("Ctrl+Shift+V")
            {
                "Ctrl+Shift+X".into()
            } else {
                "Ctrl+Shift+V".into()
            };
            warnings.push("duplicate plain_paste_hotkey corrected".into());
        }
        let original = self.window;
        self.window.width = if original.width.is_finite() {
            original.width.clamp(320.0, 3840.0)
        } else {
            520.0
        };
        self.window.height = if original.height.is_finite() {
            original.height.clamp(300.0, 2160.0)
        } else {
            560.0
        };
        if !matches!((original.x, original.y), (Some(x), Some(y)) if x.is_finite() && y.is_finite() && x.abs() <= 32_768.0 && y.abs() <= 32_768.0)
        {
            self.window.x = None;
            self.window.y = None;
        }
        if self.window != original {
            warnings.push("window geometry corrected".into());
        }
        warnings
    }
}

pub struct Store {
    file: PathBuf,
    default_dir: PathBuf,
    current: Option<Config>,
}

impl Store {
    pub fn system() -> Result<Self> {
        let root = |name: &str| {
            env::var_os(name)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, format!("Missing {name} directory"))
                })
        };
        Ok(Self::new(
            root("APPDATA")?.join("ClipRust"),
            root("LOCALAPPDATA")?.join("ClipRust"),
        ))
    }

    pub(crate) fn new(directory: PathBuf, default_dir: PathBuf) -> Self {
        Self {
            file: directory.join("config.toml"),
            default_dir,
            current: None,
        }
    }

    pub fn defaults(&self) -> Config {
        Config::defaults(self.default_dir.clone())
    }

    pub fn initialize_log(&self) -> Result<()> {
        let dir = self.file.parent().expect("config has a parent");
        if let Err(error) = crate::diagnostics::initialize(dir) {
            eprintln!("Could not initialize lifecycle log: {error}");
        }
        fs::create_dir_all(dir)?;
        let writer = tracing_appender::rolling::daily(dir, "cliprust.log");
        let filter = Targets::new()
            .with_default(tracing::Level::WARN)
            .with_target("cliprust", tracing::Level::INFO);
        tracing_subscriber::registry()
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(writer)
                    .with_filter(filter),
            )
            .try_init()
            .map_err(io::Error::other)?;
        Ok(())
    }

    pub fn load(&mut self) -> Result<(Config, bool)> {
        let (config, rewrite, recovered) = match fs::read(&self.file) {
            Ok(bytes) => match std::str::from_utf8(&bytes)
                .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })
                .and_then(|source| Config::parse(source, &self.default_dir))
            {
                Ok((config, corrected)) => (config, corrected, false),
                Err(error) => {
                    atomic_write(&self.file.with_extension("toml.bak"), &bytes)?;
                    tracing::warn!(%error, "invalid config backed up as config.toml.bak");
                    (Config::defaults(self.default_dir.clone()), true, true)
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                (Config::defaults(self.default_dir.clone()), true, false)
            }
            Err(error) => return Err(error.into()),
        };
        if rewrite {
            self.save(config.clone())?;
        }
        self.current = Some(config.clone());
        Ok((config, recovered))
    }

    pub fn save(&mut self, next: Config) -> Result<()> {
        self.save_prepared(next, |_| Ok(()))
    }

    // Open and check a migrated history before committing the new configuration.
    pub fn save_prepared<T>(
        &mut self,
        mut next: Config,
        prepare: impl FnOnce(&Path) -> Result<T>,
    ) -> Result<T> {
        for warning in next.normalize(&self.default_dir) {
            tracing::warn!(%warning, "configuration value corrected");
        }
        let previous = self.current.as_ref();
        if let Some(previous) = previous.filter(|active| active.storage_dir != next.storage_dir) {
            migrate_database(&previous.storage_dir, &next.storage_dir)?;
        }
        let prepared = prepare(&next.storage_dir)?;
        let serialized = toml::to_string_pretty(&next)?;
        atomic_write(&self.file, serialized.as_bytes())?;
        self.current = Some(next);
        Ok(prepared)
    }
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().expect("path has a parent");
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    temp.write_all(bytes)?;
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

fn migrate_database(old_dir: &Path, new_dir: &Path) -> Result<()> {
    let source = old_dir.join(DATABASE);
    if !source.try_exists()? {
        return Ok(());
    }
    fs::create_dir_all(new_dir)?;
    if old_dir.canonicalize()? == new_dir.canonicalize()? {
        return Ok(());
    }
    let target = new_dir.join(DATABASE);
    if target.try_exists()? {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Destination already contains a ClipRust database",
        )
        .into());
    }
    // SQLite backup includes committed WAL pages and does not alter the old database.
    let temporary = tempfile::NamedTempFile::new_in(new_dir)?.into_temp_path();
    {
        let src = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        crate::db::configure_connection(&src)?;
        let mut dst = Connection::open(&temporary)?;
        crate::db::configure_connection(&dst)?;
        let backup = Backup::new(&src, &mut dst)?;
        if backup.step(-1)? != rusqlite::backup::StepResult::Done {
            return Err(
                io::Error::other("SQLite backup could not take a complete snapshot").into(),
            );
        }
        drop(backup);
        let integrity: String = dst.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        if integrity != "ok" {
            return Err(
                io::Error::other(format!("Database integrity check failed: {integrity}")).into(),
            );
        }
    }
    fs::OpenOptions::new()
        .write(true)
        .open(&temporary)?
        .sync_all()?;
    temporary.persist_noclobber(target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::new(dir.path().join("roaming"), dir.path().join("data"));
        (dir, store)
    }

    #[test]
    fn default_values_and_first_write() {
        let (_dir, mut store) = fixture();
        let (cfg, recovered) = store.load().unwrap();
        assert!(!recovered);
        assert_eq!(cfg.storage_dir, store.default_dir);
        assert!(cfg.listen_enabled && cfg.ignore_blank && cfg.auto_paste && cfg.hide_on_blur);
        assert!(!cfg.autostart && !cfg.show_title_bar);
        assert_eq!(
            (cfg.retention_days, cfg.max_items, cfg.max_text_kb),
            (30, 5000, 1024)
        );
        assert_eq!(cfg.hotkey, "Ctrl+Shift+X");
        assert_eq!(cfg.plain_paste_hotkey, "Ctrl+Shift+V");
        assert_eq!(
            (cfg.theme, cfg.language, cfg.window),
            (Theme::Dark, Language::Chinese, Window::default())
        );
        assert!(store.file.is_file());
    }

    #[test]
    fn reserved_and_duplicate_shortcuts_are_repaired() {
        let dir = Path::new("C:/data");
        let mut cfg = Config::defaults(dir.to_path_buf());
        cfg.hotkey = "ctrl+V".into();
        cfg.plain_paste_hotkey = "Shift+Ctrl+x".into();
        assert_eq!(cfg.normalize(dir).len(), 2);
        assert_eq!(cfg.hotkey, "Ctrl+Shift+X");
        assert_eq!(cfg.plain_paste_hotkey, "Ctrl+Shift+V");
        cfg.hotkey = "Shift+Ctrl+V".into();
        assert_eq!(cfg.normalize(dir).len(), 1);
        assert_eq!(cfg.plain_paste_hotkey, "Ctrl+Shift+X");
    }

    #[test]
    fn failed_preparation_does_not_switch_active_database() {
        let (dir, mut store) = fixture();
        let old = store.load().unwrap().0;
        let bytes = fs::read(&store.file).unwrap();
        let mut next = old.clone();
        next.storage_dir = dir.path().join("new");
        let result = store.save_prepared(next, |_| -> Result<()> {
            Err(io::Error::other("injected open failure").into())
        });
        assert!(result.is_err());
        assert_eq!(store.current.as_ref(), Some(&old));
        assert_eq!(fs::read(&store.file).unwrap(), bytes);
    }

    #[test]
    fn missing_fields_use_defaults() {
        let (_dir, mut store) = fixture();
        atomic_write(&store.file, b"theme = 'light'\n[window]\nwidth = 640").unwrap();
        let (cfg, recovered) = store.load().unwrap();
        assert!(!recovered);
        assert_eq!(cfg.theme, Theme::Light);
        assert_eq!(cfg.window.width, 640.0);
        assert_eq!(cfg.window.height, 560.0);
        assert_eq!(cfg.max_items, 5000);
        assert_eq!(cfg.storage_dir, store.default_dir);
    }

    #[test]
    fn zero_retention_loads_and_round_trips() {
        let (_dir, mut store) = fixture();
        atomic_write(&store.file, b"retention_days=0").unwrap();
        let (cfg, recovered) = store.load().unwrap();
        assert!(!recovered);
        assert_eq!(cfg.retention_days, 0);
        store.save(cfg).unwrap();
        assert_eq!(store.load().unwrap().0.retention_days, 0);
    }

    #[test]
    fn out_of_range_values_clamp_to_bounds() {
        let (_dir, mut store) = fixture();
        atomic_write(
            &store.file,
            b"retention_days=-1\nmax_items=200000\nmax_text_kb=20480\n[window]\nheight=90",
        )
        .unwrap();
        let (cfg, recovered) = store.load().unwrap();
        assert!(!recovered);
        assert_eq!(
            (
                cfg.retention_days,
                cfg.max_items,
                cfg.max_text_kb,
                cfg.window.height
            ),
            (1, 100000, 10240, 300.0)
        );
        let written: Config = toml::from_str(&fs::read_to_string(&store.file).unwrap()).unwrap();
        assert_eq!(written, cfg);
    }

    #[test]
    fn corrupt_file_backed_up_and_only_reported_once() {
        let (_dir, mut store) = fixture();
        let malformed = b"theme = [stray\n\xff";
        atomic_write(&store.file, malformed).unwrap();
        let (cfg, recovered) = store.load().unwrap();
        assert!(recovered);
        assert_eq!(cfg.theme, Theme::Dark);
        assert_eq!(
            fs::read(store.file.with_extension("toml.bak")).unwrap(),
            malformed
        );
        assert!(!store.load().unwrap().1);
    }

    #[test]
    fn storage_move_copies_wal_and_keeps_source() {
        let (dir, mut store) = fixture();
        let (mut cfg, _) = store.load().unwrap();
        fs::create_dir_all(&cfg.storage_dir).unwrap();
        let source = cfg.storage_dir.join(DATABASE);
        let db = Connection::open(&source).unwrap();
        db.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE marker(v TEXT); INSERT INTO marker VALUES ('saved');").unwrap();
        cfg.storage_dir = dir.path().join("alternate");
        store.save(cfg.clone()).unwrap();
        assert!(source.is_file());
        let copy = Connection::open(cfg.storage_dir.join(DATABASE)).unwrap();
        let value: String = copy
            .query_row("SELECT v FROM marker", [], |row| row.get(0))
            .unwrap();
        assert_eq!(value, "saved");
        assert_eq!(store.load().unwrap().0.storage_dir, cfg.storage_dir);
    }

    #[test]
    fn existing_destination_leaves_active_configuration_unchanged() {
        let (dir, mut store) = fixture();
        let (old, _) = store.load().unwrap();
        let mut next = old.clone();
        next.storage_dir = dir.path().join("existing");
        for folder in [&old.storage_dir, &next.storage_dir] {
            fs::create_dir_all(folder).unwrap();
            Connection::open(folder.join(DATABASE)).unwrap();
        }
        assert!(store.save(next).is_err());
        assert_eq!(store.load().unwrap().0, old);
    }
}
