use super::super::object_store::catalog::History;
use super::super::objects::warm;
use super::*;

type Past = HashMap<[u8; 32], History>;
pub(super) const ESSENTIAL: &str = "essential-v1";
const STARTUP: usize = 768;

fn early(index: usize, past: Option<&History>) -> bool {
    index < STARTUP || past.is_some_and(|p| p.phase <= 1 || (p.phase == 2 && (p.runs >= 2 || p.waits >= 16_000)))
}

pub(super) fn essentials(uses: &mut Vec<Use>, history: &Past) {
    let mut index = 0;
    uses.retain(|u| {
        let keep = early(index, history.get(&u.key));
        index += 1;
        keep
    });
}

pub(super) fn priorities(
    uses: &[Use],
    jobs: &[Option<Job>],
    history: &Past,
    costs: &HashMap<[u8; 32], u64>,
) -> HashMap<Job, (u8, u64)> {
    let mut result = HashMap::new();
    for (index, (u, job)) in uses.iter().zip(jobs).enumerate() {
        let Some(job) = job else { continue };
        let past = history.get(&u.key);
        let tier = u8::from(!early(index, past));
        let score = past
            .copied()
            .unwrap_or_default()
            .priority(costs.get(&u.key).copied().unwrap_or_default());
        let entry = result.entry(*job).or_insert((tier, score));
        entry.0 = entry.0.min(tier);
        entry.1 = entry.1.max(score);
    }
    result
}

pub(in crate::d3d12x) fn continue_when_idle(game: &Path) -> Result<(), String> {
    let Some(vk) = super::super::backend::initialized().filter(|v| v.keeps_objects()) else {
        return Ok(());
    };
    let Some(catalog) = vk.object_store.catalog.as_ref() else {
        return Ok(());
    };
    let (mut uses, _, _) = first_use::uses();
    let history = catalog.history();
    let support = crate::vk::image::format_support();
    let mut known = HashSet::new();
    uses.retain(|u| known.insert(u.key));
    for u in &mut uses {
        u.targets = first_use::host_targets(u.targets, support);
    }
    warm::yield_to_title();
    let db = Shipped::open(game)?;
    let roots = first_use::roots();
    let (graphics, compute) = sources(&db)?;
    let mut by_source = HashMap::new();
    for (i, entry) in compute.into_iter().enumerate() {
        if let Ok(key) = entry
            && roots.contains_key(&key)
        {
            by_source.entry(key).or_insert(Job::Compute(i, false));
        }
    }
    for (i, entry) in graphics.into_iter().enumerate() {
        if let Ok(key) = entry {
            by_source.entry(key).or_insert(Job::Graphics(i));
        }
    }
    let origins = first_use::origins();
    let bvh = BTreeMap::new();
    let (mut jobs, use_jobs, _) = plan_jobs(&uses, &by_source, &origins, &bvh, false);
    let costs = catalog.costs();
    let priority = priorities(&uses, &use_jobs, &history, &costs);
    jobs.sort_by_key(|job| {
        priority
            .get(job)
            .map_or((2, Reverse(0)), |(tier, score)| (*tier, Reverse(*score)))
    });
    let programs = Programs::new(db, roots, by_source, uses, origins, bvh);
    let blocked = catalog.blocked();
    let mut built = HashSet::new();
    let mut total = 0;
    for job in jobs {
        warm::yield_to_title();
        if !vk.keeps_objects() {
            break;
        }
        if let Job::Use(i) = job
            && catalog.covered(&programs.uses[i].key)
        {
            continue;
        }
        let Ok(ready) = prepare(&programs, job) else { continue };
        let Some(key) = ready.key() else { continue };
        if let Ready::Compute(cs, counted) = &ready
            && super::super::backend::shader_target().nvidia_shapes
        {
            let input = pipeline::compute_stage_input(vk, cs, *counted);
            if vk.planned_compute_family(&input.key())
                || vk
                    .stored_merged(&input.key())
                    .is_some_and(|(translation, _)| vk.object_is_stored(&StageInput { translation, ..input }.key()))
            {
                continue;
            }
        }
        if !built.insert(key) || catalog.covered(&key) || blocked.contains_key(&key) {
            continue;
        }
        if classify_job(&programs, job).weight == JobWeight::Heavy && warm::available() < (6 << 30) {
            continue;
        }
        warm::yield_to_title();
        if !catalog.pending(&key) {
            continue;
        }
        let start = Instant::now();
        let ((result, refusal), objects, _) = super::super::object_store::catalog::recording(|| ready.build());
        let status = Outcome::of(result, refusal.as_ref());
        catalog.job(&key, &objects, start.elapsed().as_micros() as u64, status);
        total += 1;
    }
    tracing::info!(total, "background shader preparation finished");
    Ok(())
}
