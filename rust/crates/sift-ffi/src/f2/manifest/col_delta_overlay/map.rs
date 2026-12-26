use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::c_host::sift_host_check_interrupts;
use crate::f2::manifest::col_delta_types::CSiftColDeltaPatch;
use crate::ffi_guard;

use super::super::col_delta_core::{
    CSiftColDeltaChain, CSiftColDeltaPageData, cd_att_bit, cd_part_bit, sift_col_delta_chain_free,
};
pub(super) use super::super::col_delta_idx::patch_next;
use super::super::{
    err_from_buf, page_get_used, r3_alloc, r3_realloc, sift_r3_current_mcxt, sift_r3_pfree,
};
use super::*;

fn latest_only(v: &mut [Collected]) -> usize {
    let n = v.len();
    if n == 0 {
        return 0;
    }
    let cmp = |a: &Collected, b: &Collected| {
        cell_cmp(a.granule, &a.p, b.granule, &b.p).then_with(|| a.seq.cmp(&b.seq))
    };
    let mut sorted = true;
    for i in 1..n {
        if cmp(&v[i - 1], &v[i]) == Ordering::Greater {
            sorted = false;
            break;
        }
    }
    if !sorted {
        v.sort_unstable_by(cmp);
    }
    let mut kept = 0usize;
    for i in 0..n {
        if kept > 0
            && cell_cmp(v[kept - 1].granule, &v[kept - 1].p, v[i].granule, &v[i].p)
                == Ordering::Equal
        {
            v[kept - 1] = v[i];
        } else {
            v[kept] = v[i];
            kept += 1;
        }
    }
    kept
}

unsafe fn own_strings(m: &mut CSiftColDeltaPartMap) -> Result<(), SiftError> {
    if m.npatches == 0 {
        return Ok(());
    }
    // SAFETY: `m.patch_pool` holds `m.npatches` valid initialized patches.
    let patches = unsafe { slice::from_raw_parts_mut(m.patch_pool, m.npatches as usize) };
    let total: usize = patches
        .iter()
        .filter(|p| is_string(p))
        .map(|p| p.vlen as usize)
        .sum();
    if total == 0 {
        return Ok(());
    }
    // SAFETY: allocates huge string pool in CurrentMemoryContext.
    m.strpool = unsafe { r3_alloc(sift_r3_current_mcxt(), total, false, true)? };
    // SAFETY: `m.strpool` is newly allocated with `total` writable bytes.
    let dst_pool = unsafe { slice::from_raw_parts_mut(m.strpool, total) };
    let mut at = 0usize;
    for p in patches {
        if !is_string(p) {
            continue;
        }
        let len = p.vlen as usize;
        if len > 0 {
            // SAFETY: `p.val` points to `len` readable string bytes.
            let src = unsafe { slice::from_raw_parts(p.val_bits as usize as *const u8, len) };
            dst_pool[at..at + len].copy_from_slice(src);
        }
        p.val_bits = dst_pool[at..].as_ptr() as usize as u64;
        at += len;
    }
    Ok(())
}

unsafe fn shrink_pool(m: &mut CSiftColDeltaPartMap) -> Result<(), SiftError> {
    let bytes = (m.npatches as usize) * size_of::<CSiftColDeltaPatch>();
    // SAFETY: shrinks huge allocation in CurrentMemoryContext and rebinds granule patch pointers.
    unsafe {
        m.patch_pool = r3_realloc(m.patch_pool.cast(), bytes, true)?.cast();
        let grans = slice::from_raw_parts_mut(m.grans, m.ndirty_granules as usize);
        let mut at = 0usize;
        for gm in grans {
            gm.patches = m.patch_pool.add(at);
            at += gm.npatches as usize;
        }
    }
    Ok(())
}

pub(super) unsafe fn first_not_before(
    v: *const CSiftColDeltaPatch,
    n: u32,
    attnum: i16,
    row: i32,
) -> *const CSiftColDeltaPatch {
    if n == 0 || v.is_null() {
        return v;
    }
    // SAFETY: caller guarantees `v` holds `n` readable patches.
    let patches = unsafe { slice::from_raw_parts(v, n as usize) };
    let idx = patches.partition_point(|p| {
        p.attnum < attnum || (p.attnum == attnum && i32::from(p.row_ordinal) < row)
    });
    // SAFETY: `idx <= n`.
    unsafe { v.add(idx) }
}

