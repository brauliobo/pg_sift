use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::col_delta_types::{CSiftColDeltaMove, CSiftColDeltaRecs};
use crate::ffi_guard;

use super::super::col_delta_core::{CSiftColDeltaChain, CSiftColDeltaPageData};
use super::super::{
    SIFT_FIB64, page_get_used, r3_alloc, sift_fmix64, sift_r3_current_mcxt, sift_r3_pfree,
    sift_tid_block_bit,
};
use super::*;

/* ---- remap map ---- */

#[inline]
fn slot_cmp(a: &CSiftCdRemap, b: &CSiftCdRemap) -> Ordering {
    a.part_gen
        .cmp(&b.part_gen)
        .then_with(|| a.granule_id.cmp(&b.granule_id))
        .then_with(|| a.row.cmp(&b.row))
}

#[inline]
fn new_cmp(a: &CSiftCdRemap, b: &CSiftCdRemap) -> Ordering {
    a.new_tid.cmp(&b.new_tid).then_with(|| a.seq.cmp(&b.seq))
}

#[inline]
fn slot_home(ht_mask: u32, part_gen: u64, granule_id: u32, row: u16) -> u32 {
    let key = part_gen
        .wrapping_mul(SIFT_FIB64)
        .wrapping_add((u64::from(granule_id) << 16) | u64::from(row));
    (sift_fmix64(key) as u32) & ht_mask
}

#[inline]
const fn new_home(ht_mask: u32, tid: u64) -> u32 {
    (sift_fmix64(tid) as u32) & ht_mask
}

#[inline]
fn summary_add(s: &mut CSiftCdSummary, r: &CSiftCdRemap, at: c_int) {
    let blk = (r.new_tid >> 16) as u32;
    if s.n == 0 {
        *s = CSiftCdSummary {
            part_gen: r.part_gen,
            granule_id: s.granule_id,
            blk_min: blk,
            blk_max: blk,
            blk_bloom: 0,
            first: at,
            n: 0,
        };
    }
    s.blk_min = s.blk_min.min(blk);
    s.blk_max = s.blk_max.max(blk);
    s.blk_bloom |= sift_tid_block_bit(r.new_tid);
    s.n += 1;
}

unsafe fn remap_index(m: &mut CSiftCdRemapMap) -> Result<(), SiftError> {
    let n = m.n as usize;
    // SAFETY: allocates `parts` and `grans` summary arrays in CurrentMemoryContext and reads `m.slot[0..n]`.
    let (slots, parts, grans) = unsafe {
        let cx = sift_r3_current_mcxt();
        m.parts = r3_alloc(cx, n * size_of::<CSiftCdSummary>(), false, false)?.cast();
        m.grans = r3_alloc(cx, n * size_of::<CSiftCdSummary>(), false, false)?.cast();
        (
            slice::from_raw_parts(m.slot, n),
            slice::from_raw_parts_mut(m.parts, n),
            slice::from_raw_parts_mut(m.grans, n),
        )
    };
    for (i, r) in slots.iter().enumerate() {
        if m.nparts == 0 || parts[(m.nparts - 1) as usize].part_gen != r.part_gen {
            parts[m.nparts as usize] = CSiftCdSummary::default();
            m.nparts += 1;
        }
        if m.ngrans == 0
            || grans[(m.ngrans - 1) as usize].part_gen != r.part_gen
            || grans[(m.ngrans - 1) as usize].granule_id != r.granule_id
        {
            grans[m.ngrans as usize] = CSiftCdSummary {
                granule_id: r.granule_id,
                ..CSiftCdSummary::default()
            };
            m.ngrans += 1;
        }
        summary_add(&mut parts[(m.nparts - 1) as usize], r, i as c_int);
        summary_add(&mut grans[(m.ngrans - 1) as usize], r, i as c_int);
    }
    if m.n <= SIFT_CD_REMAP_HASH_MIN {
        return Ok(());
    }
    let mut cap = 64u32;
    while cap < 2 * (m.n as u32) {
        cap *= 2;
    }
    m.ht_mask = cap - 1;
    // SAFETY: allocates zeroed hash tables and reads `m.by_new[0..n]`.
    let (slot_ht, new_ht, by_new) = unsafe {
        let cx = sift_r3_current_mcxt();
        m.slot_ht = r3_alloc(cx, (cap as usize) * size_of::<u32>(), true, false)?.cast();
        m.new_ht = r3_alloc(cx, (cap as usize) * size_of::<u32>(), true, false)?.cast();
        (
            slice::from_raw_parts_mut(m.slot_ht, cap as usize),
            slice::from_raw_parts_mut(m.new_ht, cap as usize),
            slice::from_raw_parts(m.by_new, n),
        )
    };
    for (i, (sr, nr)) in slots.iter().zip(by_new).enumerate() {
        let mut h = slot_home(m.ht_mask, sr.part_gen, sr.granule_id, sr.row);
        while slot_ht[h as usize] != 0 {
            h = (h + 1) & m.ht_mask;
        }
        slot_ht[h as usize] = (i + 1) as u32;
        let mut h2 = new_home(m.ht_mask, nr.new_tid);
        while new_ht[h2 as usize] != 0 {
            h2 = (h2 + 1) & m.ht_mask;
        }
        new_ht[h2 as usize] = (i + 1) as u32;
    }
    Ok(())
}

