//! Compare detail tiers at the same camera position without rewriting the
//! player's settings. Only active for explicit scenery capture sessions.
use super::{Opt, Ordering, QUEUED, get, parse, state};
use std::sync::OnceLock;

const FIELDS: [&str; 5] = [
    "tree_quality",
    "imposter_quality",
    "lod_scale",
    "small_cull_threshold",
    "grass_lod",
];
static STARTED: OnceLock<bool> = OnceLock::new();

pub(super) fn active() -> bool {
    STARTED.get().copied().unwrap_or(false)
}

pub(super) fn start() {
    STARTED.get_or_init(|| {
        let Some(folder) = std::env::var_os("MORFIN_CAPTURE").map(std::path::PathBuf::from) else {
            return false;
        };
        if std::env::var("MORFIN_SCENERY_TEST").as_deref() != Ok("1") {
            return false;
        }
        let path = folder.join("scenery.txt");
        std::thread::Builder::new()
            .name("scenery-test".into())
            .spawn(move || {
                let mut last = String::new();
                loop {
                    std::thread::sleep(std::time::Duration::from_millis(250));
                    let Ok(text) = std::fs::read_to_string(&path) else {
                        continue;
                    };
                    if text == last {
                        continue;
                    }
                    let mut guard = state();
                    let Some(s) = guard.as_mut() else { continue };
                    if !s.applied || !s.live || QUEUED.load(Ordering::Acquire) {
                        continue;
                    }
                    if queue(&mut s.opts, text.trim()) {
                        QUEUED.store(true, Ordering::Release);
                    } else {
                        tracing::warn!("invalid scenery comparison setting");
                    }
                    last = text;
                }
            })
            .is_ok()
    });
}

fn queue(opts: &mut [Opt], request: &str) -> bool {
    let mut changes = Vec::new();
    for line in request.lines() {
        let Some((key, value)) = line.split_once('=') else {
            return false;
        };
        if !FIELDS.contains(&key) {
            return false;
        }
        let Some(i) = opts
            .iter()
            .position(|o| o.def.key == key && o.env.is_none() && o.title.is_some())
        else {
            return false;
        };
        let Some(pick) = parse(opts[i].def, value) else {
            return false;
        };
        changes.push((i, pick));
    }
    for opt in opts
        .iter_mut()
        .filter(|o| FIELDS.contains(&o.def.key) && o.env.is_none())
    {
        opt.queued = Some(opt.wanted);
    }
    for (i, pick) in changes {
        opts[i].queued = Some(pick);
    }
    true
}

/// Safety: caller holds a readable title settings block for the entire call.
pub(super) unsafe fn report(block: *mut u8, opts: &[Opt]) {
    let mut fields = Vec::new();
    for o in opts
        .iter()
        .filter(|o| FIELDS.contains(&o.def.key) || o.def.key.starts_with("tex_lod_scale_slod"))
    {
        // SAFETY: validated field within the caller's settings block.
        if let (Some(base), Some(now)) = (o.title, unsafe { get(block, o.def.target) }) {
            fields.push(format!("{}={base:.2}->{now:.2}", o.def.key));
        }
    }
    println!(
        "scenery        frame {} {}",
        morfin_gpu::frame::current(),
        fields.join(" ")
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparison_is_atomic_and_restores_file_choices() {
        let mut opts: Vec<_> = super::super::SETTINGS
            .iter()
            .filter(|d| FIELDS.contains(&d.key))
            .map(|def| Opt {
                def,
                wanted: Some(1),
                running: Some(1),
                queued: None,
                title: Some(0.0),
                env: None,
            })
            .collect();
        assert!(!queue(&mut opts, "lod_scale=1.5\nframe_generation=off"));
        assert!(!queue(&mut opts, "imposter_quality=oops"));
        assert!(opts.iter().all(|o| o.queued.is_none()));
        assert!(queue(
            &mut opts,
            "tree_quality=medium\nimposter_quality=high\ngrass_lod=1.5"
        ));
        let grass = opts.iter().find(|o| o.def.key == "grass_lod").unwrap();
        assert_eq!(
            grass.def.choices[grass.queued.flatten().unwrap()].value,
            1.5
        );
        let imp = opts
            .iter()
            .find(|o| o.def.key == "imposter_quality")
            .unwrap();
        assert_eq!(imp.queued, Some(Some(2)));
        assert!(queue(&mut opts, ""));
        assert!(opts.iter().all(|o| o.queued == Some(o.wanted)));
    }
}