unsafe fn map_put(
    m: &mut CSiftColDeltaPartMap,
    granule: u32,
    p: *const CSiftColDeltaPatch,
    n: usize,
    bloom: u64,
    cut: u64,
) {
    // SAFETY: `m.grans`, `m.granule_dirty_bits`, and `m.patch_pool` are allocated with sufficient capacity.
    unsafe {
        let g = if m.ndirty_granules == 0
            || (*m.grans.add((m.ndirty_granules - 1) as usize)).granule_id != granule
        {
            let idx = m.ndirty_granules as usize;
            m.ndirty_granules += 1;
            let gm = &mut *m.grans.add(idx);
            *gm = CSiftColDeltaGranMap {
                granule_id: granule,
                npatches: 0,
                attnum_bloom: 0,
                delta_cut: 0,
                patches: m.patch_pool.add(m.npatches as usize),
                under: ptr::null(),
            };
            *m.granule_dirty_bits.add((granule / 64) as usize) |= 1u64 << (granule % 64);
            gm
        } else {
            &mut *m.grans.add((m.ndirty_granules - 1) as usize)
        };
        if n > 0 {
            ptr::copy(p, m.patch_pool.add(m.npatches as usize), n);
        }
        m.npatches += n as u64;
        g.npatches += n as u32;
        g.attnum_bloom |= bloom;
        if cut > g.delta_cut {
            g.delta_cut = cut;
        }
    }
    m.dirty_attnum_bloom |= bloom;
    if cut > m.delta_cut {
        m.delta_cut = cut;
    }
}

pub(super) unsafe fn iter_init(
    it: &mut CSiftColDeltaPatchIter,
    gm: *const CSiftColDeltaGranMap,
    mut nlayers: usize,
    attnum: i16,
    all: bool,
) {
    it.n = 0;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !gm.is_null() && !all && (unsafe { (*gm).attnum_bloom } & cd_att_bit(attnum)) == 0 {
        return;
    }
    let mut cur = gm;
    while !cur.is_null() && nlayers > 0 {
        nlayers -= 1;
        // SAFETY: `cur` is valid granule map node.
        let g = unsafe { &*cur };
        let lo = if all {
            g.patches.cast_const()
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { first_not_before(g.patches, g.npatches, attnum, 0) }
        };
        let hi = if all {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { g.patches.add(g.npatches as usize).cast_const() }
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { first_not_before(g.patches, g.npatches, attnum + 1, 0) }
        };
        if lo != hi {
            let idx = it.n as usize;
            it.at[idx] = lo;
            it.end[idx] = hi;
            it.n += 1;
        }
        cur = g.under;
    }
}

struct OldCells {
    m: *const CSiftColDeltaPartMap,
    nlayers: usize,
    g: u32,
    it: CSiftColDeltaPatchIter,
    p: *const CSiftColDeltaPatch,
}