/// FFI entrypoint for `sift_cd_remap_build`.
///
/// # Safety
/// `chain`, `ops`, `out` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_cd_remap_build(
    chain: *const CSiftColDeltaChain,
    ops: *const c_void,
    out: *mut *mut CSiftCdRemapMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ch = unsafe { &*chain };
        let mut v: Vec<CSiftCdRemap> = Vec::new();
        let mut seq = 0u32;
        let mut recs = Box::<CSiftColDeltaRecs>::new_uninit();
        for i in 0..ch.npages as usize {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let page_ptr = unsafe { ch.arena.add(i * BLCKSZ) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let buf = unsafe { &*page_ptr.cast::<[u8; BLCKSZ]>() };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let first = unsafe {
                buf.as_ptr()
                    .add(SIFT_PAGE_DATA_OFFSET + size_of::<CSiftColDeltaPageData>())
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let end = unsafe {
                buf.as_ptr()
                    .add(SIFT_PAGE_DATA_OFFSET + page_get_used(buf) as usize)
            };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_col_delta_recs_init_hdrs(recs.as_mut_ptr(), first, end) };
            // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
            let recs_ref = unsafe { recs.assume_init_mut() };
            let mut rec: *const u8 = ptr::null();
            let mut h = SiftColDeltaEntryHdr::default();
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            while unsafe { sift_col_delta_recs_next(recs_ref, &mut rec, &mut h) } {
                let mut mv = CSiftColDeltaMove::default();
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                if unsafe { sift_col_delta_decode_move(recs_ref, rec, &h, &mut mv) } {
                    let mut vis = false;
                    crate::guard::host_try(|eb| {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe { sift_r3_cd_ops_visible_try(ops, h.xmin, h.cid, &mut vis, eb) }
                    })?;
                    if vis {
                        v.push(CSiftCdRemap {
                            part_gen: mv.part_gen,
                            granule_id: mv.granule_id,
                            row: mv.row_ordinal,
                            new_tid: mv.new_tid,
                            seq,
                        });
                    }
                }
                seq = seq.wrapping_add(1);
            }
        }
        if v.is_empty() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = ptr::null_mut() };
            return Ok(());
        }
        v.sort_unstable_by(|a, b| slot_cmp(a, b).then_with(|| a.seq.cmp(&b.seq)));
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let cx = unsafe { sift_r3_current_mcxt() };
        let map_ptr: *mut CSiftCdRemapMap =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { r3_alloc(cx, size_of::<CSiftCdRemapMap>(), true, false)?.cast() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let map = unsafe { &mut *map_ptr };
        map.slot =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { r3_alloc(cx, v.len() * size_of::<CSiftCdRemap>(), false, false)?.cast() };
        let mut m = 0usize;
        for i in 0..v.len() {
            if i + 1 == v.len() || slot_cmp(&v[i], &v[i + 1]) != Ordering::Equal {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *map.slot.add(m) = v[i] };
                m += 1;
            }
        }
        map.n = m as c_int;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        map.by_new = unsafe { r3_alloc(cx, m * size_of::<CSiftCdRemap>(), false, false)?.cast() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            ptr::copy_nonoverlapping(map.slot, map.by_new, m);
            slice::from_raw_parts_mut(map.by_new, m).sort_unstable_by(new_cmp);
            remap_index(map)?;
            *out = map_ptr;
        }
        Ok(())
    })
}

/// Direct C-ABI export replacing `sift_cd_remap_free`.
///
/// # Safety
/// `m` must be null or a valid `CSiftCdRemapMap`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cd_remap_free(m: *mut CSiftCdRemapMap) {
    if m.is_null() {
        return;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let map = unsafe { &*m };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_r3_pfree(map.slot.cast());
        sift_r3_pfree(map.by_new.cast());
        sift_r3_pfree(map.parts.cast());
        sift_r3_pfree(map.grans.cast());
        if !map.slot_ht.is_null() {
            sift_r3_pfree(map.slot_ht.cast());
            sift_r3_pfree(map.new_ht.cast());
        }
        sift_r3_pfree(m.cast());
    }
}

