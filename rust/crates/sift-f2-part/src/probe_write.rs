//! Heap-probe batching/stream grouping and vacuum/write probe-hit sorting &
//! granule-run planning (`src/col/f2/heap_probe.c`, `src/col/f2/write.c`).

/// Mirror of `SiftPendDelRec` (`src/col/f2/del/pend.h`).
pub use sift_f2_wire::common::PendDelRec as PendDelRecC;

/// Mirror of `SiftProbeEntry` (`src/col/f2/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeEntryC {
    pub tid: u64,
    pub part_slot: u16,
    pub pad: [u8; 6],
}

/// Mirror of `SiftProbeDeadHit` (`src/col/f2/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeDeadHitC {
    pub part_slot: u16,
    pub pad: [u8; 6],
    pub rec: PendDelRecC,
}

/// Contiguous run of dead hits belonging to one `part_slot`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeSlotRunC {
    pub part_slot: u16,
    pub pad: u16,
    pub start: u32,
    pub count: u32,
}

/// Sorts `hits` by `(part_slot, rec.tid)`, copies their `PendDelRecC` records
/// into `recs_out`, and returns contiguous per-partition runs (`apply_probe_dead`).
pub fn sort_and_group_probe_hits(
    hits: &mut [ProbeDeadHitC],
    recs_dst: &mut [PendDelRecC],
) -> Vec<ProbeSlotRunC> {
    sift_host::sort::sort_unstable_by(&mut hits[..], &mut |a, b| {
        a.part_slot
            .cmp(&b.part_slot)
            .then(a.rec.tid.cmp(&b.rec.tid))
    });
    let n = hits.len().min(recs_dst.len());
    let mut runs = Vec::new();
    let mut s0 = 0usize;
    for grp in hits[..n].chunk_by(|a, b| a.part_slot == b.part_slot) {
        for (off, hit) in grp.iter().enumerate() {
            recs_dst[s0 + off] = hit.rec;
        }
        runs.push(ProbeSlotRunC {
            part_slot: grp[0].part_slot,
            pad: 0,
            start: s0 as u32,
            count: grp.len() as u32,
        });
        s0 += grp.len();
    }
    runs
}

/// Advances a `ProbeStreamState` cursor to the next contiguous heap block run
/// (`probe_stream_next` in `heap_probe.c`).
pub fn probe_stream_next_span(entries: &[ProbeEntryC], pos: usize) -> Option<(u32, usize, usize)> {
    if pos >= entries.len() {
        return None;
    }
    let blk = (entries[pos].tid >> 16) as u32;
    let start = pos;
    let end = start
        + 1
        + entries[start + 1..]
            .iter()
            .take_while(|e| ((e.tid >> 16) as u32) == blk)
            .count();
    Some((blk, start, end - start))
}

/// Returns the exclusive end index of consecutive entries sharing `entries[start].tid`.
pub fn probe_same_tid_end(entries: &[ProbeEntryC], start: usize, limit: usize) -> usize {
    let lim = limit.min(entries.len());
    if start >= lim {
        return start;
    }
    let tid = entries[start].tid;
    let mut next = start + 1;
    next += entries[next..lim]
        .iter()
        .take_while(|v| v.tid == tid)
        .count();
    next
}

/// Coalesces consecutive non-skipped granules into scan runs of at most
/// `batch_granules` (`offer_part` in `write.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleScanRunC {
    pub g0: u32,
    pub count: u32,
}

pub fn plan_granule_scan_runs(skip: &[bool], batch_granules: u32) -> (Vec<GranuleScanRunC>, u32) {
    let ng = skip.len();
    let max_run = batch_granules.max(1) as usize;
    let mut runs = Vec::new();
    let mut skipped = 0u32;
    let mut g = 0usize;
    for grp in skip[..ng].chunk_by(|a, b| a == b) {
        if grp[0] {
            skipped += grp.len() as u32;
            g += grp.len();
            continue;
        }
        for chunk in grp.chunks(max_run) {
            runs.push(GranuleScanRunC {
                g0: g as u32,
                count: chunk.len() as u32,
            });
            g += chunk.len();
        }
    }
    (runs, skipped)
}

/// Decides whether concurrent scope validation should defer L0 slab flushes
/// (`sift_f2_try_settled_manifest` in `write.c`).
#[inline]
pub const fn cic_should_defer_slabs(slab_rows: u64, overlay_rows: u64) -> bool {
    slab_rows > 0 && slab_rows.saturating_mul(100) < overlay_rows.saturating_mul(80)
}

/// Decides whether `offer_part` should submit surviving rows of a part to heap probing.
#[inline]
pub const fn should_probe_part(
    has_probe: bool,
    probe_all: bool,
    level: u8,
    flags: u16,
    built_flag: u16,
    max_part_level: u8,
) -> bool {
    has_probe
        && (probe_all || (level > 0 && ((flags & built_flag) != 0 || level >= max_part_level)))
}
