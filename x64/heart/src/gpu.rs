use std::path::{Path, PathBuf};
#[derive(Debug, Clone)]
pub struct Gpu {
    pub sysfs: PathBuf,
    pub vendor: u32,
    pub device: String,
    pub revision: String,
    pub boot: bool,
    pub memory: u64,
}

fn read(path: PathBuf) -> Option<String> {
    Some(std::fs::read_to_string(path).ok()?.trim().to_owned())
}

fn hex(text: &str) -> Option<u64> {
    u64::from_str_radix(text.trim().trim_start_matches("0x"), 16).ok()
}

fn memory(dir: &Path) -> u64 {
    let reported = read(dir.join("mem_info_vram_total"))
        .and_then(|text| text.parse().ok())
        .unwrap_or(0);
    let largest_bar = read(dir.join("resource"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace().map(hex);
            let (start, end, flags) = (words.next()??, words.next()??, words.next()??);
            (flags & 0x200 != 0 && end >= start).then(|| end - start + 1)
        })
        .max()
        .unwrap_or(0);
    reported.max(largest_bar)
}

pub fn gpus() -> Vec<Gpu> {
    let Ok(devices) = std::fs::read_dir("/sys/bus/pci/devices") else {
        return Vec::new();
    };
    let mut found: Vec<Gpu> = devices
        .flatten()
        .filter_map(|entry| {
            let dir = entry.path();
            if !read(dir.join("class"))?.starts_with("0x03") {
                return None;
            }
            Some(Gpu {
                vendor: u32::try_from(hex(&read(dir.join("vendor"))?)?).ok()?,
                device: read(dir.join("device")).unwrap_or_default(),
                revision: read(dir.join("revision")).unwrap_or_default(),
                boot: read(dir.join("boot_vga")).is_some_and(|flag| flag == "1"),
                memory: memory(&dir),
                sysfs: dir,
            })
        })
        .collect();
    found.sort_by(|a, b| a.sysfs.cmp(&b.sysfs));
    found
}

impl Gpu {
    pub fn device_id(&self) -> Option<u32> {
        hex(&self.device).and_then(|id| u32::try_from(id).ok())
    }
}
