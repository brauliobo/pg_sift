//! Pure-Rust slot lookup, gen-map, header-batch projection, and granule view
//! runtime (replaces part 1 of `src/col/f2/scope/slot.c`).

#![allow(private_interfaces)]

use super::pg_host::sift_pg_w4_granule_open_part;
use crate::scope::store::Phase;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::SiftStatus;
use sift_abi::ffi::{CByteRange, CRelFileLocator, CSiftGranuleDesc};

use crate::f2::cube::abi::SiftScopeOwnersC;
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners};
use sift_pg_base::pg::frame::pg_rs_call;

use super::cfg_api::sift_f2s_predicate_want;
use super::cfg_structs::{CChunkRef, CGranuleView, CScopeCfgFull};
use super::delta_api::sift_f2s_slot_dirty;
use super::delta_rt::{sift_host_pg_mcxt_reset, sift_pg_mcxt_of};
use super::dims_ent_slot::sift_rs_f2b_slot_bisect;
use super::hot_cache_mvcc::{sift_scope_exact_cache_get, sift_scope_exact_cache_put};
use super::lineage_api::sift_f2s_lazy_slot_load;
use super::list_meas_rt::CVariantExcSummary;
use super::pair_pages_rt::CPairProbe;
use super::pg_leaf::sift_pg_mcxt_switch;
use super::slot_abi::{
    CGranViewWrap, CScopeRowsFull, CScopeSlotFull, OFF_PARTS_BATCH_CX, OFF_PARTS_BATCH_G0,
    OFF_PARTS_BATCH_G1, OFF_PARTS_BATCH_HEADERS, OFF_PARTS_BATCH_SLOT, OFF_PARTS_GEN_MAP,
    OFF_PARTS_GEN_MAP_N, ensure_parts_cx, parts_field, sift_pg_w5a_batch_alloc,
    sift_pg_w5a_batch_room, sift_pg_w5a_corrupt, sift_pg_w5a_mcxt_alloc_huge,
    sift_pg_w5a_part_granule_fits, sift_pg_w5a_part_granule_hdrlen,
    sift_pg_w5a_part_granule_head_ok, sift_pg_w5a_part_read_granule_into,
    sift_pg_w5a_part_read_ranges, sift_pg_w5a_part_read_section, sift_pg_w5a_part_section,
    sift_pg_w5a_scope_build_em_live, slot_part_open,
};
use super::slot_meta_rt::sift_f2s_slot_gdesc;
use super::state::{
    sift_rs_f2b_exact_mask, sift_rs_f2b_gen_map_cap, sift_rs_f2b_gen_map_find,
    sift_rs_f2b_gen_map_put,
};
use super::store_structs::{CGenMap, sift_pg_rel_locator_copy};
use super::structs::{CScopeParts, CScopeSlot};
use sift_f2_scope_store::dims_slot_ent_exec::plan_header_batch;
use sift_f2_scope_store::ent_slot_alg::plan_chunk_project;

use crate::f2::consts::{SIFT_PART_DESC_KNOWN_SECTIONS, SIFT_PART_DESC_VARIANT_EXC};
const SIFT_PART_DESC_EXACT_MASK: u32 = 4;

use crate::f2::consts::SLOT_BATCH_MAX_GRANS;
const SLOT_BATCH_MAX_BYTES: usize = 131_072;
use crate::abi::consts::SEC_GRANULES;
use crate::f2::consts::SEC_VARIANT_EXC;

#[cfg(feature = "testing")]
pub(crate) static SIFT_F2S_META_PROBE_STEPS: super::CStaticCell<i64> = super::CStaticCell::new(0);

/// Replaces `sift_f2s_slot_of` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_slot_of(
    p_ptr: *mut CScopeParts,
    gidx: u32,
    g: *mut u32,
) -> *mut CScopeSlot {
    let p = unsafe { &*p_ptr };
    let mut idx = 0u32;
    let found = unsafe {
        sift_rs_f2b_slot_bisect(
            p.s.cast(),
            size_of::<CScopeSlot>(),
            offset_of!(CScopeSlot, base),
            offset_of!(CScopeSlot, ng),
            offset_of!(CScopeSlot, phys_first),
            if p.lazy_v3 { p.slot_order } else { ptr::null() },
            p.n.max(0) as u32,
            gidx,
            &mut idx,
            g,
        )
    };
    if found {
        unsafe { p.s.add(idx as usize) }
    } else {
        unsafe { sift_f2s_lazy_slot_load(p_ptr, gidx, g).cast() }
    }
}

