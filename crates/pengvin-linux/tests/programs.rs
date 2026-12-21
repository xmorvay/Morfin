//! The programs helper, run as this test program again: `harness = false` lets `main` be the
//! helper when it is started as one.

use std::ffi::OsStr;
use std::io::{Read, Write};
use std::os::fd::AsFd;

use pengvin_linux::programs::{HELPER, Helper, OFFLINE};

fn read(mut file: std::fs::File) -> String {
    let mut text = String::new();
    file.read_to_string(&mut text).expect("read a pipe");
    text
}

/// Whether this host lets an unprivileged process cut its network the way the helper does for every
/// program without the network. Tried in a forked child so this process keeps its own; it is still
/// single-threaded here, so the fork is sound.
fn can_cut_network() -> bool {
    // SAFETY: fork in a single-threaded process; the child cuts its network and exits.
    let child = unsafe { libc::fork() };
    if child == 0 {
        let code = match pengvin_linux::net::isolate_loopback_only() {
            Ok(_) => 0,
            Err(why) if why.contains("Operation not permitted") || why.contains("Permission denied") => 1,
            Err(why) => {
                eprintln!("programs: isolate_loopback_only failed: {why}");
                2
            }
        };
        // SAFETY: ends the child without running this process's exit handlers twice.
        unsafe { libc::_exit(code) };
    }
    assert!(child > 0, "fork: {}", std::io::Error::last_os_error());
    let mut status = 0;
    // SAFETY: waits for the child just forked.
    assert_eq!(unsafe { libc::waitpid(child, &mut status, 0) }, child);
    assert!(libc::WIFEXITED(status), "the probe child died: {status:#x}");
    match libc::WEXITSTATUS(status) {
        0 => true,
        1 => false,
        _ => panic!("cutting the network failed for another reason (above)"),
    }
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some(HELPER) {
        pengvin_linux::programs::serve(std::env::args().nth(2).as_deref() == Some(OFFLINE));
    }
    if !can_cut_network() {
        eprintln!("programs: unprivileged user namespaces restricted on this host; skipping");
        return;
    }
    let exe = std::env::current_exe().expect("this program");
    let helper = Helper::start(&exe, &[HELPER]).expect("start the helper");
    let os = |args: &[&'static str]| -> Vec<&'static OsStr> {
        args.iter().map(|a| OsStr::new(*a)).collect()
    };

    // Output, errors and an extra output each come back on their own pipe, and nothing else
    // reaches the program past them.
    let script = "printf out; printf err >&2; printf three >&3; ls /proc/self/fd | wc -l >&3";
    let started = helper
        .run(&os(&["sh", "-c", script]), None, 1, false)
        .expect("run sh");
    assert_ne!(started.pid, 0);
    assert_eq!(read(started.output), "out");
    assert_eq!(read(started.errors), "err");
    let extra = read(started.extra.into_iter().next().expect("an extra output"));
    // 0, 1, 2, 3 and the one `ls` reads the directory with.
    assert_eq!(
        extra, "three5\n",
        "the program holds only its own descriptors"
    );

    // With no extra outputs, nothing past its errors reaches it: not the helper's socket either.
    let count = helper
        .run(
            &os(&["sh", "-c", "ls /proc/self/fd | wc -l"]),
            None,
            0,
            false,
        )
        .expect("run sh");
    assert_eq!(
        read(count.output),
        "4\n",
        "0, 1, 2 and the one `ls` reads with"
    );

    // A pipeline: one program's output is the next one's input, and words come as given.
    let first = helper
        .run(&os(&["printf", "%s|", "a b", "'c'"]), None, 0, false)
        .expect("run printf");
    let second = helper
        .run(&os(&["cat"]), Some(first.output.as_fd()), 0, false)
        .expect("run cat");
    drop(first.output);
    assert_eq!(read(second.output), "a b|'c'|");

    // A program given input from a pipe the caller writes.
    let source = helper.run(&os(&["cat"]), None, 0, false).expect("run cat");
    let (reader, mut writer) = std::io::pipe().expect("a pipe");
    let sink = helper
        .run(&os(&["cat"]), Some(reader.as_fd()), 0, false)
        .expect("run cat");
    drop(reader);
    writer.write_all(b"typed").expect("write");
    drop(writer);
    drop(source);
    assert_eq!(read(sink.output), "typed");

    // A program has the network only when it asks: its interfaces, as /proc/net/dev lists them.
    let names = |text: &str| -> Vec<String> {
        text.lines()
            .skip(2)
            .filter_map(|line| line.split(':').next())
            .map(|name| name.trim().to_owned())
            .collect()
    };
    let ours = names(&std::fs::read_to_string("/proc/net/dev").expect("our interfaces"));
    let cases = [
        ("cut off", false, vec!["lo".to_owned()]),
        ("with the network", true, ours),
    ];
    for (name, network, expected) in cases {
        let seen = helper
            .run(&os(&["cat", "/proc/net/dev"]), None, 0, network)
            .expect("run cat");
        assert_eq!(names(&read(seen.output)), expected, "{name}");
    }

    // A helper started offline has no network to give, and its programs still run cut off.
    let offline = Helper::start(&exe, &[HELPER, OFFLINE]).expect("start an offline helper");
    let asked = offline.run(&os(&["cat", "/proc/net/dev"]), None, 0, true);
    assert_eq!(
        asked.map(|_| ()).unwrap_err().raw_os_error(),
        Some(libc::ENETUNREACH)
    );
    let cut = offline
        .run(&os(&["cat", "/proc/net/dev"]), None, 0, false)
        .expect("run cat offline");
    assert_eq!(names(&read(cut.output)), ["lo"]);

    let missing = helper.run(&os(&["no-such-program-anywhere"]), None, 0, false);
    assert_eq!(
        missing.map(|_| ()).unwrap_err().kind(),
        std::io::ErrorKind::NotFound
    );
    let refused = helper.run(
        &os(&["sh"]),
        None,
        pengvin_linux::programs::MOST_EXTRA + 1,
        false,
    );
    assert_eq!(
        refused.map(|_| ()).unwrap_err().kind(),
        std::io::ErrorKind::InvalidInput
    );
}