impl OldCells {
    unsafe fn begin(m: *const CSiftColDeltaPartMap, nlayers: usize) -> Self {
        let mut o = Self {
            m,
            nlayers,
            g: 0,
            it: CSiftColDeltaPatchIter {
                n: 0,
                at: [ptr::null(); SIFT_COL_DELTA_MAP_LAYERS],
                end: [ptr::null(); SIFT_COL_DELTA_MAP_LAYERS],
            },
            p: ptr::null(),
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if m.is_null() || nlayers == 0 || unsafe { (*m).ndirty_granules } == 0 {
            return o;
        }
        // SAFETY: `(*m).grans` has at least 1 granule.
        unsafe {
            iter_init(&mut o.it, (*m).grans, nlayers, 0, true);
            o.next();
        }
        o
    }

    unsafe fn next(&mut self) {
        loop {
            // SAFETY: `self.it` is valid.
            self.p = unsafe { patch_next(&mut self.it) };
            if !self.p.is_null() {
                return;
            }
            self.g += 1;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if self.g >= unsafe { (*self.m).ndirty_granules } {
                return;
            }
            // SAFETY: `self.g < (*self.m).ndirty_granules`.
            unsafe {
                iter_init(
                    &mut self.it,
                    (*self.m).grans.add(self.g as usize),
                    self.nlayers,
                    0,
                    true,
                );
            }
        }
    }
}

unsafe fn put_old_before(m: &mut CSiftColDeltaPartMap, o: &mut OldCells, next: Option<&Collected>) {
    // SAFETY: `o.g < (*o.m).ndirty_granules`.
    let g = unsafe { &*(*o.m).grans.add(o.g as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut end = unsafe { o.p.add(1) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut bloom = cd_att_bit(unsafe { (*o.p).attnum });
    if o.it.n == 1 {
        end = o.it.end[0];
        if let Some(nx) = next
            && nx.granule == g.granule_id
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let cnt = unsafe { end.offset_from(o.p) } as u32;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            end = unsafe { first_not_before(o.p, cnt, nx.p.attnum, i32::from(nx.p.row_ordinal)) };
        }
        o.it.at[0] = end;
        bloom = g.attnum_bloom;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cnt = unsafe { end.offset_from(o.p) } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        map_put(m, g.granule_id, o.p, cnt, bloom, g.delta_cut);
        o.next();
    }
}

unsafe fn top_patches(mut m: *const CSiftColDeltaPartMap, mut nlayers: usize) -> u64 {
    let mut n = 0u64;
    while !m.is_null() && nlayers > 0 {
        nlayers -= 1;
        // SAFETY: `m` is valid.
        n += unsafe { (*m).npatches };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        m = unsafe { (*m).under };
    }
    n
}

unsafe fn map_of(
    old: *const CSiftColDeltaPartMap,
    nlayers: usize,
    v: *mut Collected,
    nv: usize,
    part_gen: u64,
    ngranules: u32,
    tid_bloom: u64,
    in_place: bool,
    strings: bool,
) -> Result<*mut CSiftColDeltaPartMap, SiftError> {
    // SAFETY: reads `v[0..nv]` and allocates/initializes the new `CSiftColDeltaPartMap` in CurrentMemoryContext.
    let (m_ptr, v_slice) = unsafe {
        let cx = sift_r3_current_mcxt();
        let m_ptr: *mut CSiftColDeltaPartMap =
            r3_alloc(cx, size_of::<CSiftColDeltaPartMap>(), true, false)?.cast();
        let m = &mut *m_ptr;
        let v_slice = if nv == 0 {
            &[]
        } else {
            slice::from_raw_parts(v, nv)
        };
        let nold = top_patches(old, nlayers);
        let mut ngran_max = u32::from(nv > 0);
        for w in v_slice.windows(2) {
            if w[1].granule != w[0].granule {
                ngran_max += 1;
            }
        }
        if nold > 0 {
            ngran_max += (*old).ndirty_granules;
        }
        m.nlayers = 1;
        m.part_gen = part_gen;
        m.ngranules = ngranules;
        m.dirty_tid_bloom = tid_bloom | old.as_ref().map_or(0, |o| o.dirty_tid_bloom);
        let nwords = (ngranules as usize).div_ceil(64);
        m.granule_dirty_bits = r3_alloc(cx, nwords.max(1) * size_of::<u64>(), true, false)?.cast();
        m.patch_pool = if in_place {
            v.cast()
        } else {
            let cap = (nold as usize + nv).max(1) * size_of::<CSiftColDeltaPatch>();
            r3_alloc(cx, cap, false, true)?.cast()
        };
        m.grans = r3_alloc(
            cx,
            (ngran_max.max(1) as usize) * size_of::<CSiftColDeltaGranMap>(),
            false,
            false,
        )?
        .cast();
        (m_ptr, v_slice)
    };
    // SAFETY: merges old layers and `v_slice`, then shrinks pool / owns strings as requested.
    unsafe {
        let m = &mut *m_ptr;
        let mut o = OldCells::begin(old, nlayers);
        let mut ni = 0usize;
        while !o.p.is_null() || ni < nv {
            let cmp = if o.p.is_null() {
                Ordering::Greater
            } else if ni >= nv {
                Ordering::Less
            } else {
                let old_g = (*(*old).grans.add(o.g as usize)).granule_id;
                let vn = &v_slice[ni];
                cell_cmp(old_g, &*o.p, vn.granule, &vn.p)
            };
            if cmp == Ordering::Less {
                put_old_before(m, &mut o, v_slice.get(ni));
            } else {
                let vn = v_slice[ni];
                let p = vn.p;
                map_put(m, vn.granule, &p, 1, cd_att_bit(p.attnum), vn.cut);
                ni += 1;
                if cmp == Ordering::Equal {
                    o.next();
                }
            }
        }
        if in_place {
            shrink_pool(m)?;
        }
        if strings {
            own_strings(m)?;
        }
    }
    Ok(m_ptr)
}

pub(super) unsafe fn part_map_ref(map: *mut CSiftColDeltaPartMap) -> *mut CSiftColDeltaPartMap {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_phase_visit_pm_ref() };
    if !map.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let m = unsafe { &mut *map };
        let prev = m.refcnt;
        m.refcnt = prev + 1;
        if prev == 1 {
            for owner in m.owners {
                if !owner.is_null() {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_r3_lru_hold(owner) };
                }
            }
        }
    }
    map
}

