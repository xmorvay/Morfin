//! Format only recognized startup records. Preserve raw diagnostics, error text
//! and all unrecognized output, including messages from third-party runtimes.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    process::{Command, ExitStatus, Stdio},
};
use windows_sys::Win32::{Foundation::SYSTEMTIME, System::SystemInformation::GetLocalTime};

#[derive(Debug, PartialEq)]
enum Line {
    Ok(String),
    Warn(String),
    Error(String),
}

fn short_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

fn summarize(line: &str) -> Option<Line> {
    let ok = |msg| Some(Line::Ok(msg));
    if let Some(value) = line.strip_prefix(
        "Morfin / PengVIn Windows loader, D3D12 scene, PengVIn Vulkan composition requested=",
    ) {
        let renderer = match value {
            "true" => "Vulkan selected  ·  DirectX 12 scene",
            "false" => "DirectX 12 selected",
            _ => return None,
        };
        return ok(format!(
            "Morfin {}  ·  Windows x64  ·  {renderer}",
            env!("CARGO_PKG_VERSION")
        ));
    }
    if let Some(flags) = line.strip_prefix("Morfin diagnostics=") {
        let (diagnostics, frames) = flags.split_once(" frame_log=")?;
        let state = |flag: &str| match flag {
            "true" => Some("on"),
            "false" => Some("off"),
            _ => None,
        };
        return ok(format!(
            "Diagnostics {}  ·  Frame logging {}",
            state(diagnostics)?,
            state(frames)?
        ));
    }
    if let Some(verified) = line
        .strip_prefix("File '")
        .and_then(|s| s.strip_suffix("' is signed by NVIDIA and the signature was verified."))
    {
        return ok(format!(
            "NVIDIA signature verified  ·  {}",
            short_name(verified)
        ));
    }
    if let Some(value) = line.strip_prefix("Morfin tree LOD multiplier ") {
        let level = value.strip_suffix('x')?.parse::<u8>().ok()?;
        return ok(format!("Tree draw distance  ·  {level}x"));
    }
    if let Some(code) = line.strip_prefix("title exited with ") {
        return if code == "0" {
            ok("Game closed".into())
        } else {
            Some(Line::Error(format!("Game exited with code {code}")))
        };
    }
    // The host aligns its startup categories to a 15-column gutter. Check the
    // exact prefixes so unrelated driver or application messages pass through.
    if let Some(text) = line.strip_prefix("build          ") {
        let (label, _) = text.rsplit_once(" (")?;
        return if label == "unknown" {
            Some(Line::Warn(format!("Unknown build  ·  {text}")))
        } else {
            ok(format!("Game build  ·  {label}"))
        };
    }
    if line.starts_with("mapped at      0x") && line.contains(" (preferred 0x") {
        return ok("Game image loaded".into());
    }
    if let Some(text) = line.strip_prefix("title          ") {
        let (id, location) = text.split_once(", storage ")?;
        let (_, size) = location.rsplit_once(" (")?;
        return ok(format!(
            "Title {id}  ·  {} storage quota",
            size.strip_suffix(')')?
        ));
    }
    if let Some(profile) = line.strip_prefix("console        ") {
        return ok(format!("Console profile  ·  {profile}"));
    }
    if let Some(text) = line.strip_prefix("title dll      ") {
        let (name, _) = text.rsplit_once(" at 0x")?;
        return ok(format!("Loaded {}", short_name(name)));
    }
    if let Some(text) = line.strip_prefix("bound          ") {
        let (name, counts) = text.split_once(": ")?;
        let (_, last) = counts.rsplit_once(", ")?;
        let missing = last.strip_suffix(" missing")?.parse::<usize>().ok()?;
        return if missing == 0 {
            ok(format!("Imports resolved  ·  {name}"))
        } else {
            Some(Line::Warn(format!("Unresolved imports  ·  {text}")))
        };
    }
    if let Some(text) = line.strip_prefix("  missing      ") {
        return Some(Line::Warn(format!("Missing import  ·  {text}")));
    }
    if let Some(text) = line.strip_prefix("prompts        ") {
        return match text.strip_suffix(": hook placed") {
            Some(label) => ok(format!("Input prompts  ·  {label}")),
            None => Some(Line::Warn(format!("Input prompts  ·  {text}"))),
        };
    }
    if let Some(text) = line.strip_prefix("settings       ") {
        if text.ends_with("settings.ini written with its defaults") {
            return ok("Created default settings".into());
        }
        let (_, summary) = text.split_once("settings.ini: ")?;
        let summary = summary.replace(
            "every option at default (the title's own values)",
            "Game defaults",
        );
        return ok(format!("Settings  ·  {summary}"));
    }
    if let Some(size) = line.strip_prefix("resolution     the title's output size this run: ") {
        let size = if size == "the title's own, its saved setting" {
            "Saved game setting"
        } else {
            size
        };
        return ok(format!("Resolution  ·  {size}"));
    }
    None
}

fn emit(out: &mut impl Write, record: Line) -> io::Result<()> {
    let (tag, color, msg) = match record {
        Line::Ok(msg) => (" OK ", "38;2;39;157;101", msg),
        Line::Warn(msg) => ("WARN", "93", msg),
        Line::Error(msg) => ("FAIL", "91", msg),
    };
    let mut time = SYSTEMTIME::default();
    // SAFETY: GetLocalTime fills this local SYSTEMTIME synchronously.
    unsafe {
        GetLocalTime(&mut time);
    }
    let line = format!(
        "\x1b[97m[\x1b[0m{:02}:{:02}:{:02}\x1b[97m]\x1b[0m \x1b[{color}m[{tag}]\x1b[0m {msg}\n",
        time.wHour, time.wMinute, time.wSecond
    );
    out.write_all(line.as_bytes())
}

