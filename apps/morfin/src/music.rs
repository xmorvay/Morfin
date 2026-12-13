//! Local headphone player. FolderPlaylist, shuffle_indices and extension filtering
//! adapted from fxceless/bbc-mods, mods/custom-radio/src/{audio,config}.rs
//! https://github.com/fxceless/bbc-mods/tree/bb8d1a4a60ab6babcc72fe759110e43e4cb70560/mods/custom-radio
//! GPL-3.0-or-later. Uses Morfin input and overlay, no external plugin or service.
mod spotify;
use morfin_gpu::overlay::{self, Band, Panel, Row, Span, Tone};
use morfin_hle::modules::gameinput::music::{self, Command};
use rodio::{Decoder, OutputStream, OutputStreamBuilder, Sink};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn shuffle_indices(len: usize, seed: u64) -> Vec<usize> {
    let mut order: Vec<usize> = (0..len).collect();
    let mut x = seed ^ 0x9E37_79B9_7F4A_7C15;
    if x == 0 {
        x = 0xDEAD_BEEF_CAFE_BABE;
    }
    for i in (1..len).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let j = (x as usize) % (i + 1);
        order.swap(i, j);
    }
    order
}
fn is_audio_file(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "mp3" | "wav" | "flac" | "m4a" | "ogg"
    )
}

struct FolderPlaylist {
    dir: PathBuf,
    files: Vec<PathBuf>,
    order: Vec<usize>,
    cursor: usize,
}

impl FolderPlaylist {
    fn load(dir: PathBuf, shuffle: bool) -> Option<Self> {
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .ok()?
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .map(|e| e.path())
            .filter(|p| is_audio_file(p))
            .collect();
        if files.is_empty() {
            return None;
        }
        files.sort();
        let order = if shuffle {
            let seed = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64;
            shuffle_indices(files.len(), seed)
        } else {
            (0..files.len()).collect()
        };
        Some(Self {
            dir,
            files,
            order,
            cursor: 0,
        })
    }

    fn current(&self) -> &Path {
        &self.files[self.order[self.cursor]]
    }
    fn step(&mut self, back: bool) {
        let n = self.order.len();
        self.cursor = (self.cursor + if back { n - 1 } else { 1 }) % n;
    }

    fn find_playable(&mut self, back: bool) -> Option<Decoder<std::io::BufReader<std::fs::File>>> {
        for _ in 0..self.files.len() {
            if let Some(decoder) = std::fs::File::open(self.current())
                .ok()
                .and_then(|f| Decoder::try_from(f).ok())
            {
                return Some(decoder);
            }
            self.step(back);
        }
        None
    }
}

fn library(root: &Path, shuffle: bool) -> Vec<FolderPlaylist> {
    let mut dirs: Vec<_> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    dirs.sort_by_key(|p| (p.ends_with("Morfin Demo"), p.clone()));
    dirs.into_iter()
        .filter_map(|dir| FolderPlaylist::load(dir, shuffle))
        .collect()
}

struct Player {
    root: PathBuf,
    list: Option<FolderPlaylist>,
    volume: u8,
    muted: bool,
    enabled: bool,
    sink: Option<Sink>,
    output: Option<OutputStream>,
    notice: Option<u64>,
    expires: Instant,
}

impl Player {
    fn new(root: PathBuf) -> Self {
        Self {
            root,
            list: None,
            volume: 30,
            muted: false,
            enabled: false,
            sink: None,
            output: None,
            notice: None,
            expires: Instant::now(),
        }
    }

    fn reload(&mut self, cycle: bool) {
        let config = std::fs::read_to_string(self.root.join("stations.ini")).unwrap_or_default();
        let mut shuffle = false;
        let mut settings = false;
        for line in config.lines().map(str::trim) {
            if line.starts_with('[') {
                settings = line.eq_ignore_ascii_case("[settings]");
            }
            if !settings {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                continue;
            };
            match k.trim() {
                "shuffle" => shuffle = matches!(v.trim(), "1" | "true" | "on"),
                "volume" if !cycle => {
                    if let Ok(vol) = v.trim().parse::<u8>() {
                        self.volume = vol.min(100);
                    }
                }
                _ => {}
            }
        }
        let mut lists = library(&self.root, shuffle);
        let index = self
            .list
            .as_ref()
            .and_then(|old| lists.iter().position(|p| p.dir == old.dir));
        self.list = if lists.is_empty() {
            None
        } else {
            let pos = index.map_or(0, |i| (i + usize::from(cycle)) % lists.len());
            Some(lists.remove(pos))
        };
    }

