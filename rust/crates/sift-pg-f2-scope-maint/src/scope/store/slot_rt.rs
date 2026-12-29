use super::hot_cache_mvcc::{sift_scope_exact_cache_get, sift_scope_exact_cache_put};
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
use super::state::{sift_rs_f2b_exact_mask, sift_rs_f2b_gen_map_find, sift_rs_f2b_gen_map_put};
use super::structs::{CScopeParts, CScopeSlot};
use crate::f2::consts::{SIFT_PART_DESC_KNOWN_SECTIONS, SIFT_PART_DESC_VARIANT_EXC};
use crate::f2::cube::abi::SiftScopeOwnersC;
use crate::f2::cube::pairmap::{sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners};
use crate::guard::opt_slice_mut;
use crate::scope::store::Phase;
use crate::scope::store::cfg::api::sift_f2s_predicate_want;
use crate::scope::store::cfg::structs::{CChunkRef, CGranuleView, CScopeCfgFull};
use crate::scope::store::delta::api::sift_f2s_slot_dirty;
use crate::scope::store::delta::rt::{sift_host_pg_mcxt_reset, sift_pg_mcxt_of};
use crate::scope::store::dims::ent_slot::sift_rs_f2b_slot_bisect;
use crate::scope::store::lineage::api::sift_f2s_lazy_slot_load;
use crate::scope::store::list::meas_rt::CVariantExcSummary;
use crate::scope::store::pg::sift_pg_w4_granule_open_part;
use crate::scope::store::types::{CGenMap, sift_pg_rel_locator_copy};
use core::ffi::c_char;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::ffi::{CByteRange, CRelFileLocator, CSiftGranuleDesc};
use sift_f2_scope_store::dims_slot_ent_exec::plan_header_batch;
use sift_f2_scope_store::ent_slot_alg::plan_chunk_project;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
const SIFT_PART_DESC_EXACT_MASK: u32 = 4;
use crate::f2::consts::SLOT_BATCH_MAX_GRANS;
const SLOT_BATCH_MAX_BYTES: usize = 131_072;
use crate::abi::consts::SEC_GRANULES;
use crate::f2::consts::SEC_VARIANT_EXC;
#[cfg(feature = "testing")]
pub(crate) static SIFT_F2S_META_PROBE_STEPS: super::CStaticCell<i64> = super::CStaticCell::new(0);
pub(crate) unsafe fn sift_f2s_slot_of(
    p_ptr: *mut CScopeParts,
    gidx: u32,
    g: &mut u32,
) -> *mut CScopeSlot {
    unsafe {
        let (p, mut idx) = (&*p_ptr, 0u32);
        let found = sift_rs_f2b_slot_bisect(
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
        );
        if found {
            p.s.add(idx as usize)
        } else {
            sift_f2s_lazy_slot_load(p_ptr, gidx, g).cast()
        }
    }
}
pub(crate) unsafe fn sift_f2s_gen_map_init(gm_ptr: *mut CGenMap, expected: u32) {
    unsafe {
        let cap = sift_f2_scope_store::slot_dims::gen_map_capacity(expected);
        let gm = &mut *gm_ptr;
        pg_global::call(|eb| {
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
pub(crate) unsafe fn sift_f2s_gen_map_put(gm_ptr: *mut CGenMap, part_gen: u64, val: u32) {
    unsafe {
        let gm = &*gm_ptr;
        let steps = sift_rs_f2b_gen_map_put(gm.gen_arr, gm.val_arr, gm.mask, part_gen, val);
        #[cfg(feature = "testing")]
        {
            *SIFT_F2S_META_PROBE_STEPS.as_ptr() += i64::from(steps);
        }
        let _ = steps;
    }
}
pub(crate) unsafe fn sift_f2s_gen_map_find(
    gm_ptr: *const CGenMap,
    part_gen: u64,
    val: &mut u32,
) -> bool {
    unsafe {
        let gm = &*gm_ptr;
        sift_rs_f2b_gen_map_find(
            opt_slice(gm.gen_arr, (gm.mask as usize) + 1),
            opt_slice(gm.val_arr, (gm.mask as usize) + 1),
            gm.mask,
            part_gen,
            val,
        )
    }
}
pub(crate) unsafe fn sift_f2s_slot_of_gen(
    p_ptr: *mut CScopeParts,
    part_gen: u64,
) -> *mut CScopeSlot {
    unsafe {
        let (p, gm, gm_n) = (
            &*p_ptr,
            &mut *parts_field::<CGenMap>(p_ptr, OFF_PARTS_GEN_MAP),
            &mut *parts_field::<i32>(p_ptr, OFF_PARTS_GEN_MAP_N),
        );
        if *gm_n != p.n {
            let old = sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr));
            if gm.gen_arr.is_null() || ((p.n as u32) * 2) > gm.mask + 1 {
                sift_f2s_gen_map_init(gm, (p.n.max(1) as u32) * 2);
                *gm_n = 0;
            }
            for i in (*gm_n)..p.n {
                let si = p.s.add(i as usize);
                let (sg, mut have) = ((*si).part_gen, 0u32);
                if sg != 0
                    && (!(sift_f2s_gen_map_find(gm, sg, &mut have))
                        || (!(sift_f2s_slot_dirty(p_ptr, p.s.add(have as usize).cast()))
                            && sift_f2s_slot_dirty(p_ptr, si.cast())))
                {
                    sift_f2s_gen_map_put(gm, sg, i as u32);
                }
            }
            *gm_n = p.n;
            let _ = sift_pg_mcxt_switch(old);
        }
        let mut at = 0u32;
        if part_gen != 0 && sift_f2s_gen_map_find(gm, part_gen, &mut at) {
            p.s.add(at as usize)
        } else {
            ptr::null_mut()
        }
    }
}
pub(crate) unsafe fn sift_f2s_slot_exc(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    n_out: &mut u32,
) -> *const CVariantExcSummary {
    unsafe {
        let s = &mut *s_ptr.cast::<CScopeSlotFull>();
        if (s.d.section_flags & (SIFT_PART_DESC_KNOWN_SECTIONS | SIFT_PART_DESC_VARIANT_EXC))
            == SIFT_PART_DESC_KNOWN_SECTIONS
        {
            *n_out = 0;
            return ptr::null();
        }
        if !s.exc_read {
            let old = sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr));
            let part = slot_part_open(p_ptr, s_ptr);
            let (mut raw, mut len) = (ptr::null_mut(), 0u64);
            pg_rs_call((*p_ptr).rel, |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w5a_part_read_section(
                        (*p_ptr).rel,
                        part,
                        SEC_VARIANT_EXC,
                        &mut raw,
                        &mut len,
                    ),
                )
            });
            s.exc = raw.cast();
            s.nexc = if raw.is_null() {
                0
            } else {
                (len / (size_of::<CVariantExcSummary>() as u64)) as u32
            };
            s.exc_read = true;
            let _ = sift_pg_mcxt_switch(old);
        }
        *n_out = s.nexc;
        s.exc
    }
}
pub(crate) unsafe fn sift_f2s_slot_leaf_exact(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    phys: i32,
) -> bool {
    unsafe {
        if phys < 0 {
            return false;
        }
        let s = &*s_ptr.cast::<CScopeSlotFull>();
        if (s.d.section_flags & (SIFT_PART_DESC_KNOWN_SECTIONS | SIFT_PART_DESC_VARIANT_EXC))
            == SIFT_PART_DESC_KNOWN_SECTIONS
        {
            return true;
        }
        if (s.d.section_flags & SIFT_PART_DESC_EXACT_MASK) != 0 && phys < 64 {
            return ((s.d.variant_exact_mask >> phys) & 1) != 0;
        }
        let mut loc = CRelFileLocator::default();
        sift_pg_rel_locator_copy((*p_ptr).rel, &mut loc);
        let mut mask = 0u64;
        if phys < 64 && sift_scope_exact_cache_get(&loc, s.part_gen, &mut mask) {
            return ((mask >> phys) & 1) != 0;
        }
        let mut n = 0u32;
        let ex = sift_f2s_slot_exc(p_ptr, s_ptr, &mut n);
        let cols: Vec<u32> = (0..n as usize).map(|i| (*ex.add(i)).col as u32).collect();
        let exact = sift_rs_f2b_exact_mask(&cols[..n as usize], phys as u32, &mut mask);
        sift_scope_exact_cache_put(&loc, s.part_gen, mask);
        exact
    }
}
unsafe fn read_headers(p_ptr: *mut CScopeParts, s_ptr: *mut CScopeSlot, g: u32, hdrlen: u32) {
    unsafe {
        let (p, s) = (&*p_ptr, &*s_ptr.cast::<CScopeSlotFull>());
        let dir = sift_f2s_slot_gdesc(p_ptr, s_ptr, g);
        let gs = sift_pg_w5a_part_section(s.part, SEC_GRANULES);
        let end = (s.first + s.count).min(s.phys_first + s.ng);
        let room = sift_pg_w5a_batch_room(p_ptr, SLOT_BATCH_MAX_BYTES);
        let avail = (end - g).min(SLOT_BATCH_MAX_GRANS as u32);
        Phase::ReadHeaders.visit();
        let (off, entries) = ((*gs).off, opt_slice(dir, avail as usize));
        let mut headers = [(0, 0, false); SLOT_BATCH_MAX_GRANS];
        for (dst, di) in headers.iter_mut().zip(entries) {
            *dst = (
                di.data_off,
                di.data_len,
                sift_pg_w5a_part_granule_fits(s.part, gs, di),
            );
        }
        let planned =
            plan_header_batch(off, hdrlen, entries.len(), room, &headers[..entries.len()]);
        let mut ranges = [CByteRange::default(); SLOT_BATCH_MAX_GRANS];
        let count = planned.map(|batch| {
            for (dst, &(off, len, dst_off)) in ranges.iter_mut().zip(&batch) {
                *dst = CByteRange { off, len, dst_off };
            }
            batch.len() as u32
        });
        pg_rs_call(p.rel, |eb| {
            let Ok(cx) =
                ensure_parts_cx(p_ptr, OFF_PARTS_BATCH_CX, c"sift scope batch headers", eb)
            else {
                return SiftStatus::ErrHostPropagate;
            };
            crate::try_status!(sift_host_pg_mcxt_reset(cx, eb));
            let Ok(n) = count else {
                return crate::status_of(
                    eb,
                    sift_pg_w5a_corrupt(
                        p.rel,
                        c"Granule of the scope base lies outside its section.".as_ptr(),
                    ),
                );
            };
            let mut hdrs = ptr::null_mut();
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5a_batch_alloc(&*p_ptr, cx, (n as usize) * (hdrlen as usize), &mut hdrs)
            ));
            *parts_field::<*mut c_char>(p_ptr, OFF_PARTS_BATCH_HEADERS) = hdrs;
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5a_part_read_ranges(p.rel, s.part, ranges.as_ptr(), n as i32, hdrs)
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
pub(crate) unsafe fn sift_f2s_build_view(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    gd_out: &mut CSiftGranuleDesc,
) -> CGranuleView {
    unsafe {
        let (p, s) = (&*p_ptr, &*s_ptr.cast::<CScopeSlotFull>());
        let hdrlen = sift_pg_w5a_part_granule_hdrlen(s.part);
        Phase::BuildView.visit();
        let slot_idx = s_ptr.offset_from(p.s) as i32;
        let (bslot, bg0, bg1) = (
            *parts_field::<i32>(p_ptr, OFF_PARTS_BATCH_SLOT),
            *parts_field::<u32>(p_ptr, OFF_PARTS_BATCH_G0),
            *parts_field::<u32>(p_ptr, OFF_PARTS_BATCH_G1),
        );
        if bslot != slot_idx || g < bg0 || g >= bg1 {
            read_headers(p_ptr, s_ptr, g, hdrlen);
        }
        let gd = *sift_f2s_slot_gdesc(p_ptr, s_ptr, g);
        *gd_out = gd;
        let bg0_now = *parts_field::<u32>(p_ptr, OFF_PARTS_BATCH_G0);
        let hdrs = *parts_field::<*mut c_char>(p_ptr, OFF_PARTS_BATCH_HEADERS);
        let rec = hdrs.add(((g - bg0_now) as usize) * (hdrlen as usize));
        let mut gv: CGranuleView = FromZeros::new_zeroed();
        pg_rs_call(p.rel, |eb| {
            if !sift_pg_w5a_part_granule_head_ok(s.part, rec, &gd) {
                return crate::status_of(
                    eb,
                    sift_pg_w5a_corrupt(
                        p.rel,
                        c"Granule of the scope base does not start with its header.".as_ptr(),
                    ),
                );
            }
            crate::status_of(
                eb,
                sift_pg_w4_granule_open_part(p.rel, s.part, rec, gd.data_len, &gd, &mut gv),
            )
        });
        #[cfg(feature = "testing")]
        {
            let pid = sift_pg_base::pg::externs::MyProcPid;
            let generation = s.part_gen;
            let base = (*sift_pg_w5a_part_section(s.part, SEC_GRANULES)).off + gd.data_off;
            let count = usize::from(*gv.hdr.byte_add(6).cast::<u16>());
            let chunks = opt_slice(gv.hdr.add(1).cast::<CChunkRef>(), count);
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
}
pub(crate) unsafe fn sift_f2s_project(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    view: &mut CGranuleView,
    want: *mut bool,
) {
    unsafe {
        let (p, s, refs, want) = {
            let n = usize::from((*view.hdr).nchunks);
            (
                &*p_ptr,
                &*s_ptr.cast::<CScopeSlotFull>(),
                core::slice::from_raw_parts(view.hdr.add(1).cast::<CChunkRef>(), n),
                opt_slice_mut(want, n.saturating_sub(1)),
            )
        };
        let nchunks = refs.len();
        let base = (*sift_pg_w5a_part_section(s.part, SEC_GRANULES)).off
            + (*sift_f2s_slot_gdesc(p_ptr, s_ptr, g)).data_off;
        let old = crate::guard::opt_slice(view.chunks, nchunks);
        Phase::Project.visit();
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
                crate::try_status!(crate::status_of(
                    eb,
                    sift_pg_w5a_batch_alloc(&*p_ptr, cur_cx, bytes, &mut buf)
                ));
                crate::try_status!(crate::status_of(
                    eb,
                    sift_pg_w5a_part_read_ranges(
                        p.rel,
                        s.part,
                        ranges.as_ptr(),
                        ranges.len() as i32,
                        buf
                    )
                ));
                for r in planned {
                    #[cfg(feature = "testing")]
                    super::pg_leaf::span(&format!(
                        "read {} {} {g} {} {} {}",
                        core::ptr::read(&raw const sift_pg_base::pg::externs::MyProcPid),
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
pub(crate) unsafe fn sift_f2s_em_needed(p: &CScopeParts) -> bool {
    unsafe {
        if !p.build.is_null() {
            sift_pg_w5a_scope_build_em_live(p.build)
        } else {
            (*p.sc.cast::<CScopeCfgFull>()).time_leaf >= 0
        }
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_f2s_member_owned(p: &CScopeParts, member: i64) -> bool {
    unsafe {
        if p.pm.is_null() {
            return true;
        }
        let mut has = false;
        pg_rs_call(p.rel, |eb| {
            let mut it = SiftScopeOwnersC::default();
            crate::try_status!(crate::status_of(
                eb,
                sift_rs_f2a_spm_owners(p.pm.cast(), member, &mut it)
            ));
            let mut ord = 0u32;
            crate::status_of(eb, sift_rs_f2a_spm_next(&mut it, &mut ord, &mut has))
        });
        has
    }
}
pub(crate) unsafe fn sift_f2s_members_any_owned(
    p: &CScopeParts,
    member: *const i64,
    member_null: *const u8,
    n: u32,
    r_ptr: *mut CScopeRowsFull,
) -> bool {
    unsafe {
        if p.pm.is_null() {
            return true;
        }
        let pm = &*p.pm.cast::<crate::f2::cube::abi::SiftScopePairMapC>();
        let mut found = false;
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
                let mut it = SiftScopeOwnersC::default();
                crate::try_status!(crate::status_of(
                    eb,
                    sift_rs_f2a_spm_owners(p.pm.cast(), m, &mut it)
                ));
                let orig = it;
                let mut ok = it.pos < it.end;
                if ok && !pm.probe.is_null() && !pm.scope_keys.is_null() {
                    let mut ord = 0u32;
                    crate::try_status!(crate::status_of(
                        eb,
                        sift_rs_f2a_spm_next(&mut it, &mut ord, &mut ok)
                    ));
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
        found
    }
}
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
    unsafe {
        let part = slot_part_open(p_ptr, s_ptr);
        let ncols = ((*part).hdr.ncols) as usize;
        ptr::write_bytes(gv_ptr, 0, 1);
        let gv = &mut *gv_ptr;
        gv.p = p_ptr;
        gv.s = s_ptr;
        gv.g = g;
        gv.want = want;
        gv.batch = batch;
        if batch {
            gv.v = sift_f2s_build_view(p_ptr, s_ptr, g, &mut gv.gd);
            let mut first_buf = Vec::new();
            let first_ptr = if !((*p_ptr).predicate).is_null() {
                first_buf.resize(ncols.max(1), false);
                sift_f2s_predicate_want(p_ptr, s_ptr.cast(), first_buf.as_mut_ptr());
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
            sift_f2s_project(p_ptr, s_ptr, g, &mut gv.v, first_ptr);
        } else {
            if !((*p_ptr).predicate).is_null() {
                sift_f2s_predicate_want(p_ptr, s_ptr.cast(), want);
            }
            let rec = sift_f2s_slot_granule_cols(p_ptr, s_ptr, g, want, &mut gv.gd);
            pg_rs_call((*p_ptr).rel, |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w4_granule_open_part(
                        (*p_ptr).rel,
                        part,
                        rec,
                        gv.gd.data_len,
                        &gv.gd,
                        &mut gv.v,
                    ),
                )
            });
            gv.projected_all = true;
        }
    }
}
pub(crate) fn sift_f2s_view_project_member(gv: &mut CGranViewWrap, member_phys: i32) {
    unsafe {
        if gv.projected_all || !gv.batch || member_phys < 0 {
            return;
        }
        let chunks = {
            *(&raw const gv.v)
                .byte_add(24)
                .cast::<*const *const c_char>()
        };
        if !chunks.is_null() && !(*chunks.add((member_phys + 1) as usize)).is_null() {
            return;
        }
        let part = slot_part_open(gv.p, gv.s);
        let ncols = ((*part).hdr.ncols) as usize;
        let mut mw = vec![false; ncols.max(1)];
        mw[member_phys as usize] = true;
        sift_f2s_project(gv.p, gv.s, gv.g, &mut gv.v, mw.as_mut_ptr());
    }
}
pub(crate) unsafe fn sift_f2s_view_project_all(gv_ptr: *mut CGranViewWrap) {
    unsafe {
        let gv = &mut *gv_ptr;
        if gv.projected_all || !gv.batch {
            return;
        }
        sift_f2s_project(gv.p, gv.s, gv.g, &mut gv.v, gv.want);
        gv.projected_all = true;
    }
}
pub(crate) unsafe fn sift_f2s_slot_granule_cols(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    want: *const bool,
    gd_out: *mut CSiftGranuleDesc,
) -> *mut c_char {
    unsafe {
        let part = slot_part_open(p_ptr, s_ptr);
        Phase::SlotGranuleCols.visit();
        let gd = *sift_f2s_slot_gdesc(p_ptr, s_ptr, g);
        *gd_out = gd;
        let mut rec = ptr::null_mut();
        pg_rs_call((*p_ptr).rel, |eb| {
            crate::try_status!(crate::status_of(
                eb,
                sift_pg_w5a_mcxt_alloc_huge(gd.data_len as usize, &mut rec)
            ));
            crate::status_of(
                eb,
                sift_pg_w5a_part_read_granule_into((*p_ptr).rel, part, g, want, &gd, rec.cast()),
            )
        });
        rec.cast()
    }
}