unsafe fn lay_over(
    m: &mut CSiftColDeltaPartMap,
    under: *mut CSiftColDeltaPartMap,
) -> Result<(), SiftError> {
    // SAFETY: `under` is a valid non-null part map with initialized granule and bitmap arrays.
    let u_ref = unsafe { &*under };
    let total_cap = (m.ndirty_granules + u_ref.ndirty_granules).max(1) as usize;
    let cap_bytes = total_cap * size_of::<CSiftColDeltaGranMap>();
    // SAFETY: allocates merged granule array in CurrentMemoryContext.
    let g: *mut CSiftColDeltaGranMap =
        unsafe { r3_alloc(sift_r3_current_mcxt(), cap_bytes, false, false)?.cast() };
    // SAFETY: slices cover valid initialized `m.grans`, `u_ref.grans`, and newly allocated `g`.
    let (m_grans, u_grans, out_grans) = unsafe {
        (
            if m.ndirty_granules == 0 {
                &[]
            } else {
                slice::from_raw_parts(m.grans, m.ndirty_granules as usize)
            },
            if u_ref.ndirty_granules == 0 {
                &[]
            } else {
                slice::from_raw_parts(u_ref.grans, u_ref.ndirty_granules as usize)
            },
            slice::from_raw_parts_mut(g, total_cap),
        )
    };
    let mut i = 0usize;
    let mut j = 0usize;
    let mut n = 0usize;
    while i < m_grans.len() || j < u_grans.len() {
        let u = u_grans.get(j);
        let own = i < m_grans.len() && u.is_none_or(|ur| m_grans[i].granule_id <= ur.granule_id);
        let mut entry = if own {
            let e = m_grans[i];
            i += 1;
            e
        } else {
            CSiftColDeltaGranMap {
                granule_id: u_grans[j].granule_id,
                npatches: 0,
                attnum_bloom: 0,
                delta_cut: 0,
                patches: ptr::null_mut(),
                under: ptr::null(),
            }
        };
        if let Some(ur) = u
            && entry.granule_id == ur.granule_id
        {
            entry.under = ptr::from_ref(ur);
            entry.attnum_bloom |= ur.attnum_bloom;
            entry.delta_cut = entry.delta_cut.max(ur.delta_cut);
            j += 1;
        }
        out_grans[n] = entry;
        n += 1;
    }
    let nwords = (m.ngranules.min(u_ref.ngranules) as usize).div_ceil(64);
    // SAFETY: frees old `m.grans`, ORs `u_ref.granule_dirty_bits`, and pins `under`.
    unsafe {
        sift_r3_pfree(m.grans.cast());
        if nwords > 0 {
            let dst_bits = slice::from_raw_parts_mut(m.granule_dirty_bits, nwords);
            let src_bits = slice::from_raw_parts(u_ref.granule_dirty_bits, nwords);
            for (d, &s) in dst_bits.iter_mut().zip(src_bits) {
                *d |= s;
            }
        }
        m.under = part_map_ref(under);
    }
    m.grans = g;
    m.ndirty_granules = n as u32;
    m.dirty_attnum_bloom |= u_ref.dirty_attnum_bloom;
    m.dirty_tid_bloom |= u_ref.dirty_tid_bloom;
    m.delta_cut = m.delta_cut.max(u_ref.delta_cut);
    m.nlayers = u_ref.nlayers + 1;
    Ok(())
}