/// Replaces `sift_f2s_gen_map_init` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_gen_map_init(gm_ptr: *mut CGenMap, expected: u32) {
    let cap = sift_rs_f2b_gen_map_cap(expected);
    let gm = unsafe { &mut *gm_ptr };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let ga = crate::f2::scope::store::common::host_alloc_cur((cap as usize) * 8, true, eb)
                .cast::<u64>();
            let va = crate::f2::scope::store::common::host_alloc_cur((cap as usize) * 4, false, eb)
                .cast::<u32>();
            if ga.is_null() || va.is_null() {
                return SiftStatus::ErrOom;
            }
            gm.gen_arr = ga;
            gm.val_arr = va;
            gm.mask = cap - 1;
            SiftStatus::Ok
        });
    }
}

/// Replaces `sift_f2s_gen_map_put` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_gen_map_put(gm_ptr: *mut CGenMap, part_gen: u64, val: u32) {
    let gm = unsafe { &*gm_ptr };
    let steps = unsafe { sift_rs_f2b_gen_map_put(gm.gen_arr, gm.val_arr, gm.mask, part_gen, val) };
    #[cfg(feature = "testing")]
    unsafe {
        *SIFT_F2S_META_PROBE_STEPS.as_ptr() += i64::from(steps)
    };
    let _ = steps;
}

/// Replaces `sift_f2s_gen_map_find` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_gen_map_find(
    gm_ptr: *const CGenMap,
    part_gen: u64,
    val: *mut u32,
) -> bool {
    let gm = unsafe { &*gm_ptr };
    unsafe { sift_rs_f2b_gen_map_find(gm.gen_arr, gm.val_arr, gm.mask, part_gen, val) }
}

/// Replaces `sift_f2s_slot_of_gen` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_slot_of_gen(
    p_ptr: *mut CScopeParts,
    part_gen: u64,
) -> *mut CScopeSlot {
    let (p, gm, gm_n) = unsafe {
        (
            &*p_ptr,
            &mut *parts_field::<CGenMap>(p_ptr, OFF_PARTS_GEN_MAP),
            &mut *parts_field::<i32>(p_ptr, OFF_PARTS_GEN_MAP_N),
        )
    };
    if *gm_n != p.n {
        let old = unsafe { sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr)) };
        if gm.gen_arr.is_null() || ((p.n as u32) * 2) > gm.mask + 1 {
            unsafe { sift_f2s_gen_map_init(gm, (p.n.max(1) as u32) * 2) };
            *gm_n = 0;
        }
        for i in (*gm_n)..p.n {
            let si = unsafe { p.s.add(i as usize) };
            let sg = unsafe { (*si).part_gen };
            let mut have = 0u32;
            if sg != 0
                && (!unsafe { sift_f2s_gen_map_find(gm, sg, &mut have) }
                    || (!unsafe { sift_f2s_slot_dirty(p_ptr, p.s.add(have as usize).cast()) }
                        && unsafe { sift_f2s_slot_dirty(p_ptr, si.cast()) }))
            {
                unsafe { sift_f2s_gen_map_put(gm, sg, i as u32) };
            }
        }
        *gm_n = p.n;
        let _ = unsafe { sift_pg_mcxt_switch(old) };
    }
    let mut at = 0u32;
    if part_gen != 0 && unsafe { sift_f2s_gen_map_find(gm, part_gen, &mut at) } {
        unsafe { p.s.add(at as usize) }
    } else {
        ptr::null_mut()
    }
}

