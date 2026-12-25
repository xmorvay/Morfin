//! What the launcher can verify before the game starts.
use crate::settings::Settings;
use morfin_gui::{CheckAction, CheckItem, Mark};
use std::sync::OnceLock;
use windows::{
    Win32::Graphics::{
        Direct3D::D3D_FEATURE_LEVEL_12_2,
        Direct3D12::{D3D12CreateDevice, ID3D12Device},
        Dxgi::{
            CreateDXGIFactory1, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE, IDXGIAdapter1, IDXGIFactory6,
        },
    },
    core::Result,
};

pub struct Gpu {
    pub name: String,
    memory: usize,
    ultimate: bool,
}

pub fn gpu() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    GPU.get_or_init(|| query().ok()).as_ref()
}

fn query() -> Result<Gpu> {
    // SAFETY: plain COM calls on objects this function owns. A null device only tests support.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory1()?;
        let adapter: IDXGIAdapter1 =
            factory.EnumAdapterByGpuPreference(0, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE)?;
        let desc = adapter.GetDesc1()?;
        let device = std::ptr::null_mut::<Option<ID3D12Device>>();
        let end = desc.Description.iter().position(|&c| c == 0);
        Ok(Gpu {
            name: String::from_utf16_lossy(&desc.Description[..end.unwrap_or(128)]),
            memory: desc.DedicatedVideoMemory,
            ultimate: D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_2, device).is_ok(),
        })
    }
}

fn item(title: &str, detail: impl Into<String>, mark: Mark) -> CheckItem {
    CheckItem {
        title: title.into(),
        detail: detail.into().into(),
        mark,
        ..Default::default()
    }
}

pub fn list(settings: &Settings) -> Vec<CheckItem> {
    let game = match &settings.folder {
        Some(path) => item("Game files", path.display().to_string(), Mark::Ok),
        None => CheckItem {
            action: CheckAction::ChooseGame,
            ..item(
                "Game files",
                "Choose the folder with the 1.0.2.1 game files.",
                Mark::Problem,
            )
        },
    };
    let host = if settings.preview || settings.bin.join("Morfin.exe").is_file() {
        item("Morfin.exe", "Installed.", Mark::Ok)
    } else {
        item(
            "Morfin.exe",
            "Missing. Extract the full package again.",
            Mark::Problem,
        )
    };
    let graphics = match gpu() {
        Some(gpu) if gpu.ultimate => item(
            "Graphics card",
            format!(
                "{}, {:.0} GB. DirectX 12 Ultimate is supported.",
                gpu.name,
                gpu.memory as f64 / f64::from(1 << 30)
            ),
            Mark::Ok,
        ),
        Some(gpu) => item(
            "Graphics card",
            format!("{} does not support DirectX 12 Ultimate.", gpu.name),
            Mark::Note,
        ),
        None => item("Graphics card", "Could not be read.", Mark::Note),
    };
    let nvidia = ["dlss", "streamline"]
        .iter()
        .all(|dir| settings.bin.join(dir).is_dir());
    let runtime = if settings.preview || nvidia {
        item("NVIDIA runtime", "Installed.", Mark::Ok)
    } else {
        item(
            "NVIDIA runtime",
            "Not installed. DLSS and its frame generation are unavailable.",
            Mark::Note,
        )
    };
    vec![game, host, graphics, runtime]
}

pub fn summary(checks: &[CheckItem]) -> (Mark, &'static str) {
    let count = |mark| checks.iter().filter(|check| check.mark == mark).count();
    match (count(Mark::Problem), count(Mark::Note)) {
        (0, 0) => (Mark::Ok, "Ready to play"),
        (0, _) => (Mark::Note, "Ready to play"),
        _ => (Mark::Problem, "Not ready"),
    }
}