    fn gain(&self) -> f32 {
        if self.muted {
            0.0
        } else {
            f32::from(self.volume) / 100.0
        }
    }
    fn sync(&self, menu: bool) {
        if let Some(s) = &self.sink {
            s.set_volume(self.gain());
            if self.enabled && !menu {
                s.play();
            } else {
                s.pause();
            }
        }
    }

    fn show(&mut self, state: &str) {
        let row = |text: String, tone| Row {
            band: Band::Plain,
            spans: vec![Span {
                column: 0,
                text: text.chars().take(48).collect(),
                tone,
            }],
        };
        let level = if self.muted {
            "Sessiz".to_string()
        } else {
            format!("%{}", self.volume)
        };
        let mut rows = vec![row(
            format!("Kulaklık   ·   {state}   ·   {level}"),
            Tone::Value,
        )];
        if let Some(p) = &self.list {
            let name = p.dir.file_name().unwrap_or_default().to_string_lossy();
            let song = p
                .current()
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy();
            rows.push(row(format!("{name}  /  {song}"), Tone::Text));
        }
        self.notice = overlay::music_notice(self.notice, Some(Panel { columns: 48, rows }));
        self.expires = Instant::now() + Duration::from_secs(3);
    }

    fn load(&mut self, back: bool, menu: bool) {
        self.sink = None;
        let Some(list) = &mut self.list else {
            self.enabled = false;
            self.show("Liste boş");
            return;
        };
        let Some(decoder) = list.find_playable(back) else {
            self.enabled = false;
            self.show("Dosyalar okunamadı");
            return;
        };
        if self.output.is_none() {
            self.output = OutputStreamBuilder::open_default_stream().ok();
        }
        let Some(out) = &self.output else {
            self.enabled = false;
            self.show("Ses çıkışı yok");
            return;
        };
        let sink = Sink::connect_new(out.mixer());
        sink.pause();
        sink.set_volume(self.gain());
        sink.append(decoder);
        self.sink = Some(sink);
        self.sync(menu);
        self.show(if menu {
            "Menüde bekliyor"
        } else {
            "Çalıyor"
        });
    }

    fn command(&mut self, cmd: Command, menu: bool) {
        use Command::*;
        let initial = self.list.is_none();
        if initial && cmd != Stop {
            self.reload(false);
        }
        match cmd {
            Stop => {
                self.sink = None;
                self.output = None;
                self.enabled = false;
                self.list = None;
                self.show("Kapalı");
                return;
            }
            Toggle => self.enabled = !self.enabled,
            Mute => self.muted = !self.muted,
            Louder | Quieter => {
                self.volume = if cmd == Louder {
                    (self.volume + 5).min(100)
                } else {
                    self.volume.saturating_sub(5)
                };
                self.muted = false;
            }
            Playlist | Previous | Next => {
                self.sink = None;
                if cmd == Playlist {
                    if !initial {
                        self.reload(true);
                    }
                } else if let Some(p) = &mut self.list {
                    p.step(cmd == Previous);
                }
            }
        }
        if self.enabled && self.sink.is_none() {
            self.load(cmd == Previous, menu);
        } else {
            self.sync(menu);
            self.show(if self.list.is_none() {
                "Liste boş"
            } else if !self.enabled {
                "Beklemede"
            } else if menu {
                "Menüde bekliyor"
            } else {
                "Çalıyor"
            });
        }
    }
}

pub(crate) struct Session(Sender<()>);
impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.0.send(());
    }
}

pub(crate) fn start() -> Option<Session> {
    let root = PathBuf::from(std::env::var_os("MORFIN_MUSIC_DIR")?);
    let rx = music::subscribe()?;
    let (tx, stop) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("morfin-music".into())
        .spawn(move || {
            tracing::info!("headphones: local player ready");
            run(Player::new(root), rx, stop);
        })
        .ok()?;
    Some(Session(tx))
}