/// Direct C-ABI export replacing `sift_cd_remap_by_new`.
///
/// # Safety
/// `m` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cd_remap_by_new(
    m: *const CSiftCdRemapMap,
    tid: u64,
) -> *const CSiftCdRemap {
    // SAFETY: caller passes null or a valid `CSiftCdRemapMap`.
    let Some(map) = (unsafe { m.as_ref() }) else {
        return ptr::null();
    };
    // SAFETY: `map.by_new` holds `map.n` valid entries.
    let by_new = unsafe { slice::from_raw_parts(map.by_new, map.n as usize) };
    if map.new_ht.is_null() {
        let a = by_new.partition_point(|r| r.new_tid <= tid);
        return if a > 0 && by_new[a - 1].new_tid == tid {
            ptr::from_ref(&by_new[a - 1])
        } else {
            ptr::null()
        };
    }
    // SAFETY: `map.new_ht` holds `map.ht_mask + 1` valid u32 slots.
    let new_ht = unsafe { slice::from_raw_parts(map.new_ht, (map.ht_mask as usize) + 1) };
    let mut latest: *const CSiftCdRemap = ptr::null();
    let mut h = new_home(map.ht_mask, tid);
    loop {
        let entry = new_ht[h as usize];
        if entry == 0 {
            break;
        }
        let cand = &by_new[(entry - 1) as usize];
        if cand.new_tid == tid {
            latest = ptr::from_ref(cand);
        }
        h = (h + 1) & map.ht_mask;
    }
    latest
}

/// Direct C-ABI export replacing `sift_cd_remap_new_tid`.
///
/// # Safety
/// `m` must be null or valid.
pub(crate) unsafe fn sift_cd_remap_new_tid(
    m: *const CSiftCdRemapMap,
    part_gen: u64,
    granule_id: u32,
    row: u16,
) -> u64 {
    // SAFETY: caller passes null or a valid `CSiftCdRemapMap`.
    let Some(map) = (unsafe { m.as_ref() }) else {
        return 0;
    };
    // SAFETY: `map.slot` holds `map.n` valid entries.
    let slots = unsafe { slice::from_raw_parts(map.slot, map.n as usize) };
    let key = CSiftCdRemap {
        part_gen,
        granule_id,
        row,
        new_tid: 0,
        seq: 0,
    };
    if !map.slot_ht.is_null() {
        // SAFETY: `map.slot_ht` holds `map.ht_mask + 1` valid u32 slots.
        let slot_ht = unsafe { slice::from_raw_parts(map.slot_ht, (map.ht_mask as usize) + 1) };
        let mut h = slot_home(map.ht_mask, part_gen, granule_id, row);
        loop {
            let entry = slot_ht[h as usize];
            if entry == 0 {
                return 0;
            }
            let cand = &slots[(entry - 1) as usize];
            if slot_cmp(cand, &key) == Ordering::Equal {
                return cand.new_tid;
            }
            h = (h + 1) & map.ht_mask;
        }
    }
    let a = slots.partition_point(|r| slot_cmp(r, &key) == Ordering::Less);
    if a < slots.len() && slot_cmp(&slots[a], &key) == Ordering::Equal {
        slots[a].new_tid
    } else {
        0
    }
}

/// Direct C-ABI export replacing `sift_cd_remap_supersedes`.
///
/// # Safety
/// `m` must be null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cd_remap_supersedes(
    m: *const CSiftCdRemapMap,
    part_gen: u64,
    granule_id: u32,
    row: u16,
    raw_tid: u64,
) -> bool {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let now = unsafe { sift_cd_remap_new_tid(m, part_gen, granule_id, row) };
    now != 0 && now != raw_tid
}

fn summary_find_slice(
    summaries: &[CSiftCdSummary],
    part_gen: u64,
    granule_id: u32,
) -> Option<&CSiftCdSummary> {
    let a = summaries.partition_point(|s| {
        s.part_gen < part_gen || (s.part_gen == part_gen && s.granule_id < granule_id)
    });
    summaries
        .get(a)
        .filter(|s| s.part_gen == part_gen && s.granule_id == granule_id)
}