fn relay(input: impl Read, mut output: impl Write) {
    const LIMIT: u64 = 64 * 1024;
    let mut reader = BufReader::new(input);
    let mut record = Vec::with_capacity(256);
    let mut continuation = false;
    loop {
        record.clear();
        match reader.by_ref().take(LIMIT).read_until(b'\n', &mut record) {
            Ok(0) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
            Ok(_) => {}
        }
        let next = !record.ends_with(b"\n") && record.len() as u64 == LIMIT;
        let summary = if continuation || next {
            None
        } else {
            std::str::from_utf8(&record)
                .ok()
                .and_then(|s| summarize(s.trim_end_matches(['\r', '\n'])))
        };
        continuation = next;
        // The two pipes can share one console. Keep the timestamp, tag and
        // message together even if the output adapter issues several writes.
        static RECORD: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _guard = RECORD.lock().unwrap_or_else(|e| e.into_inner());
        // Keep draining the host even if the user closes a redirected log.
        let _ = match summary {
            Some(line) => emit(&mut output, line),
            None => output.write_all(&record),
        };
    }
}

// Launcher windows can inherit a non-interactive parent's TERM and NO_COLOR.
// Check each destination separately so a redirected stream stays plain even
// when the other one is a terminal.
fn output<S: anstream::stream::RawStream>(raw: S) -> anstream::AutoStream<S> {
    if raw.is_terminal() && std::env::var("MORFIN_COLOR").as_deref() != Ok("never") {
        anstream::AutoStream::always(raw)
    } else {
        anstream::AutoStream::never(raw)
    }
}

pub fn run(cmd: &mut Command) -> io::Result<ExitStatus> {
    if std::env::var("MORFIN_VERBOSE").as_deref() == Ok("1") {
        return cmd.status();
    }
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    // Drain both streams concurrently so a long driver message cannot block startup.
    std::thread::scope(|scope| {
        scope.spawn(move || relay(stdout, output(io::stdout())));
        scope.spawn(move || relay(stderr, output(io::stderr())));
        child.wait()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_summary_is_short_and_marks_only_known_results() {
        let inputs = [
            "Morfin / PengVIn Windows loader, D3D12 scene, PengVIn Vulkan composition requested=true",
            "Morfin diagnostics=false frame_log=false",
            "build          Series X 1.0.2.1 (b99f876b74d4a77f)",
            "mapped at      0x12345678 (preferred 0x140000000)",
            r"title          7952987A, storage C:\Users\Example\data\7952987A/storage (2048 MB)",
            "console        Xbox Series S",
            "title dll      libhttpclient.gdk.dll at 0x12345678",
            "bound          libhttpclient.gdk.dll: 27 hle, 171 host, 0 title, 0 missing",
            "prompts        Keyboard key caps: hook placed",
            r"settings       C:\Users\Example\data\settings.ini: every option at default (the title's own values)",
            "resolution     the title's output size this run: the title's own, its saved setting",
            "Morfin tree LOD multiplier 1x",
            r"File 'D:\Games\Morfin\streamline/sl.common.dll' is signed by NVIDIA and the signature was verified.",
        ];
        let mut out = Vec::new();
        relay(inputs.join("\r\n").as_bytes(), &mut out);
        let text = String::from_utf8(out).unwrap();
        assert_eq!(
            text.matches("\x1b[38;2;39;157;101m[ OK ]").count(),
            inputs.len()
        );
        assert!(text.contains("Vulkan selected") && text.contains("DirectX 12 scene"));
        assert!(text.contains("NVIDIA signature verified  ·  sl.common.dll"));
        assert!(
            !text.contains("0x12345678") && !text.contains("Example") && !text.contains("b99f876b")
        );
        let mut plain = Vec::new();
        relay(inputs.join("\n").as_bytes(), output(&mut plain));
        assert!(!plain.contains(&27));
        assert_eq!(
            String::from_utf8_lossy(&plain).matches("[ OK ]").count(),
            inputs.len()
        );
        println!("{}", String::from_utf8(plain).unwrap());
    }
    #[test]
    fn failure_and_unverified_messages_never_get_success_badges() {
        for line in [
            "bound          test.dll: 0 hle, 2 host, 0 title, 1 missing",
            "  missing      test.dll!Lookup",
            "prompts        Keyboard: disabled",
            "build          unknown (ff)",
        ] {
            assert!(matches!(summarize(line), Some(Line::Warn(_))));
        }
        assert!(matches!(
            summarize("title exited with 5"),
            Some(Line::Error(_))
        ));
        assert_eq!(
            summarize("File 'sl.common.dll' is not signed by NVIDIA."),
            None
        );
        assert_eq!(summarize("Morfin tree LOD multiplier invalid"), None);
        assert_eq!(
            summarize(
                "Morfin / PengVIn Windows loader, D3D12 scene, PengVIn Vulkan composition requested=false"
            ),
            Some(Line::Ok(format!(
                "Morfin {}  ·  Windows x64  ·  DirectX 12 selected",
                env!("CARGO_PKG_VERSION")
            )))
        );
    }

    #[test]
    fn pass_through_preserves_unicode_binary_and_long_records() {
        let mut input = Vec::from("İstanbul · açılış\r\n".as_bytes());
        input.extend([0xff, 0xfd, b'\n']);
        input.extend(vec![b'.'; 65536]);
        input.extend_from_slice(b"Morfin tree LOD multiplier 1x\nlast line");
        let mut output = Vec::new();
        relay(input.as_slice(), &mut output);
        assert_eq!(input, output);
    }
}
