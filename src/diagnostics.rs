use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        OnceLock,
        atomic::{AtomicU8, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

static SESSION: OnceLock<Session> = OnceLock::new();
const RUNNING: u8 = 0;
const ENDED: u8 = 1;
const PANICKED: u8 = 2;

struct Session {
    log: File,
    marker: PathBuf,
    id: String,
    state: AtomicU8,
}

impl Session {
    fn start(dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let log = dir.join("lifecycle.log");
        let marker = dir.join("running.session");
        let id = format!("{}-{}", std::process::id(), millis());
        if fs::metadata(&log).is_ok_and(|m| m.len() >= 1024 * 1024) {
            let previous = dir.join("lifecycle.previous.log");
            let _ = fs::remove_file(&previous);
            let _ = fs::rename(&log, previous);
        }
        let session = Self {
            log: OpenOptions::new().create(true).append(true).open(log)?,
            marker,
            id,
            state: AtomicU8::new(RUNNING),
        };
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
        session.durable(format_args!("start version={}", env!("CARGO_PKG_VERSION")))?;
        session.write_marker(File::create(&session.marker)?)?;
        Ok(session)
    }

    fn write(&self, event: std::fmt::Arguments<'_>) -> io::Result<()> {
        // One append per record, with no userspace buffer or flush on the hot path.
        let line = format!("unix_ms={} session={} {event}\n", millis(), self.id);
        (&self.log).write_all(line.as_bytes())
    }

    fn durable(&self, event: std::fmt::Arguments<'_>) -> io::Result<()> {
        self.write(event)?;
        self.log.sync_data()
    }

    fn write_marker(&self, mut marker: File) -> io::Result<()> {
        writeln!(marker, "{}", self.id)?;
        marker.sync_data()
    }

    fn restore_marker(&self) -> io::Result<()> {
        // A late panic during shutdown must never overwrite a successor's marker.
        match File::create_new(&self.marker) {
            Ok(file) => self.write_marker(file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn record_panic(&self, location: std::fmt::Arguments<'_>) -> io::Result<()> {
        let previous = self.state.swap(PANICKED, Ordering::AcqRel);
        if previous == PANICKED {
            return Ok(());
        }
        let logged = self.durable(location);
        if previous == ENDED {
            self.restore_marker()?;
        }
        logged
    }

    fn end(&self, outcome: &str) -> io::Result<()> {
        // WM_ENDSESSION and normal UI teardown may both finish this session.
        if self
            .state
            .compare_exchange(RUNNING, ENDED, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }
        let logged = self.durable(format_args!("{outcome}"));
        // Even a failed log flush should not leave a false crash marker.
        match fs::read_to_string(&self.marker) {
            Ok(owner) if owner.trim() == self.id && self.state.load(Ordering::Acquire) == ENDED => {
                fs::remove_file(&self.marker)?;
                if self.state.load(Ordering::Acquire) == PANICKED {
                    self.restore_marker()?;
                }
            }
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        logged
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
                let _ = session.record_panic(format_args!(
                    "panic at={file}:{}:{}",
                    loc.line(),
                    loc.column()
                ));
            } else {
                let _ = session.record_panic(format_args!("panic at=unknown"));
            }
        }
    }));
    Ok(())
}

pub fn event(name: &str) {
    if let Some(session) = SESSION
        .get()
        .filter(|s| s.state.load(Ordering::Acquire) == RUNNING)
    {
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
        let log = fs::read_to_string(dir.path().join("lifecycle.log")).unwrap();
        assert!(log.contains(&format!(
            "previous_run_unclean previous_session={}",
            first.id
        )));
        assert!(log.contains("hotkey_plain_paste"));
        assert!(log.contains("exit_normal"));
    }

    #[test]
    fn windows_session_exit_is_idempotent_and_clean_on_restart() {
        let dir = tempfile::tempdir().unwrap();
        let first = Session::start(dir.path()).unwrap();
        first.end("exit_windows_session").unwrap();
        first.end("exit_windows_session").unwrap();
        first.end("exit_normal").unwrap();
        assert!(!first.marker.exists());
        let second = Session::start(dir.path()).unwrap();
        assert!(second.marker.is_file());
        let log = fs::read_to_string(dir.path().join("lifecycle.log")).unwrap();
        assert_eq!(log.matches("exit_windows_session").count(), 1);
        assert!(!log.contains("exit_normal"));
        assert!(!log.contains("previous_run_unclean"));
        second.end("exit_normal").unwrap();
    }

    #[test]
    fn panic_keeps_marker_before_or_during_teardown() {
        for end_first in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let session = Session::start(dir.path()).unwrap();
            if end_first {
                session.end("exit_windows_session").unwrap();
            }
            session.record_panic(format_args!("panic at=test")).unwrap();
            session.record_panic(format_args!("panic at=test")).unwrap();
            session.end("exit_normal").unwrap();
            let marker = fs::read_to_string(&session.marker).unwrap();
            assert_eq!(marker.trim(), session.id);
            let log = fs::read_to_string(dir.path().join("lifecycle.log")).unwrap();
            assert_eq!(log.matches("panic at=test").count(), 1);
            assert!(!log.contains("exit_normal"));
        }
    }

    #[test]
    fn stale_teardown_leaves_successor_marker_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let old = Session::start(dir.path()).unwrap();
        fs::write(&old.marker, "999-123\n").unwrap();
        old.end("exit_normal").unwrap();
        old.record_panic(format_args!("panic at=test")).unwrap();
        assert_eq!(fs::read_to_string(&old.marker).unwrap(), "999-123\n");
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