/// FFI entrypoint for `sift_col_delta_part_map_merge`.
///
/// # Safety
/// `c` and `out` must be valid; `old` and `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_part_map_merge(
    old: *mut CSiftColDeltaPartMap,
    old_goes: bool,
    c: *mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
    out: *mut *mut CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: caller provides valid collector.
        let col = unsafe { &mut *c };
        let v_slice = if col.n == 0 {
            &mut []
        } else {
            // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
            unsafe { slice::from_raw_parts_mut(col.v, col.n as usize) }
        };
        let n = latest_only(v_slice);
        let mut under = old;
        let mut size = n as u64;
        let mut taken = 0usize;
        let mut strings = !col.strs.is_null();
        let mut frees = old_goes;
        while !under.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let ur = unsafe { &*under };
            frees = frees && ur.refcnt == 1;
            if !(frees && size >= ur.npatches) && (ur.nlayers as usize) < SIFT_COL_DELTA_MAP_LAYERS
            {
                break;
            }
            size += ur.npatches;
            strings |= !ur.strpool.is_null();
            under = ur.under;
            taken += 1;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let m = unsafe {
            map_of(
                old,
                taken,
                col.v,
                n,
                part_gen,
                ngranules,
                col.tid_bloom,
                false,
                strings,
            )?
        };
        if !under.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { lay_over(&mut *m, under)? };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = m };
        Ok(())
    })
}

unsafe fn part_map_take_inner(
    col: &mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
) -> Result<*mut CSiftColDeltaPartMap, SiftError> {
    if col.n == 0 {
        return Ok(ptr::null_mut());
    }
    // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
    let v_slice = unsafe { slice::from_raw_parts_mut(col.v, col.n as usize) };
    let n = latest_only(v_slice);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let m = unsafe {
        map_of(
            ptr::null(),
            0,
            col.v,
            n,
            part_gen,
            ngranules,
            col.tid_bloom,
            true,
            !col.strs.is_null(),
        )?
    };
    col.v = ptr::null_mut();
    col.n = 0;
    col.cap = 0;
    Ok(m)
}

/// FFI entrypoint for `sift_col_delta_part_map_take`.
///
/// # Safety
/// `c` and `out` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_part_map_take(
    c: *mut CSiftColDeltaCollector,
    part_gen: u64,
    ngranules: u32,
    out: *mut *mut CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let m = unsafe { part_map_take_inner(&mut *c, part_gen, ngranules)? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = m };
        Ok(())
    })
}

unsafe fn alloc_collector_in_current_cx() -> Result<*mut CSiftColDeltaCollector, SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cx = unsafe { sift_r3_current_mcxt() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    Ok(unsafe { r3_alloc(cx, size_of::<CSiftColDeltaCollector>(), true, false)?.cast() })
}

unsafe fn check_interrupts_or_free(
    ch: *mut CSiftColDeltaChain,
    c: *mut CSiftColDeltaCollector,
    eb: &mut SiftErrBuf,
) -> Result<(), SiftError> {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let ist = unsafe { sift_host_check_interrupts(eb) };
    if ist != SiftStatus::Ok {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_col_delta_chain_free(ch);
            sift_col_delta_collector_free(c);
        }
        return Err(err_from_buf(ist, eb));
    }
    Ok(())
}

