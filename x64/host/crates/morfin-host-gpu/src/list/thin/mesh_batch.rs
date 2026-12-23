//! D3D12 counterpart to the read-only runs in d3d12x/list/commands.rs.
//! Cache only the immutable buffer shape. Read counters and bind the current
//! material for every draw. Combine GPU calls only for adjacent uncounted
//! records with no state commands between them. No argument copy or CPU map.
use super::{Recorded, This, plain_op};
use crate::indirect::{Buffer, records};
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering::Relaxed},
};

const MESH: u32 = 10;
static DRAWS: AtomicU64 = AtomicU64::new(0);
static REUSED: AtomicU64 = AtomicU64::new(0);
static SAVED: AtomicU64 = AtomicU64::new(0);

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        !cfg!(feature = "diagnostics")
            && std::env::var("MORFIN_MESH_BATCH").as_deref() == Ok("1")
            && !crate::draw::morfin_draw::handoff::active()
    })
}

#[derive(Default)]
pub(super) struct Run {
    stream: Option<Stream>,
    draws: u64,
    reused: u64,
    saved: u64,
}

impl Drop for Run {
    fn drop(&mut self) {
        if self.draws == 0 {
            return;
        }
        REUSED.fetch_add(self.reused, Relaxed);
        SAVED.fetch_add(self.saved, Relaxed);
        let total = DRAWS.fetch_add(self.draws, Relaxed);
        if total / 1_000_000 != (total + self.draws) / 1_000_000 {
            tracing::info!(
                draws = total + self.draws,
                reused = REUSED.load(Relaxed),
                merged = SAVED.load(Relaxed),
                "D3D12 mesh batches"
            );
        }
    }
}

#[derive(Clone, Copy)]
struct Stream {
    signature: u64,
    resource: u64,
    stride: u32,
    buffer: Buffer,
}

fn buffer(resource: u64, offset: u64) -> Option<Buffer> {
    let (base, width) = crate::resource::buffer_bytes(resource as This)?;
    Some(Buffer {
        base: base as u64,
        width,
        offset,
    })
}

impl Stream {
    fn open(w: &[u64]) -> Option<Self> {
        let (stride, [[MESH, ..]]) = crate::signature::layout(w[0] as This)? else {
            return None;
        };
        Some(Self {
            signature: w[0],
            resource: w[2],
            stride,
            buffer: buffer(w[2], 0)?,
        })
    }

    fn accepts(&self, w: &[u64]) -> bool {
        w.len() == 6 && self.signature == w[0] && self.resource == w[2]
    }

    fn extend(&self, at: u64, count: u32, next: &[u64]) -> Option<u32> {
        if !self.accepts(next)
            || next[4] != 0
            || next[1] == 0
            || at.checked_add(u64::from(count) * u64::from(self.stride))? != next[3]
        {
            return None;
        }
        let n = count.checked_add(u32::try_from(next[1]).ok()?)?;
        records(
            (MESH, self.stride, n),
            Buffer {
                offset: at,
                ..self.buffer
            },
            None,
        )?;
        Some(n)
    }
}

impl Run {
    pub(super) fn record<'a>(
        &mut self,
        back: &mut Recorded,
        w: &[u64],
        iter: &mut (impl Iterator<Item = (u64, &'a [u64])> + Clone),
        calls: u64,
    ) -> Option<u64> {
        if w.len() != 6 || w[1] == 0 {
            return None;
        }
        let reused = self.stream.is_some_and(|s| s.accepts(w));
        if !reused {
            self.stream = Stream::open(w);
        }
        let s = self.stream?;
        let host = back.host.as_ref()?;
        let counter = if w[4] == 0 {
            None
        } else {
            Some(buffer(w[4], w[5])?)
        };
        let mut count = u32::try_from(w[1]).ok()?;
        let mut extra = 0;
        // Never cross the translator's cancellation check or a query.
        if counter.is_none() && calls % 64 != 63 {
            let mut probe = iter.clone();
            while extra < 63 - calls % 64 {
                let Some((plain_op::EXECUTE_INDIRECT, next)) = probe.next() else {
                    break;
                };
                let Some(n) = s.extend(w[3], count, next) else {
                    break;
                };
                if extra == 0 && (host.queries().open() || !back.state.can_batch_mesh()) {
                    break;
                }
                count = n;
                extra += 1;
            }
        }
        let spec = (MESH, s.stride, count);
        let args = records(
            spec,
            Buffer {
                offset: w[3],
                ..s.buffer
            },
            counter,
        )?;
        // Consume the suffix only on success. A refused combined range falls
        // back to the original calls with their own individual bounds.
        let ran = back.state.execute_indirect(host, spec, args);
        if !ran {
            if extra != 0 {
                return None;
            }
            back.state.queried(host, false);
            let sig = w[0] as This;
            let (_, layout) = crate::signature::layout(sig)?;
            super::super::indirect_dropped(
                sig,
                s.stride,
                layout,
                count,
                Some(Buffer {
                    offset: w[3],
                    ..s.buffer
                }),
                w[3],
                counter.is_some(),
            );
            return Some(0);
        }
        back.state.queried(host, true);
        for _ in 0..extra {
            iter.next();
        }
        self.draws += 1 + extra;
        self.reused += u64::from(reused) + extra;
        self.saved += extra;
        Some(extra)
    }
}

#[test]
fn mesh_batch_requires_adjacent_whole_records() {
    let s = Stream {
        signature: 1,
        resource: 2,
        stride: 16,
        buffer: Buffer {
            base: 64,
            width: 80,
            offset: 0,
        },
    };
    let next = [1, 2, 2, 48, 0, 0];
    assert_eq!(s.extend(16, 2, &next), Some(4));
    for (i, val) in [
        (0, 3),
        (1, 3),
        (2, 4),
        (3, 44),
        (3, 52),
        (4, 5),
        (1, 0),
        (1, u64::MAX),
    ] {
        let mut altered = next;
        altered[i] = val;
        assert_eq!(s.extend(16, 2, &altered), None);
    }
    assert_eq!(s.extend(u64::MAX, 2, &next), None);
    assert_eq!(s.extend(16, 2, &next[..4]), None);
}