unsafe fn summed_in_dirty(
    m: &CSiftCdRemapMap,
    s: Option<&CSiftCdSummary>,
    ds: *const c_void,
) -> bool {
    let Some(sr) = s else {
        return false;
    };
    // SAFETY: `m.slot` holds `m.n` valid entries and `ds` is a valid dirty-set pointer.
    unsafe {
        if !sift_vm_dirty_overlaps_bloom(ds.cast(), sr.blk_min, sr.blk_max, sr.blk_bloom) {
            return false;
        }
        let slots = slice::from_raw_parts(m.slot, m.n as usize);
        slots[sr.first as usize..(sr.first + sr.n) as usize]
            .iter()
            .any(|r| {
                let blk = (r.new_tid >> 16) as u32;
                sift_vm_dirty_overlaps(ds.cast(), blk, blk)
            })
    }
}

/// Direct C-ABI export replacing `sift_cd_remap_part_in_dirty`.
///
/// # Safety
/// `m` must be null or valid; `ds` valid when `m` is non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cd_remap_part_in_dirty(
    m: *const CSiftCdRemapMap,
    part_gen: u64,
    ds: *const c_void,
) -> bool {
    // SAFETY: caller passes null or a valid `CSiftCdRemapMap` and valid `ds`.
    unsafe {
        let Some(map) = m.as_ref() else {
            return false;
        };
        let parts = slice::from_raw_parts(map.parts, map.nparts as usize);
        summed_in_dirty(map, summary_find_slice(parts, part_gen, 0), ds)
    }
}

/// Direct C-ABI export replacing `sift_cd_remap_granule_in_dirty`.
///
/// # Safety
/// `m` must be null or valid; `ds` valid when `m` is non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cd_remap_granule_in_dirty(
    m: *const CSiftCdRemapMap,
    part_gen: u64,
    granule_id: u32,
    ds: *const c_void,
) -> bool {
    // SAFETY: caller passes null or a valid `CSiftCdRemapMap` and valid `ds`.
    unsafe {
        let Some(map) = m.as_ref() else {
            return false;
        };
        let grans = slice::from_raw_parts(map.grans, map.ngrans as usize);
        summed_in_dirty(map, summary_find_slice(grans, part_gen, granule_id), ds)
    }
}

/// Direct C-ABI export replacing `sift_cd_remap_cursor_init`.
///
/// # Safety
/// `cur` must be writable; `rm` null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cd_remap_cursor_init(
    cur: *mut CSiftCdRemapCursor,
    rm: *const CSiftCdRemapMap,
    part_gen: u64,
    granule_id: u32,
) {
    // SAFETY: caller passes writable `cur` and null or valid `rm`.
    unsafe {
        let (pos, end) = rm
            .as_ref()
            .and_then(|map| {
                let grans = slice::from_raw_parts(map.grans, map.ngrans as usize);
                summary_find_slice(grans, part_gen, granule_id)
            })
            .map_or((0, 0), |sr| (sr.first, sr.first + sr.n));
        *cur = CSiftCdRemapCursor { rm, pos, end };
    }
}

/// Direct C-ABI export replacing `sift_cd_remap_part_cursor_init`.
///
/// # Safety
/// `cur` must be writable; `rm` null or valid.
pub(crate) unsafe fn sift_cd_remap_part_cursor_init(
    cur: *mut CSiftCdRemapCursor,
    rm: *const CSiftCdRemapMap,
    part_gen: u64,
) {
    // SAFETY: caller passes writable `cur` and null or valid `rm`.
    unsafe {
        let (pos, end) = rm
            .as_ref()
            .and_then(|map| {
                let parts = slice::from_raw_parts(map.parts, map.nparts as usize);
                summary_find_slice(parts, part_gen, 0)
            })
            .map_or((0, 0), |sr| (sr.first, sr.first + sr.n));
        *cur = CSiftCdRemapCursor { rm, pos, end };
    }
}

/// Direct C-ABI export replacing `sift_cd_remap_cursor_new_tid`.
///
/// # Safety
/// `cur` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cd_remap_cursor_new_tid(
    cur: *mut CSiftCdRemapCursor,
    row: u16,
) -> u64 {
    // SAFETY: `cur` is valid and when `pos < end`, `cur.rm` points to a valid map with `slot[0..n]`.
    let (c, slots) = unsafe {
        let c = &mut *cur;
        if c.pos >= c.end || c.rm.is_null() {
            return 0;
        }
        let map = &*c.rm;
        (c, slice::from_raw_parts(map.slot, map.n as usize))
    };
    while c.pos < c.end && slots[c.pos as usize].row < row {
        c.pos += 1;
    }
    if c.pos < c.end && slots[c.pos as usize].row == row {
        slots[c.pos as usize].new_tid
    } else {
        0
    }
}