/// FFI entrypoint for `sift_col_delta_build_part_map`.
///
/// # Safety
/// `chain`, `ops`, `why`, `out` must be valid; `observer` and `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_build_part_map(
    chain: *mut CSiftColDeltaChain,
    part_gen: u64,
    ngranules: u32,
    ops: *const c_void,
    why: *mut *const c_char,
    observer: *const c_void,
    out: *mut *mut CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: allocates collector in current host context.
        let c = unsafe { alloc_collector_in_current_cx()? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ch = unsafe { &mut *chain };
        let mut w: *const c_char = ptr::null();
        let mut ok = true;
        let mut eb = SiftErrBuf::default();
        for i in 0..ch.npages {
            // SAFETY: checks interrupts and frees `ch`/`c` on cancellation.
            unsafe { check_interrupts_or_free(ch, c, &mut eb)? };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let page_ptr = unsafe { ch.arena.add((i as usize) * BLCKSZ) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let buf = unsafe { &*page_ptr.cast::<[u8; BLCKSZ]>() };
            let used = page_get_used(buf);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            ok = unsafe {
                collect_page_inner(
                    &mut *c,
                    buf,
                    0,
                    used,
                    part_gen,
                    ngranules,
                    u32::MAX,
                    ops,
                    &mut w,
                )?
            };
            if !ok {
                break;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let m = if ok && unsafe { (*c).n } > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { part_map_take_inner(&mut *c, part_gen, ngranules)? }
        } else {
            ptr::null_mut()
        };
        if !observer.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let st = unsafe { sift_r3_cd_observer_notify_try(observer, ch.npages, &mut eb) };
            if st != SiftStatus::Ok {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_col_delta_chain_free(ch);
                    sift_col_delta_collector_free(c);
                }
                return Err(err_from_buf(st, &eb));
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *why = w;
            sift_col_delta_chain_free(ch);
            sift_col_delta_collector_free(c);
            *out = m;
        }
        Ok(())
    })
}

/// FFI entrypoint for `sift_col_delta_build_gran_map_at_cut`.
///
/// # Safety
/// `chain`, `ops`, `why`, `out` must be valid; `err` valid or null.
pub unsafe extern "C" fn sift_rs_col_delta_build_gran_map_at_cut(
    chain: *mut CSiftColDeltaChain,
    part_gen: u64,
    ngranules: u32,
    granule: u32,
    max_cut: u64,
    ops: *const c_void,
    why: *mut *const c_char,
    out: *mut *mut CSiftColDeltaPartMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: allocates collector in current host context.
        let c = unsafe { alloc_collector_in_current_cx()? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let ch = unsafe { &mut *chain };
        let mut w: *const c_char = ptr::null();
        let mut ok = true;
        let mut eb = SiftErrBuf::default();
        for i in 0..ch.npages {
            if !ok {
                break;
            }
            // SAFETY: checks interrupts and frees `ch`/`c` on cancellation.
            unsafe { check_interrupts_or_free(ch, c, &mut eb)? };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let page_ptr = unsafe { ch.arena.add((i as usize) * BLCKSZ) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let buf = unsafe { &*page_ptr.cast::<[u8; BLCKSZ]>() };
            if (page_part_gen_bloom(buf) & cd_part_bit(part_gen)) == 0 {
                continue;
            }
            let used = page_get_used(buf) as usize;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let data = unsafe { buf.as_ptr().add(SIFT_PAGE_DATA_OFFSET) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let mut p = unsafe { data.add(size_of::<CSiftColDeltaPageData>()) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let end = unsafe { data.add(used) };
            while p < end {
                let mut h = SiftColDeltaEntryHdr::default();
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    ptr::copy_nonoverlapping(
                        p,
                        (&raw mut h).cast::<u8>(),
                        size_of::<SiftColDeltaEntryHdr>(),
                    );
                }
                if h.part_gen == part_gen {
                    let mut vis = false;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let st = unsafe {
                        sift_r3_cd_ops_visible_try(ops, h.xmin, h.cid, &mut vis, &mut eb)
                    };
                    if st != SiftStatus::Ok {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe {
                            sift_col_delta_chain_free(ch);
                            sift_col_delta_collector_free(c);
                        }
                        return Err(err_from_buf(st, &eb));
                    }
                    if vis {
                        if h.granule_id >= ngranules {
                            w = c"a column delta record names a granule the part does not have"
                                .as_ptr();
                            ok = false;
                            break;
                        }
                        if h.granule_id == granule {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            let rec_end = unsafe { p.add(h.rec_bytes as usize) };
                            let rec_cut = record_cut(buf, rec_end);
                            if rec_cut <= max_cut {
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                unsafe {
                                    (*c).cur_cut = rec_cut;
                                    collect_entry(&mut *c, p, &h)?;
                                }
                            }
                        }
                    }
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                p = unsafe { p.add(h.rec_bytes as usize) };
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let m = if ok && unsafe { (*c).n } > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { part_map_take_inner(&mut *c, part_gen, ngranules)? }
        } else {
            ptr::null_mut()
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *why = w;
            sift_col_delta_chain_free(ch);
            sift_col_delta_collector_free(c);
            *out = m;
        }
        Ok(())
    })
}