/// Replaces `sift_f2s_slot_exc` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_slot_exc(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    n_out: *mut u32,
) -> *const CVariantExcSummary {
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if (s.d.section_flags & (SIFT_PART_DESC_KNOWN_SECTIONS | SIFT_PART_DESC_VARIANT_EXC))
        == SIFT_PART_DESC_KNOWN_SECTIONS
    {
        unsafe { *n_out = 0 };
        return ptr::null();
    }
    if !s.exc_read {
        let old = unsafe { sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr)) };
        let part = unsafe { slot_part_open(p_ptr, s_ptr) };
        let (mut raw, mut len) = (ptr::null_mut::<c_void>(), 0u64);
        unsafe {
            pg_rs_call((*p_ptr).rel, |eb| {
                sift_pg_w5a_part_read_section(
                    (*p_ptr).rel,
                    part,
                    SEC_VARIANT_EXC,
                    &mut raw,
                    &mut len,
                    eb,
                )
            });
        }
        s.exc = raw.cast();
        s.nexc = if raw.is_null() {
            0
        } else {
            (len / (size_of::<CVariantExcSummary>() as u64)) as u32
        };
        s.exc_read = true;
        let _ = unsafe { sift_pg_mcxt_switch(old) };
    }
    unsafe { *n_out = s.nexc };
    s.exc
}

/// Replaces `sift_f2s_slot_leaf_exact` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_slot_leaf_exact(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    phys: i32,
) -> bool {
    if phys < 0 {
        return false;
    }
    let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
    if (s.d.section_flags & (SIFT_PART_DESC_KNOWN_SECTIONS | SIFT_PART_DESC_VARIANT_EXC))
        == SIFT_PART_DESC_KNOWN_SECTIONS
    {
        return true;
    }
    if (s.d.section_flags & SIFT_PART_DESC_EXACT_MASK) != 0 && phys < 64 {
        return ((s.d.variant_exact_mask >> phys) & 1) != 0;
    }
    let mut loc = CRelFileLocator::default();
    unsafe { sift_pg_rel_locator_copy((*p_ptr).rel, &mut loc) };
    let mut mask = 0u64;
    if phys < 64 && unsafe { sift_scope_exact_cache_get(&loc, s.part_gen, &mut mask) } {
        return ((mask >> phys) & 1) != 0;
    }
    let mut n = 0u32;
    let ex = unsafe { sift_f2s_slot_exc(p_ptr, s_ptr, &mut n) };
    let cols: Vec<u32> = (0..n as usize)
        .map(|i| unsafe { (*ex.add(i)).col as u32 })
        .collect();
    let exact = unsafe { sift_rs_f2b_exact_mask(cols.as_ptr(), n, phys as u32, &mut mask) };
    unsafe { sift_scope_exact_cache_put(&loc, s.part_gen, mask) };
    exact
}

