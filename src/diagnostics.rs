use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{SystemTime, UNIX_EPOCH},
};

static SESSION: OnceLock<Session> = OnceLock::new();

struct Session {
    log: PathBuf,
    marker: PathBuf,
    id: String,
}

impl Session {
    fn start(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let log = dir.join("lifecycle.log");
        let marker = dir.join("running.session");
        let id = format!("{}-{}", std::process::id(), millis());
        let session = Self { log, marker, id };
        if fs::metadata(&session.log).is_ok_and(|m| m.len() >= 1024 * 1024) {
            let previous = dir.join("lifecycle.previous.log");
            let _ = fs::remove_file(&previous);
            let _ = fs::rename(&session.log, previous);
        }
        if let Ok(previous) = fs::read_to_string(&session.marker) {
            let previous = previous.trim();
            if previous.len() <= 64
                && !previous.is_empty()
                && previous.bytes().all(|b| b.is_ascii_digit() || b == b'-')
            {
                session.write(format_args!(
                    "previous_run_unclean previous_session={previous}"
                ))?;
            }
        }
        session.write(format_args!("start version={}", env!("CARGO_PKG_VERSION")))?;
        let mut marker = fs::File::create(&session.marker)?;
        writeln!(marker, "{}", session.id)?;
        marker.sync_data()?;
        Ok(session)
    }

    fn write(&self, event: std::fmt::Arguments<'_>) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log)?;
        // A single append prevents records from separate threads interleaving.
        let line = format!("unix_ms={} session={} {event}\n", millis(), self.id);
        file.write_all(line.as_bytes())?;
        file.sync_data()
    }

    fn end(&self, outcome: &str) -> io::Result<()> {
        self.write(format_args!("{outcome}"))?;
        fs::remove_file(&self.marker)
    }
}

fn millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

pub fn initialize(dir: &Path) -> io::Result<()> {
    let session = Session::start(dir)?;
    let _ = SESSION.set(session);
    std::panic::set_hook(Box::new(|info| {
        if let Some(session) = SESSION.get() {
            if let Some(loc) = info.location() {
                // Do not persist panic payloads: they can contain user data.
                let file = loc.file().rsplit(['/', '\\']).next().unwrap_or("unknown");
                let _ = session.write(format_args!(
                    "panic at={file}:{}:{}",
                    loc.line(),
                    loc.column()
                ));
            } else {
                let _ = session.write(format_args!("panic at=unknown"));
            }
        }
    }));
    Ok(())
}

pub fn event(name: &str) {
    if let Some(session) = SESSION.get() {
        let _ = session.write(format_args!("{name}"));
    }
}

pub fn finish(outcome: &str) {
    if let Some(session) = SESSION.get() {
        let _ = session.end(outcome);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_interrupted_session_and_clears_clean_exit_marker() {
        let dir = tempfile::tempdir().unwrap();
        let first = Session::start(dir.path()).unwrap();
        first.write(format_args!("hotkey_plain_paste")).unwrap();
        assert!(first.marker.exists());
        let second = Session::start(dir.path()).unwrap();
        second.end("exit_normal").unwrap();
        assert!(!second.marker.exists());
        let log = fs::read_to_string(second.log).unwrap();
        assert!(log.contains(&format!(
            "previous_run_unclean previous_session={}",
            first.id
        )));
        assert!(log.contains("hotkey_plain_paste"));
        assert!(log.contains("exit_normal"));
    }
    #[test]
    fn panic_child_writes_location_without_payload() {
        if let Some(dir) = std::env::var_os("CLIPRUST_PANIC_TEST_DIR") {
            initialize(Path::new(&dir)).unwrap();
            panic!("private fixture payload");
        }
        let dir = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "diagnostics::tests::panic_child_writes_location_without_payload",
            ])
            .env("CLIPRUST_PANIC_TEST_DIR", dir.path())
            .output()
            .unwrap();
        assert!(!result.status.success());
        let log = fs::read_to_string(dir.path().join("lifecycle.log")).unwrap();
        assert!(log.contains("panic at=diagnostics.rs:"));
        assert!(!log.contains("private fixture payload"));
        assert!(dir.path().join("running.session").is_file());
    }
}
