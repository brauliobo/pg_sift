//! Heap-probe batching/stream grouping and vacuum/write probe-hit sorting &
//! granule-run planning (`src/col/f2/heap_probe.c`, `src/col/f2/write.c`).

/// Mirror of `SiftPendDelRec` (`src/col/f2/del/pend.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PendDelRecC {
    pub tid: u64,
    pub xmax: u32,
    pub cmax: u32,
}

/// Mirror of `SiftProbeEntry` (`src/col/f2/heap_probe.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeEntryC {
    pub tid: u64,
    pub part_slot: u16,
    pub pad: [u8; 6],
}

/// Mirror of `SiftProbeDeadHit` (`src/col/f2/heap_probe.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ProbeDeadHitC {
    pub part_slot: u16,
    pub pad: [u8; 6],
    pub rec: PendDelRecC,
}

/// Contiguous run of dead hits belonging to one `part_slot`.
#[repr(C)]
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
    recs_out: &mut [PendDelRecC],
) -> Vec<ProbeSlotRunC> {
    hits.sort_unstable_by(|a, b| {
        a.part_slot
            .cmp(&b.part_slot)
            .then(a.rec.tid.cmp(&b.rec.tid))
    });
    let n = hits.len().min(recs_out.len());
    let mut runs = Vec::new();
    let mut s0 = 0usize;
    while s0 < n {
        let pslot = hits[s0].part_slot;
        let mut s1 = s0;
        while s1 < n && hits[s1].part_slot == pslot {
            recs_out[s1] = hits[s1].rec;
            s1 += 1;
        }
        runs.push(ProbeSlotRunC {
            part_slot: pslot,
            pad: 0,
            start: s0 as u32,
            count: (s1 - s0) as u32,
        });
        s0 = s1;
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
    let mut end = pos + 1;
    while end < entries.len() && ((entries[end].tid >> 16) as u32) == blk {
        end += 1;
    }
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
    while next < lim && entries[next].tid == tid {
        next += 1;
    }
    next
}

/// Packs `(tid, part_slot)` into a sortable `u64` (`sift_heap_probe_add`).
#[inline]
pub const fn probe_pack_entry(tid: u64, part_slot: u16) -> u64 {
    (tid << 16) | (part_slot as u64)
}

/// Unpacks `(tid, part_slot)` from a packed `u64`.
#[inline]
pub const fn probe_unpack_entry(packed: u64) -> (u64, u16) {
    (packed >> 16, packed as u16)
}

/// Encodes a packed `u64` into an order-preserving signed `i64` for PG tuplesort.
#[inline]
pub const fn probe_sort_key_i64(packed: u64) -> i64 {
    (packed ^ (1u64 << 63)) as i64
}

/// Decodes a tuplesort signed `i64` back to a packed `u64`.
#[inline]
pub const fn probe_unsort_key_i64(key: i64) -> u64 {
    (key as u64) ^ (1u64 << 63)
}

/// Coalesces consecutive non-skipped granules into scan runs of at most
/// `batch_granules` (`offer_part` in `write.c`).
#[repr(C)]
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
    while g < ng {
        if skip[g] {
            skipped += 1;
            g += 1;
            continue;
        }
        let mut n = 1usize;
        while n < max_run && g + n < ng && !skip[g + n] {
            n += 1;
        }
        runs.push(GranuleScanRunC {
            g0: g as u32,
            count: n as u32,
        });
        g += n;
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