unsafe fn read_headers(p_ptr: *mut CScopeParts, s_ptr: *mut CScopeSlot, g: u32, hdrlen: u32) {
    let (p, s) = unsafe { (&*p_ptr, &*s_ptr.cast::<CScopeSlotFull>()) };
    let dir = unsafe { sift_f2s_slot_gdesc(p_ptr, s_ptr, g) };
    let gs = unsafe { sift_pg_w5a_part_section(s.part, SEC_GRANULES) };
    let end = (s.first + s.count).min(s.phys_first + s.ng);
    let room = unsafe { sift_pg_w5a_batch_room(p_ptr, SLOT_BATCH_MAX_BYTES) };
    let avail = (end - g).min(SLOT_BATCH_MAX_GRANS as u32);
    Phase::ReadHeaders.visit();
    // SAFETY: avail is bounded by the remaining physical directory and batch capacity.
    let (off, entries) = unsafe {
        (
            (*gs).off,
            sift_pg_base::guard::opt_slice(dir, avail as usize),
        )
    };
    let mut headers = [(0, 0, false); SLOT_BATCH_MAX_GRANS];
    for (dst, di) in headers.iter_mut().zip(entries) {
        // SAFETY: each descriptor belongs to the slot's granules section.
        *dst = (di.data_off, di.data_len, unsafe {
            sift_pg_w5a_part_granule_fits(s.part, gs, di)
        });
    }
    let planned = plan_header_batch(off, hdrlen, entries.len(), room, &headers[..entries.len()]);
    let mut ranges = [CByteRange::default(); SLOT_BATCH_MAX_GRANS];
    let count = planned.map(|batch| {
        for (dst, &(off, len, dst_off)) in ranges.iter_mut().zip(&batch) {
            *dst = CByteRange { off, len, dst_off };
        }
        batch.len() as u32
    });
    // SAFETY: resets batch header context and validates granule range offsets.
    unsafe {
        pg_rs_call(p.rel, |eb| {
            let Ok(cx) =
                ensure_parts_cx(p_ptr, OFF_PARTS_BATCH_CX, c"sift scope batch headers", eb)
            else {
                return SiftStatus::ErrHostPropagate;
            };
            crate::try_status!(sift_host_pg_mcxt_reset(cx, eb));
            let Ok(n) = count else {
                return sift_pg_w5a_corrupt(
                    p.rel,
                    c"Granule of the scope base lies outside its section.".as_ptr(),
                    eb,
                );
            };
            let mut hdrs = ptr::null_mut();
            crate::try_status!(sift_pg_w5a_batch_alloc(
                p_ptr,
                cx,
                (n as usize) * (hdrlen as usize),
                &mut hdrs,
                eb
            ));
            *parts_field::<*mut c_char>(p_ptr, OFF_PARTS_BATCH_HEADERS) = hdrs;
            crate::try_status!(sift_pg_w5a_part_read_ranges(
                p.rel,
                s.part,
                ranges.as_ptr(),
                n as i32,
                hdrs,
                eb
            ));
            #[cfg(feature = "testing")]
            {
                let pid = sift_pg_base::pg::externs::MyProcPid;
                let generation = s.part_gen;
                super::pg_leaf::span(&format!("batch {pid} {generation} {g} {n} {}", n * hdrlen));
                for (i, r) in ranges.iter().take(n as usize).enumerate() {
                    super::pg_leaf::span(&format!(
                        "read {pid} {generation} {} -1 {} {}",
                        g as usize + i,
                        r.off,
                        r.len
                    ));
                }
            }
            *parts_field::<i32>(p_ptr, OFF_PARTS_BATCH_SLOT) = s_ptr.offset_from(p.s) as i32;
            *parts_field::<u32>(p_ptr, OFF_PARTS_BATCH_G0) = g;
            *parts_field::<u32>(p_ptr, OFF_PARTS_BATCH_G1) = g + n;
            SiftStatus::Ok
        });
    }
}

/// Replaces `sift_f2s_build_view` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_build_view(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    gd_out: &mut CSiftGranuleDesc,
) -> CGranuleView {
    let (p, s) = unsafe { (&*p_ptr, &*s_ptr.cast::<CScopeSlotFull>()) };
    let hdrlen = unsafe { sift_pg_w5a_part_granule_hdrlen(s.part) };
    Phase::BuildView.visit();
    let slot_idx = unsafe { s_ptr.offset_from(p.s) as i32 };
    let (bslot, bg0, bg1) = unsafe {
        (
            *parts_field::<i32>(p_ptr, OFF_PARTS_BATCH_SLOT),
            *parts_field::<u32>(p_ptr, OFF_PARTS_BATCH_G0),
            *parts_field::<u32>(p_ptr, OFF_PARTS_BATCH_G1),
        )
    };
    if bslot != slot_idx || g < bg0 || g >= bg1 {
        unsafe { read_headers(p_ptr, s_ptr, g, hdrlen) };
    }
    let gd = unsafe { *sift_f2s_slot_gdesc(p_ptr, s_ptr, g) };
    *gd_out = gd;
    let bg0_now = unsafe { *parts_field::<u32>(p_ptr, OFF_PARTS_BATCH_G0) };
    let hdrs = unsafe { *parts_field::<*mut c_char>(p_ptr, OFF_PARTS_BATCH_HEADERS) };
    let rec = unsafe { hdrs.add(((g - bg0_now) as usize) * (hdrlen as usize)) };
    let mut gv: CGranuleView = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(p.rel, |eb| {
            if !sift_pg_w5a_part_granule_head_ok(s.part, rec, &gd) {
                return sift_pg_w5a_corrupt(
                    p.rel,
                    c"Granule of the scope base does not start with its header.".as_ptr(),
                    eb,
                );
            }
            sift_pg_w4_granule_open_part(p.rel, s.part, rec, gd.data_len, &gd, &mut gv, eb)
        });
    }
    #[cfg(feature = "testing")]
    unsafe {
        let pid = sift_pg_base::pg::externs::MyProcPid;
        let generation = s.part_gen;
        let base = (*sift_pg_w5a_part_section(s.part, SEC_GRANULES)).off + gd.data_off;
        let count = usize::from(*gv.hdr.byte_add(6).cast::<u16>());
        let chunks = sift_pg_base::guard::opt_slice(gv.hdr.add(1).cast::<CChunkRef>(), count);
        super::pg_leaf::span(&format!(
            "record {pid} {generation} {g} {base} {} {count}",
            gd.data_len
        ));
        for (i, c) in chunks.iter().enumerate().skip(1) {
            super::pg_leaf::span(&format!(
                "chunk {pid} {generation} {g} {i} {} {}",
                base + u64::from(c.off),
                c.len
            ));
        }
    }
    gv
}

