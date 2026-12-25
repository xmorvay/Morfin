//! One run of the game: its process, its output and the record kept afterwards.
use crate::{
    console,
    launch::{self, Renderer},
};
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, Mutex, MutexGuard},
};
use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

const LOG_LIMIT: usize = 64 * 1024;
const FILE_LIMIT: u64 = 512 * 1024;
const KEPT_LOGS: usize = 20;

#[derive(Default)]
pub struct Session {
    pub log: String,
    pub revision: u64,
    pub host: Option<u32>,
    pub cancelled: bool,
    file: Option<fs::File>,
    pub finished: Option<Result<(), String>>,
}

pub type Shared = Arc<Mutex<Session>>;

pub fn lock(session: &Shared) -> MutexGuard<'_, Session> {
    session.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
struct Sink(Shared);

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let text = anstream::adapter::strip_bytes(bytes).into_vec();
        let mut session = lock(&self.0);
        // The window still shows the output when the saved copy cannot be written.
        if let Some(Err(_)) = session.file.as_mut().map(|file| file.write_all(&text)) {
            session.file = None;
        }
        session.log.push_str(&String::from_utf8_lossy(&text));
        if session.log.len() > 2 * LOG_LIMIT {
            let start = session.log.len() - LOG_LIMIT;
            let start = session.log.as_bytes()[start..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(start, |i| start + i + 1);
            let start = session.log.ceil_char_boundary(start);
            session.log.drain(..start);
        }
        session.revision += 1;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn play(folder: &Path, mode: Renderer, mods: bool, session: &Shared) -> Result<()> {
    let mut cmd = launch::command(folder, mode, mods)?;
    if lock(session).cancelled {
        return Ok(());
    }
    cmd.stdin(Stdio::null()).creation_flags(CREATE_NO_WINDOW);
    let sink = || Sink(session.clone());
    let status = console::capture(
        &mut cmd,
        |id| {
            let mut state = lock(session);
            state.host = Some(id);
            if state.cancelled {
                close_host(id, false);
            }
        },
        sink(),
        sink(),
    )
    .context("Could not start Morfin.exe")?;
    ensure!(
        status.success() || lock(session).cancelled,
        "Morfin.exe ended with {status}"
    );
    Ok(())
}

/// Start the host on its own thread and collect its output.
pub fn start(folder: PathBuf, mode: Renderer, mods: bool, log: &Path) -> Result<Shared> {
    let session = Shared::default();
    lock(&session).file = fs::File::create(log).ok();
    let shared = session.clone();
    std::thread::Builder::new()
        .name("game-session".into())
        .spawn(move || {
            let result = play(&folder, mode, mods, &shared).map_err(|err| format!("{err:#}"));
            if let Err(err) = &result {
                let _ = writeln!(Sink(shared.clone()), "{err}");
            }
            let mut state = lock(&shared);
            state.file = None;
            state.finished = Some(result);
        })?;
    Ok(session)
}

// Without /F the host receives WM_CLOSE and ends the title itself.
pub fn close_host(id: u32, force: bool) {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/PID", &id.to_string()]);
    if force {
        cmd.args(["/T", "/F"]);
    }
    let _ = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// A log name that sorts by time, such as `2026-12-25 14-05-09.log`.
pub fn log_name() -> String {
    let t = console::local_time();
    format!(
        "{:04}-{:02}-{:02} {:02}-{:02}-{:02}.log",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// The time in a log name, or nothing for a file the launcher did not write.
pub fn log_time(name: &str) -> Option<String> {
    let (date, time) = name.strip_suffix(".log")?.split_once(' ')?;
    let numbers = |text: &str| -> Option<Vec<usize>> {
        text.split('-').map(|part| part.parse().ok()).collect()
    };
    let [_, month, day]: [usize; 3] = numbers(date)?.try_into().ok()?;
    let [hour, minute, _]: [usize; 3] = numbers(time)?.try_into().ok()?;
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = MONTHS.get(usize::wrapping_sub(month, 1))?;
    Some(format!("{day} {month}, {hour:02}:{minute:02}"))
}

/// Saved session logs, newest first.
pub fn logs(dir: &Path) -> Vec<PathBuf> {
    let mut logs: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_name().to_str().and_then(log_time).is_some())
        .map(|entry| entry.path())
        .collect();
    logs.sort_unstable_by(|a, b| b.cmp(a));
    logs
}

pub fn new_log(dir: &Path) -> Result<PathBuf> {
    fs::create_dir_all(dir)?;
    for old in logs(dir).into_iter().skip(KEPT_LOGS - 1) {
        let _ = fs::remove_file(old);
    }
    Ok(dir.join(log_name()))
}

/// The end of a log and whether anything before it was left out.
pub fn read_log(path: &Path) -> io::Result<(String, bool)> {
    let mut file = fs::File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(FILE_LIMIT);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(FILE_LIMIT).read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let text = match text.split_once('\n') {
        Some((_, rest)) if start > 0 => rest,
        _ => &text,
    };
    Ok((text.to_owned(), start > 0))
}

/// Play time as the window words it, with the value of its placeholder.
pub fn played(seconds: u64) -> (&'static str, String) {
    match seconds {
        0..60 => ("None yet", String::new()),
        60..120 => ("1 minute", String::new()),
        120..3600 => ("{count} minutes", (seconds / 60).to_string()),
        _ => ("{count} hours", format!("{:.1}", seconds as f64 / 3600.)),
    }
}

/// Play time and the outcome of the last run.
#[derive(Debug, Default, PartialEq)]
pub struct Record {
    pub seconds: u64,
    pub last_seconds: u64,
    pub last_log: String,
    pub error: Option<String>,
}

impl Record {
    pub fn load(path: &Path) -> Self {
        let Ok(table) = fs::read_to_string(path)
            .unwrap_or_default()
            .parse::<toml::Table>()
        else {
            return Self::default();
        };
        let number = |key: &str| {
            let value = table.get(key).and_then(toml::Value::as_integer);
            value.map_or(0, |n| n.max(0) as u64)
        };
        let text = |key: &str| Some(table.get(key)?.as_str()?.to_owned());
        Self {
            seconds: number("seconds"),
            last_seconds: number("last_seconds"),
            last_log: text("last_log").unwrap_or_default(),
            error: text("error"),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let mut table = toml::Table::new();
        table.insert("seconds".into(), (self.seconds as i64).into());
        table.insert("last_seconds".into(), (self.last_seconds as i64).into());
        table.insert("last_log".into(), self.last_log.clone().into());
        if let Some(error) = &self.error {
            table.insert("error".into(), error.clone().into());
        }
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().context("Missing folder")?)?;
        temp.write_all(table.to_string().as_bytes())?;
        temp.persist(path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_logs_keep_whole_recent_lines() -> io::Result<()> {
        let session = Shared::default();
        let mut sink = Sink(session.clone());
        for i in 0..20_000 {
            writeln!(sink, "satır {i} ş")?;
        }
        let state = lock(&session);
        assert!(state.log.len() <= 2 * LOG_LIMIT);
        assert!(state.log.starts_with("satır ") && state.log.ends_with("satır 19999 ş\n"));
        Ok(())
    }

    #[test]
    fn output_of_a_session_reaches_the_log_without_colour() -> Result<()> {
        let session = Shared::default();
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "echo title exited with 0& echo raw 1>&2"])
            .stdin(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let sink = || Sink(session.clone());
        let mut id = 0;
        let status = console::capture(&mut cmd, |pid| id = pid, sink(), sink())?;
        assert!(status.success() && id != 0);
        let state = lock(&session);
        assert!(state.log.contains("[ OK ] Game closed") && state.log.contains("raw"));
        assert!(!state.log.contains('\x1b'));
        Ok(())
    }

    #[test]
    fn saved_logs_are_listed_newest_first_and_pruned() -> Result<()> {
        let dir = tempfile::tempdir()?;
        assert_eq!(
            log_time("2026-02-05 07-09-01.log").as_deref(),
            Some("5 Feb, 07:09")
        );
        for name in [
            "crashes.log",
            "2026-13-05 07-09-01.log",
            "2026-02 07-09.log",
            "note.txt",
        ] {
            assert_eq!(log_time(name), None, "{name}");
        }
        assert!(log_time(&log_name()).is_some());
        fs::write(dir.path().join("keep.txt"), "")?;
        for i in 0..25 {
            fs::write(dir.path().join(format!("2020-01-01 10-00-{i:02}.log")), "")?;
        }
        assert!(logs(dir.path())[0].ends_with("2020-01-01 10-00-24.log"));
        fs::write(new_log(dir.path())?, "")?;
        assert_eq!(logs(dir.path()).len(), KEPT_LOGS);
        assert!(dir.path().join("keep.txt").exists());
        Ok(())
    }

    #[test]
    fn long_files_open_at_a_whole_line() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("a.log");
        fs::write(&path, "short\nlog\n")?;
        assert_eq!(read_log(&path)?, ("short\nlog\n".into(), false));
        fs::write(&path, "0123456789\n".repeat(60_000))?;
        let (text, cut) = read_log(&path)?;
        assert!(cut && text.starts_with("0123456789\n") && text.len() as u64 <= FILE_LIMIT);
        Ok(())
    }

    #[test]
    fn the_record_survives_a_restart() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sessions.toml");
        assert_eq!(Record::load(&path), Record::default());
        let record = Record {
            seconds: 4000,
            last_seconds: 61,
            last_log: "2026-02-05 07-09-01.log".into(),
            error: Some("Çöktü \"x\"".into()),
        };
        record.save(&path)?;
        assert_eq!(Record::load(&path), record);
        assert_eq!(played(record.seconds), ("{count} hours", "1.1".into()));
        assert_eq!(played(record.last_seconds), ("1 minute", String::new()));
        Ok(())
    }
}