fn run(mut player: Player, rx: Receiver<Command>, stop: Receiver<()>) {
    use Command::*;
    let mut remote = spotify::Remote::new();
    let mut mix = morfin_hle::spotify_radio::SessionMix::default();
    let mut next_info = Instant::now();
    let mut tuned = false;
    let mut paused = true;
    let mut resume = false;
    let mut began = None;
    while stop.try_recv() == Err(std::sync::mpsc::TryRecvError::Empty) {
        let cmd = match rx.recv_timeout(Duration::from_millis(60)) {
            Ok(c) => Some(c),
            Err(RecvTimeoutError::Disconnected) => break,
            Err(_) => None,
        };
        let active = morfin_hle::spotify_radio::active();
        let menu = music::settings_open() || !morfin_hle::mouselook::gameplay_active();
        if !active {
            began = None;
            if tuned {
                mix.update(false);
                remote.release();
                morfin_hle::spotify_radio::publish("", "");
                next_info = Instant::now();
                tuned = false;
                resume = false;
                tracing::info!("Spotify station left");
            }
        } else if !tuned
            && !menu
            && began.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(250)
        {
            player.enabled = false;
            player.sink = None;
            overlay::music_notice(player.notice.take(), None);
            tuned = true;
            let accepted = remote.play();
            tracing::info!("Spotify native tune play accepted={accepted}");
        }
        if menu != paused {
            player.sync(menu);
            if tuned && menu && remote.playing() {
                resume = remote.pause();
            }
            if tuned && !menu && std::mem::take(&mut resume) {
                remote.play();
            }
            paused = menu;
        }
        match cmd {
            Some(Stop) if tuned => {
                remote.release();
                resume = false;
            }
            Some(Toggle | Mute) if tuned && !menu => {
                if remote.playing() {
                    remote.pause();
                } else {
                    remote.play();
                }
            }
            Some(Previous | Next) if tuned && !menu => {
                remote.skip(cmd == Some(Previous));
            }
            Some(c) if !active => player.command(c, menu),
            _ => {}
        }
        mix.update(tuned && !menu && remote.playing());
        if tuned && !menu && Instant::now() >= next_info {
            next_info = Instant::now() + Duration::from_millis(850);
            if let Some((title, artist)) = remote.metadata() {
                morfin_hle::spotify_radio::publish(&title, &artist);
            } else {
                morfin_hle::spotify_radio::publish("", "");
            }
        }
        if player.enabled && !menu && player.sink.as_ref().is_some_and(Sink::empty) {
            player.command(Next, false);
        }
        if player.notice.is_some() && Instant::now() >= player.expires {
            overlay::music_notice(player.notice.take(), None);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use Command::*;

    #[test]
    fn playlist_order_and_wrapping() {
        for n in [0, 1, 2, 32] {
            let mut shuffled = shuffle_indices(n, 41);
            assert_eq!(shuffled, shuffle_indices(n, 41));
            shuffled.sort();
            assert_eq!(shuffled, (0..n).collect::<Vec<_>>());
        }
        for ext in ["MP3", "flac", "Wav", "m4a", "ogg"] {
            assert!(is_audio_file(Path::new(&format!("song.{ext}"))));
        }
        assert!(!is_audio_file(Path::new("song.mp3.exe")));
    }

    #[test]
    fn controls_do_not_open_device_before_play_and_handle_empty_folder() {
        let mut p = Player::new(std::env::temp_dir().join("morfin-nonexistent-music-test"));
        p.command(Toggle, false);
        assert!(!p.enabled && p.output.is_none());
        p.command(Mute, false);
        assert_eq!(p.gain(), 0.);
        p.command(Louder, false);
        assert_eq!(p.gain(), 0.35);
        p.command(Quieter, false);
        assert_eq!(p.gain(), 0.30);
        p.command(Stop, false);
        assert!(p.list.is_none());
        overlay::music_notice(p.notice, None);
    }

    #[test]
    #[ignore = "requires local Morfin Demo WAVs and Windows audio endpoint"]
    fn packaged_music_muted_output() {
        let root = PathBuf::from(std::env::var_os("MORFIN_MUSIC_DIR").unwrap());
        let mut list = FolderPlaylist::load(root.join("Morfin Demo"), false).unwrap();
        let first = list.current().to_owned();
        for _ in 0..2 {
            let mut src = list.find_playable(false).unwrap();
            assert!(src.by_ref().take(96000).any(|v| v.abs() > 0.01));
            list.step(false);
        }
        assert_eq!(first, list.current());
        list.step(true);
        assert_ne!(first, list.current());
        let mut p = Player::new(root);
        p.list = Some(list);
        p.command(Mute, false);
        p.command(Toggle, false);
        let sink = p.sink.as_ref().expect("audio output");
        assert_eq!(sink.volume(), 0.);
        std::thread::sleep(Duration::from_millis(550));
        assert!(sink.get_pos() > Duration::ZERO);
        p.sync(true);
        assert!(sink.is_paused());
        p.sync(false);
        assert!(!sink.is_paused());
        p.command(Next, false);
        assert_eq!(p.list.as_ref().unwrap().current(), first);
        p.command(Toggle, false);
        assert!(p.sink.as_ref().unwrap().is_paused());
        p.command(Previous, false);
        assert!(p.sink.is_none());
        p.command(Playlist, false);
        assert!(p.list.is_some());
        p.command(Stop, false);
        assert!(p.output.is_none());
        overlay::music_notice(p.notice, None);
    }
}