/// Replaces `sift_f2s_project` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_project(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    view: &mut CGranuleView,
    want: *mut bool,
) {
    // SAFETY: the slot owns a validated header followed by nchunks chunk descriptors.
    let (p, s, refs, want) = unsafe {
        let n = usize::from((*view.hdr).nchunks);
        (
            &*p_ptr,
            &*s_ptr.cast::<CScopeSlotFull>(),
            core::slice::from_raw_parts(view.hdr.add(1).cast::<CChunkRef>(), n),
            crate::guard::opt_slice_mut(want, n.saturating_sub(1)),
        )
    };
    let nchunks = refs.len();
    // SAFETY: g is in this slot's directory and its data offset is relative to SEC_GRANULES.
    let base = unsafe {
        (*sift_pg_w5a_part_section(s.part, SEC_GRANULES)).off
            + (*sift_f2s_slot_gdesc(p_ptr, s_ptr, g)).data_off
    };
    // SAFETY: an existing projection stores one pointer per chunk.
    let old = unsafe { crate::guard::opt_slice(view.chunks, nchunks) };
    Phase::Project.visit();
    // SAFETY: the batch context owns the zeroed pointer array and each planned data range.
    unsafe {
        pg_rs_call(p.rel, |eb| {
            let chunks = crate::f2::scope::store::common::host_alloc_cur(
                nchunks.max(1) * size_of::<*const c_char>(),
                true,
                eb,
            )
            .cast::<*const c_char>();
            if chunks.is_null() {
                return SiftStatus::ErrOom;
            }
            let out = core::slice::from_raw_parts_mut(chunks, nchunks);
            if !old.is_empty() {
                out[1..].copy_from_slice(&old[1..]);
            }
            let columns = refs
                .iter()
                .zip(out.iter())
                .skip(1)
                .map(|(cr, ptr)| (cr.off, cr.len, cr.flags, !ptr.is_null()));
            let (planned, bytes) = plan_chunk_project(base, columns, want);
            if !planned.is_empty() {
                let ranges: Vec<_> = planned
                    .iter()
                    .map(|r| CByteRange {
                        off: r.off,
                        len: r.len,
                        dst_off: r.dst_off as u32,
                    })
                    .collect();
                let cur_cx = super::pg_leaf::sift_host_current_mcxt();
                let mut buf = ptr::null_mut();
                crate::try_status!(sift_pg_w5a_batch_alloc(p_ptr, cur_cx, bytes, &mut buf, eb));
                crate::try_status!(sift_pg_w5a_part_read_ranges(
                    p.rel,
                    s.part,
                    ranges.as_ptr(),
                    ranges.len() as i32,
                    buf,
                    eb
                ));
                for r in planned {
                    #[cfg(feature = "testing")]
                    super::pg_leaf::span(&format!(
                        "read {} {} {g} {} {} {}",
                        { sift_pg_base::pg::externs::MyProcPid },
                        s.part_gen,
                        r.chunk_idx,
                        r.off,
                        r.len
                    ));
                    out[r.chunk_idx as usize] = buf.add(r.dst_off);
                }
            }
            view.chunks = chunks;
            SiftStatus::Ok
        });
    }
}

