//! Appended to the pinned host as a child of host.rs. Only the game's original
//! planes go through PengVIn. Morfin overlays stay at physical output size.
use super::Host;
use crate::{barriers, resource::HostTexture};
use pengvin_vk::vk::interop::{Presenter, Surface};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::{Direct3D12::ID3D12Resource, Dxgi::Common::DXGI_FORMAT};

#[derive(Default)]
struct State {
    stage: Option<Presenter>,
    failed: bool,
    submitted: u64,
    drawn: u64,
    material: Option<Surface>,
    mapped: u64,
}
pub(super) fn scene(
    host: &Host,
    shown: &HostTexture,
    over: &[(&HostTexture, DXGI_FORMAT, u32, u32)],
    [width, height]: [u32; 2],
    format: DXGI_FORMAT,
    frame: u64,
) -> Option<ID3D12Resource> {
    static REQUESTED: OnceLock<bool> = OnceLock::new();
    static STATE: Mutex<State> = Mutex::new(State {
        stage: None,
        failed: false,
        submitted: 0,
        drawn: 0,
        material: None,
        mapped: 0,
    });
    if !*REQUESTED.get_or_init(|| std::env::var("MORFIN_VK_COMPOSE").as_deref() == Ok("1"))
        || over.len() > 1
        || !matches!(format.0, 28 | 87)
    {
        return None;
    }
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if state.failed {
        return None;
    }
    let base = Surface {
        width,
        height,
        dxgi_format: format.0 as u32,
    };
    let mut shapes = [base; 2];
    if let Some(&(_, fmt, w, h)) = over.first() {
        if !matches!(fmt.0, 28 | 87) {
            return None;
        }
        shapes[1] = Surface {
            width: w,
            height: h,
            dxgi_format: fmt.0 as u32,
        };
    }
    let shapes = &shapes[..=over.len()];
    let sources = std::iter::once(shown).chain(over.iter().map(|p| p.0));
    for (source, shape) in sources.clone().zip(shapes) {
        // SAFETY: title references are retained throughout the present.
        let desc = unsafe { source.texture.GetDesc() };
        if desc.MipLevels != 1
            || desc.DepthOrArraySize != 1
            || desc.SampleDesc.Count != 1
            || desc.Width != u64::from(shape.width)
            || desc.Height != shape.height
            || super::swap_format(desc.Format).map(|f| f.0 as u32) != Some(shape.dxgi_format)
        {
            return None;
        }
    }
    let (packet, albedo) = if crate::rt::morfin_mesh::enabled() {
        crate::rt::morfin_mesh::take()
    } else {
        (None, None)
    };
    let update = albedo
        .as_ref()
        .is_some_and(|(s, _)| Some(*s) != state.material);
    if update || !state.stage.as_ref().is_some_and(|p| p.matches(shapes)) {
        if update {
            state.material = albedo.as_ref().map(|p| p.0);
        }
        state.stage.take();
        let result = if crate::rt::morfin_mesh::enabled() {
            let split = std::env::var("MORFIN_VK_WORLD").as_deref() == Ok("split");
            Presenter::with_world(&host.device, shapes, split, state.material).or_else(|e| {
                tracing::warn!(%e,"Morfin: live mesh unavailable, retaining normal composition");
                Presenter::new(&host.device, shapes)
            })
        } else {
            Presenter::new(&host.device, shapes)
        };
        let stage = match result {
            Ok(stage) => stage,
            Err(error) => {
                tracing::warn!(%error, "Morfin: Vulkan composition unavailable, using D3D12");
                state.failed = true;
                return None;
            }
        };
        tracing::info!(
            gpu = stage.adapter(),
            ?shapes,
            frame,
            "Morfin: PengVIn Vulkan SDR compositor ready"
        );
        state.stage = Some(stage);
    }
    let stage = state.stage.as_mut()?;
    let textured = albedo.is_some();
    static BARE: OnceLock<bool> = OnceLock::new();
    let bare = *BARE.get_or_init(|| std::env::var("MORFIN_VK_WORLD").as_deref() == Ok("normals"));
    let drawing = (textured || bare) && packet.is_some_and(|p| stage.queue_world(p, albedo));
    crate::draw::morfin_draw::present(stage);
    crate::draw::morfin_scene::present(&host.device, stage);
    let (mut read, mut restore) = barriers::bracket(shown, barriers::ACCESS_COPY_SOURCE);
    for plane in over {
        let (there, back) = barriers::bracket(plane.0, barriers::ACCESS_COPY_SOURCE);
        read.extend(there);
        restore.extend(back);
    }
    // SAFETY: Host::present holds the presentation lock. run_own_over_picture
    // orders the reader behind outstanding compute and graphics writers. The
    // output copy stays on the same direct queue and the flight owns the COM ref.
    let image = unsafe {
        stage.compose(
            &host.device,
            &host.queues[crate::queues::GRAPHICS],
            |list, inputs| {
                barriers::record_textures(list, &read);
                for (source, input) in sources.zip(inputs) {
                    list.CopyResource(input.texture(), &source.texture);
                }
                barriers::record_textures(list, &restore);
            },
            |list, fence, ready| host.run_own_over_picture(list, fence, ready),
        )
    };
    match image {
        Ok(output) => {
            state.submitted += 1;
            if drawing {
                state.drawn += 1;
                if textured {
                    state.mapped += 1;
                }
                if state.drawn == 1 || state.drawn % 300 == 0 {
                    tracing::info!(frame,drawn=state.drawn,mapped=state.mapped,material=?state.material,"Morfin: PengVIn Vulkan live mesh submitted");
                }
            }
            if state.submitted == 1 || state.submitted % 1800 == 0 {
                tracing::info!(
                    frame,
                    frames = state.submitted,
                    "Morfin: PengVIn Vulkan composition submitted"
                );
            }
            Some(output)
        }
        Err(error) => {
            // Never reuse a partially submitted timeline after a failure.
            tracing::warn!(%error, frame,"Morfin: Vulkan composition stopped, using D3D12");
            state.failed = true;
            None
        }
    }
}