/// Replaces `sift_f2s_em_needed` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_em_needed(p_ptr: *const CScopeParts) -> bool {
    let p = unsafe { &*p_ptr };
    if !p.build.is_null() {
        unsafe { sift_pg_w5a_scope_build_em_live(p.build) }
    } else {
        unsafe { (*p.sc.cast::<CScopeCfgFull>()).time_leaf >= 0 }
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Replaces `sift_f2s_member_owned` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_member_owned(p_ptr: *const CScopeParts, member: i64) -> bool {
    let p = unsafe { &*p_ptr };
    if p.pm.is_null() {
        return true;
    }
    let mut has = false;
    unsafe {
        pg_rs_call(p.rel, |eb| {
            let mut it: SiftScopeOwnersC = core::mem::zeroed();
            crate::try_status!(sift_rs_f2a_spm_owners(p.pm.cast(), member, &mut it, eb));
            let mut ord = 0u32;
            sift_rs_f2a_spm_next(&mut it, &mut ord, &mut has, eb)
        });
    }
    has
}

/// Replaces `sift_f2s_members_any_owned` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_members_any_owned(
    p_ptr: *const CScopeParts,
    member: *const i64,
    member_null: *const u8,
    n: u32,
    r_ptr: *mut CScopeRowsFull,
) -> bool {
    let p = unsafe { &*p_ptr };
    if p.pm.is_null() {
        return true;
    }
    let pm = unsafe { &*p.pm.cast::<crate::f2::cube::abi::SiftScopePairMapC>() };
    let mut found = false;
    unsafe {
        pg_rs_call(p.rel, |eb| {
            let (mut have, mut prev) = (false, 0i64);
            for i in 0..n as usize {
                if !member_null.is_null() && *member_null.add(i) != 0 {
                    continue;
                }
                let m = *member.add(i);
                if have && m == prev {
                    continue;
                }
                have = true;
                prev = m;
                let mut it: SiftScopeOwnersC = core::mem::zeroed();
                crate::try_status!(sift_rs_f2a_spm_owners(p.pm.cast(), m, &mut it, eb));
                let orig = it;
                let mut ok = it.pos < it.end;
                if ok && !pm.probe.is_null() && !pm.scope_keys.is_null() {
                    let mut ord = 0u32;
                    crate::try_status!(sift_rs_f2a_spm_next(&mut it, &mut ord, &mut ok, eb));
                }
                if ok {
                    let lookup_null = pm.probe.is_null()
                        || (&(*pm.probe.cast::<CPairProbe>())._pad1)[0..8]
                            .iter()
                            .all(|&b| b == 0);
                    if !r_ptr.is_null()
                        && orig.pm == p.pm.cast()
                        && lookup_null
                        && pm.base.is_null()
                    {
                        let r = &mut *r_ptr;
                        r.first_owned_row = i as u32;
                        r.has_first_owners = true;
                        r.first_owners_pm = orig.pm;
                        r.first_owners_pos = orig.pos;
                        r.first_owners_end = orig.end;
                    }
                    found = true;
                    return SiftStatus::Ok;
                }
            }
            SiftStatus::Ok
        });
    }
    found
}

/// Replaces `sift_f2s_view_open` (`src/col/f2/scope/slot.c`).
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s_view_open(
    gv_ptr: *mut CGranViewWrap,
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    want: *mut bool,
    batch: bool,
    member_first: bool,
    member_phys: i32,
    excl_phys: i32,
) {
    let part = unsafe { slot_part_open(p_ptr, s_ptr) };
    let ncols = unsafe { (*part).hdr.ncols } as usize;
    unsafe { ptr::write_bytes(gv_ptr, 0, 1) };
    let gv = unsafe { &mut *gv_ptr };
    gv.p = p_ptr;
    gv.s = s_ptr;
    gv.g = g;
    gv.want = want;
    gv.batch = batch;
    if batch {
        gv.v = unsafe { sift_f2s_build_view(p_ptr, s_ptr, g, &mut gv.gd) };
        let mut first_buf = Vec::new();
        let first_ptr = if !unsafe { (*p_ptr).predicate }.is_null() {
            first_buf.resize(ncols.max(1), false);
            unsafe { sift_f2s_predicate_want(p_ptr, s_ptr.cast(), first_buf.as_mut_ptr()) };
            if excl_phys >= 0 {
                first_buf[excl_phys as usize] = true;
            }
            first_buf.as_mut_ptr()
        } else if member_first {
            first_buf.resize(ncols.max(1), false);
            if member_phys >= 0 {
                first_buf[member_phys as usize] = true;
            }
            if excl_phys >= 0 {
                first_buf[excl_phys as usize] = true;
            }
            first_buf.as_mut_ptr()
        } else {
            gv.projected_all = true;
            want
        };
        unsafe { sift_f2s_project(p_ptr, s_ptr, g, &mut gv.v, first_ptr) };
    } else {
        if !unsafe { (*p_ptr).predicate }.is_null() {
            unsafe { sift_f2s_predicate_want(p_ptr, s_ptr.cast(), want) };
        }
        let rec = unsafe { sift_f2s_slot_granule_cols(p_ptr, s_ptr, g, want, &mut gv.gd) };
        unsafe {
            pg_rs_call((*p_ptr).rel, |eb| {
                sift_pg_w4_granule_open_part(
                    (*p_ptr).rel,
                    part,
                    rec,
                    gv.gd.data_len,
                    &gv.gd,
                    &mut gv.v,
                    eb,
                )
            });
        }
        gv.projected_all = true;
    }
}

/// Replaces `sift_f2s_view_project_member` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_view_project_member(gv: &mut CGranViewWrap, member_phys: i32) {
    if gv.projected_all || !gv.batch || member_phys < 0 {
        return;
    }
    let chunks = unsafe {
        *(&raw const gv.v)
            .byte_add(24)
            .cast::<*const *const c_char>()
    };
    if !chunks.is_null() && !unsafe { *chunks.add((member_phys + 1) as usize) }.is_null() {
        return;
    }
    let part = unsafe { slot_part_open(gv.p, gv.s) };
    let ncols = unsafe { (*part).hdr.ncols } as usize;
    let mut mw = vec![false; ncols.max(1)];
    mw[member_phys as usize] = true;
    unsafe { sift_f2s_project(gv.p, gv.s, gv.g, &mut gv.v, mw.as_mut_ptr()) };
}

/// Replaces `sift_f2s_view_project_all` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_view_project_all(gv_ptr: *mut CGranViewWrap) {
    let gv = unsafe { &mut *gv_ptr };
    if gv.projected_all || !gv.batch {
        return;
    }
    unsafe { sift_f2s_project(gv.p, gv.s, gv.g, &mut gv.v, gv.want) };
    gv.projected_all = true;
}

/// Replaces `sift_f2s_slot_granule_cols` (`src/col/f2/scope/slot.c`).
pub(crate) unsafe fn sift_f2s_slot_granule_cols(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    want: *const bool,
    gd_out: *mut CSiftGranuleDesc,
) -> *mut c_char {
    let part = unsafe { slot_part_open(p_ptr, s_ptr) };
    Phase::SlotGranuleCols.visit();
    let gd = unsafe { *sift_f2s_slot_gdesc(p_ptr, s_ptr, g) };
    unsafe { *gd_out = gd };
    let mut rec = ptr::null_mut();
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            crate::try_status!(sift_pg_w5a_mcxt_alloc_huge(
                gd.data_len as usize,
                &mut rec,
                eb
            ));
            sift_pg_w5a_part_read_granule_into((*p_ptr).rel, part, g, want, &gd, rec.cast(), eb)
        });
    }
    rec.cast()
}
