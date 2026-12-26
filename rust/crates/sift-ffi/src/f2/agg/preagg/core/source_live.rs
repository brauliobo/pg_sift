//! Column-delta digest, live-dirty check, granule record resolution, and live parts (`preagg_source.c`).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_f2_agg::preagg::source_rank::{dv_masks_equal, live_part_eligible};

use super::abi::{
    CLivePart, CSiftAggBaseParts, CSiftDerivedLeafInput, CSiftPlanSnapshot, CSiftPreaggStored,
    SEC_PREAGG, SEC_PREAGG_ROLLUP, SIFT_COV_CORRECT, SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV,
    SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_UNSETTLED_DV,
    SIFT_GRANULE_ROWS, SIFT_PREAGG_FB_COL_DELTA_MISMATCH, SIFT_PREAGG_FB_COL_DELTA_PENDING_DELETE,
    SIFT_PREAGG_FB_COL_DELTA_UNAPPLIED, SIFT_PREAGG_FB_DV_MISMATCH, SIFT_PREAGG_FB_DV_UNSETTLED,
    SIFT_PREAGG_FB_GRANULE_NOT_STORED, SIFT_PREAGG_FB_NONE, SIFT_PREAGG_FB_OPEN_FAILED,
    SIFT_PREAGG_FB_PART_NOT_STORED, SIFT_PREAGG_FB_PENDING_DELETE, SIFT_PREAGG_FB_RECORD_UNCOVERED,
    SIFT_PREAGG_GRANULE, SIFT_VIS_PART_SETTLED_DV, SPV_LIVE_DV,
};
use super::host::{
    has_err, pg_alloc_cur, pg_env, pg_rel_info, pg_snapshot_is_mvcc, run_pg_ret,
    sift_derived_classify_leaf, sift_pg_pp_call_c, sift_pg_pp_note_stat, sift_preagg_cd_slot,
    sift_r3_pg_count_index_scan,
};
use super::source::{
    derived_payload_slot, preagg_dv_current, preagg_offer_reads_partials,
    preagg_record_covers_offer,
};
use super::source_ledger::{
    gran_baseline_inner, stored_cd_inner, stored_ensure_ledger_inner, stored_part_inner,
    stored_record, whole_part_ok,
};
use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::f2_derived_compact_ffi::derived::sift_proj_part_meets_pend;
use crate::f2c_preagg_derived_ffi::delta_rows_api::sift_preagg_has_pending_row;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2d_storage_ffi::part_vis_ffi::{sift_vis_part_class, sift_vis_snap_xmin};
use crate::f2e_f2agg_ffi::abi_readers::part_hdr_dims;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::r3_aex_ffi::agg_abi::CSiftDeltaStats;
use crate::r3_ajsp_ffi::maint_inspect::sift_maint_rel_obs_note_preagg;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_r3_dv_mask64;
use crate::r3_f2as_ffi::proj_host_store::sift_r3_rs_agg_host_base;

pub(crate) unsafe fn cd_slot_digest(cd: *const c_void, slot: u32) -> [u64; 3] {
    // SAFETY: non-throwing cd_slot read.
    let d = unsafe { sift_preagg_cd_slot(cd, slot) };
    [d.h0, d.h1, d.delta_cut]
}

pub(crate) unsafe fn cd_granule_digest(
    patch: *const c_void,
    bloom: u64,
    inputs: *const c_void,
    store: *const c_void,
    err: *mut SiftErrBuf,
) -> [u64; 3] {
    let mut d = super::host::CSiftPreaggCdDigest::default();
    // SAFETY: guarded cd_granule_digest.
    unsafe {
        sift_pg_pp_call_c(
            13,
            patch.cast_mut(),
            inputs.cast_mut(),
            store.cast_mut(),
            ptr::addr_of_mut!(d).cast(),
            bloom,
            0,
            err,
        );
    }
    [d.h0, d.h1, d.delta_cut]
}

#[inline]
pub(crate) const fn cd_is_zero(d: [u64; 3]) -> bool {
    d[0] == 0 && d[1] == 0
}

#[inline]
pub(crate) const fn cd_equal(a: [u64; 3], b: [u64; 3]) -> bool {
    a[0] == b[0] && a[1] == b[1]
}

pub(crate) unsafe fn cd_matches_offer_inner(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    att_bloom: u64,
    inputs: *const c_void,
    has_applied_out: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: pointers valid per contract.
    unsafe {
        let or = &*o;
        let has_batch_cd = !record.is_null() && ((*record).link.flags & SIFT_DERIVED_BATCH_CD) != 0;
        let applied = if has_batch_cd {
            let cd = stored_cd_inner(stored, record, err);
            if has_err(err) {
                return false;
            }
            cd_slot_digest(cd, derived_payload_slot(&*record, or.g))
        } else {
            [0; 3]
        };
        let has_applied = !cd_is_zero(applied);
        let eff_bloom = if has_applied || inputs.is_null() {
            if !stored.is_null() {
                (*stored).att_bloom
            } else {
                0
            }
        } else {
            att_bloom
        };
        let eff_inputs = if has_applied || inputs.is_null() {
            if !stored.is_null() {
                (*stored).inputs
            } else {
                ptr::null()
            }
        } else {
            inputs
        };
        let rel_patch = !stored.is_null()
            && !or.patch.is_null()
            && ((*or
                .patch
                .cast::<crate::f2e_f2agg_ffi::preagg_live_ffi::CLiveGranMap>())
            .attnum_bloom
                & eff_bloom)
                != 0;
        if !has_applied_out.is_null() {
            *has_applied_out = false;
        }
        if !rel_patch && !has_applied {
            return true;
        }
        let cur = cd_granule_digest(
            or.patch,
            eff_bloom,
            eff_inputs,
            (*stored).binding.store,
            err,
        );
        if has_err(err) || !cd_equal(cur, applied) {
            return false;
        }
        if !has_applied_out.is_null() {
            *has_applied_out = has_applied;
        }
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_gran_live_dirty(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    att_bloom: u64,
    inputs: *const c_void,
) -> bool {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |err| {
            let has_src_dead = !record.is_null() && (*record).link.src_ndead > 0;
            if stored.is_null() || !(*stored).live || (*stored).granularity != SIFT_PREAGG_GRANULE {
                return false;
            }
            let or = &*o;
            if or.pend_hit
                || !cd_matches_offer_inner(
                    stored,
                    record,
                    o,
                    att_bloom,
                    inputs,
                    ptr::null_mut(),
                    err,
                )
            {
                return true;
            }
            if has_err(err) {
                return false;
            }
            if !or.dead.is_null() || has_src_dead {
                let mut dead = [0u64; SIFT_DV_MASK_WORDS];
                let mut prior = [0u64; SIFT_DV_MASK_WORDS];
                let nwords = if !or.gd.is_null() {
                    (usize::from((*or.gd).nrows) + 63) / 64
                } else {
                    SIFT_DV_MASK_WORDS
                };
                if has_src_dead {
                    if or.gd.is_null()
                        || ((*record).link.flags
                            & (SIFT_DERIVED_GRANULE_PAYLOAD | SIFT_DERIVED_UNSETTLED_DV))
                            != 0
                    {
                        return true;
                    }
                    let bg = gran_baseline_inner(stored, record, o, err);
                    if has_err(err) {
                        return false;
                    }
                    if !bg.is_null() {
                        let mut dummy = 0u16;
                        sift_r3_dv_mask64(
                            bg.cast(),
                            ptr::null_mut(),
                            prior.as_mut_ptr(),
                            &mut dummy,
                            err,
                        );
                        if has_err(err) {
                            return false;
                        }
                    }
                }
                if !or.dead.is_null() {
                    let mut dummy = 0u16;
                    sift_r3_dv_mask64(or.dead.cast(), or.snap, dead.as_mut_ptr(), &mut dummy, err);
                    if has_err(err) {
                        return false;
                    }
                }
                return dead[..nwords] != prior[..nwords];
            }
            false
        })
    }
}

unsafe fn packed_granule_current(
    stored: *mut CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    mask: &[u64; SIFT_DV_MASK_WORDS],
    dead: u32,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: pointers valid.
    unsafe {
        let rr = &*record;
        if rr.link.src_ndead == 0 || (rr.link.flags & SIFT_DERIVED_UNSETTLED_DV) != 0 {
            return dead == 0;
        }
        let dg = gran_baseline_inner(stored, record, o, err);
        if has_err(err) || dg.is_null() {
            return dead == 0;
        }
        // SiftDvGran.ndead is at offset 0 (u16)
        let dg_ndead = *dg.cast::<u16>();
        if dg_ndead == 0 {
            return dead == 0;
        }
        let mut baseline = [0u64; SIFT_DV_MASK_WORDS];
        let mut bn = 0u16;
        sift_r3_dv_mask64(
            dg.cast(),
            ptr::null_mut(),
            baseline.as_mut_ptr(),
            &mut bn,
            err,
        );
        !has_err(err) && dv_masks_equal(u32::from(bn), &baseline, dead, mask)
    }
}

pub(crate) unsafe fn stored_granule_why_inner(
    stored: *mut CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
    why: *mut u32,
    err: *mut SiftErrBuf,
) -> *const SiftDerivedRecord {
    let set_why = |w: u32| {
        if !why.is_null() {
            // SAFETY: `why` checked non-null.
            unsafe { *why = w };
        }
    };
    // SAFETY: `stored` and `o` are valid.
    unsafe {
        set_why(SIFT_PREAGG_FB_NONE);
        let sr = &mut *stored;
        let or = &*o;
        let mut mask = [0u64; SIFT_DV_MASK_WORDS];
        let mut dead_u16 = 0u16;
        if !or.dead.is_null() {
            sift_r3_dv_mask64(
                or.dead.cast(),
                or.snap,
                mask.as_mut_ptr(),
                &mut dead_u16,
                err,
            );
            if has_err(err) {
                return ptr::null();
            }
        }
        let dead = u32::from(dead_u16);
        if sift_preagg_has_pending_row(o.cast()) {
            set_why(SIFT_PREAGG_FB_PENDING_DELETE);
            return ptr::null();
        }
        if !or.patch.is_null()
            && !or.px.is_null()
            && ((*or
                .patch
                .cast::<crate::f2e_f2agg_ffi::preagg_live_ffi::CLiveGranMap>())
            .attnum_bloom
                & sr.att_bloom)
                != 0
        {
            set_why(SIFT_PREAGG_FB_COL_DELTA_PENDING_DELETE);
            return ptr::null();
        }
        if !stored_ensure_ledger_inner(stored, err) || has_err(err) {
            set_why(SIFT_PREAGG_FB_OPEN_FAILED);
            return ptr::null();
        }
        let desc = &*or.desc.cast::<SiftPartDesc>();
        let rec = if sr.granularity != SIFT_PREAGG_GRANULE
            && sr.ledger.header.link_mode != SIFT_DERIVED_GRANULE_LINKS
        {
            let r = stored_record(stored, desc.part_gen, 0, false, err);
            if r.is_null() || has_err(err) || (*r).link.derived_gen == 0 {
                set_why(SIFT_PREAGG_FB_PART_NOT_STORED);
                return ptr::null();
            }
            if !preagg_record_covers_offer(stored, r, o) {
                set_why(SIFT_PREAGG_FB_RECORD_UNCOVERED);
                return ptr::null();
            }
            if or.gd.is_null()
                || !(((*r).link.flags & SIFT_DERIVED_BATCH_DV) != 0
                    || preagg_offer_reads_partials(stored, r, o))
            {
                if !or.patch.is_null()
                    && ((*or
                        .patch
                        .cast::<crate::f2e_f2agg_ffi::preagg_live_ffi::CLiveGranMap>())
                    .attnum_bloom
                        & sr.att_bloom)
                        != 0
                {
                    set_why(SIFT_PREAGG_FB_COL_DELTA_UNAPPLIED);
                    return ptr::null();
                }
                if ((*r).link.flags & SIFT_DERIVED_BATCH_CD) != 0 || !preagg_dv_current(&*r, desc) {
                    set_why(SIFT_PREAGG_FB_PART_NOT_STORED);
                    return ptr::null();
                }
                return r;
            }
            r
        } else {
            let r = stored_record(stored, desc.part_gen, or.g, false, err);
            if r.is_null() || has_err(err) || (*r).link.derived_gen == 0 {
                set_why(SIFT_PREAGG_FB_GRANULE_NOT_STORED);
                return ptr::null();
            }
            r
        };
        let rr = &*rec;
        if (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0
            || (!or.patch.is_null()
                && ((*or
                    .patch
                    .cast::<crate::f2e_f2agg_ffi::preagg_live_ffi::CLiveGranMap>())
                .attnum_bloom
                    & sr.att_bloom)
                    != 0)
        {
            let cur = cd_granule_digest(or.patch, sr.att_bloom, sr.inputs, sr.binding.store, err);
            let cd = stored_cd_inner(stored, rec, err);
            if has_err(err) {
                return ptr::null();
            }
            let applied = cd_slot_digest(cd, derived_payload_slot(rr, or.g));
            if !cd_equal(cur, applied) {
                set_why(SIFT_PREAGG_FB_COL_DELTA_MISMATCH);
                return ptr::null();
            }
        }
        if (rr.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) == 0 {
            if !packed_granule_current(stored, rec, o, &mask, dead, err) {
                set_why(SIFT_PREAGG_FB_DV_MISMATCH);
                return ptr::null();
            }
            return rec;
        }
        if rr.link.src_ndead != dead {
            set_why(SIFT_PREAGG_FB_DV_MISMATCH);
            return ptr::null();
        }
        if dead != 0
            && (rr.link.src_dv_gen != desc.dv_gen
                || sift_vis_part_class(or.desc.cast(), false, sift_vis_snap_xmin(or.snap))
                    > SIFT_VIS_PART_SETTLED_DV as c_int)
        {
            set_why(SIFT_PREAGG_FB_DV_UNSETTLED);
            return ptr::null();
        }
        rec
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_record_section(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> u16 {
    // SAFETY: pointers valid.
    if !record.is_null() && unsafe { preagg_offer_reads_partials(stored, record, o) } {
        SEC_PREAGG_ROLLUP
    } else {
        SEC_PREAGG
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_record_open(
    stored: *const CSiftPreaggStored,
    rel: *mut c_void,
    part: *const c_void,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> *mut c_void {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null_mut(), |err| {
            let tag = sift_preagg_record_section(stored, record, o);
            let mut out: *mut c_void = ptr::null_mut();
            sift_pg_pp_call_c(
                8,
                rel,
                part.cast_mut(),
                ptr::addr_of_mut!(out).cast(),
                ptr::null_mut(),
                u64::from(tag),
                0,
                err,
            );
            out
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_elem_granule(
    stored: *mut CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
) -> *const SiftDerivedRecord {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null(), |err| {
            let sr = &*stored;
            let or = &*o;
            let rel_patch = !or.patch.is_null()
                && ((*or
                    .patch
                    .cast::<crate::f2e_f2agg_ffi::preagg_live_ffi::CLiveGranMap>())
                .attnum_bloom
                    & sr.att_bloom)
                    != 0;
            let cov = sift_derived_classify_leaf(&CSiftDerivedLeafInput {
                pruned: false,
                has_derived: true,
                live_enabled: sr.live
                    && sr.granularity == SIFT_PREAGG_GRANULE
                    && !pg_env().serializable
                    && pg_snapshot_is_mvcc(or.snap),
                has_prior_cd: false,
                cd_matches: false,
                prior_cd_ready: false,
                has_col_delta: rel_patch,
                has_dv_delta: !or.dead.is_null() || or.pend_hit,
                baseline_valid: true,
                has_rel_edit: false,
                delta_bounded: true,
            });
            if cov == SIFT_COV_CORRECT {
                let mut dummy: CSiftDeltaStats = core::mem::zeroed();
                return live_record_inner(stored, or.desc.cast(), or.g, &mut dummy, err);
            }
            stored_granule_why_inner(stored, o, ptr::null_mut(), err)
        })
    }
}

pub(crate) unsafe fn stored_scan_inner(stored: *mut CSiftPreaggStored, err: *mut SiftErrBuf) {
    // SAFETY: `stored` is valid.
    unsafe {
        let sr = &mut *stored;
        if !sr.scanned {
            let oid = pg_rel_info(sr.index, false, err).oid;
            if has_err(err) {
                return;
            }
            sift_r3_pg_count_index_scan(sr.index);
            sift_pg_pp_call_c(
                18,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                u64::from(oid),
                0,
                err,
            );
            sift_maint_rel_obs_note_preagg(pg_env().dbid, oid, 1, 0, 0);
            sr.scanned = true;
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_scan(stored: *mut CSiftPreaggStored) {
    // SAFETY: runs inside PG FFI frame.
    unsafe { run_pg_ret(ptr::null_mut(), (), |eb| stored_scan_inner(stored, eb)) }
}

pub(crate) unsafe fn live_record_inner(
    stored: *mut CSiftPreaggStored,
    desc: *const SiftPartDesc,
    granule: u32,
    coverage: *mut CSiftDeltaStats,
    err: *mut SiftErrBuf,
) -> *const SiftDerivedRecord {
    // SAFETY: pointers valid.
    unsafe {
        let sr = &*stored;
        let dr = &*desc;
        let r = if sr.live {
            stored_record(stored, dr.part_gen, granule, false, err)
        } else {
            stored_part_inner(stored, desc, err)
        };
        if has_err(err) {
            return ptr::null();
        }
        if !r.is_null()
            && (*r).link.derived_gen != 0
            && (sr.granularity == SIFT_PREAGG_GRANULE
                || sr.has_lookup
                || whole_part_ok(sr, &*r, dr))
        {
            return r;
        }
        if dr.level > 0 && !coverage.is_null() {
            copy_cstr_to_buf(&mut (*coverage).reason, b"missing_generation");
        }
        ptr::null()
    }
}

pub(crate) fn copy_cstr_to_buf(dst: &mut [c_char; 40], src: &[u8]) {
    let n = src.len().min(dst.len() - 1);
    for i in 0..n {
        dst[i] = src[i] as c_char;
    }
    dst[n] = 0;
}

pub(crate) unsafe fn live_parts_inner(
    stored: *mut CSiftPreaggStored,
    heap: *mut c_void,
    base: *mut c_void,
    store: *mut c_void,
    plan: *mut *const CSiftPlanSnapshot,
    filter: *const CSiftF2GranOffer,
    total: *mut c_int,
    count: *mut c_int,
    coverage: *mut CSiftDeltaStats,
    err: *mut SiftErrBuf,
) -> *mut CLivePart {
    // SAFETY: pointers valid.
    unsafe {
        if !stored_ensure_ledger_inner(stored, err) || has_err(err) {
            *total = 0;
            *count = 0;
            return ptr::null_mut();
        }
        let sr = &*stored;
        let snap = (*filter).snap;
        let host_s = super::abi::CSiftAggProjHost::for_base(
            if heap == base { ptr::null_mut() } else { heap },
            base,
            snap,
            store,
            sr.att_bloom,
            filter.cast(),
            sr.live,
        );
        let mut parts: CSiftAggBaseParts = core::mem::zeroed();
        sift_r3_rs_agg_host_base(
            ptr::addr_of!(host_s).cast(),
            plan.cast(),
            false,
            ptr::addr_of_mut!(parts).cast(),
            err,
        );
        if has_err(err) {
            *total = 0;
            *count = 0;
            return ptr::null_mut();
        }
        sift_pg_pp_note_stat(105);
        let pn = parts.n.max(0) as usize;
        let units = pg_alloc_cur(pn.max(1) * size_of::<CLivePart>(), false).cast::<CLivePart>();
        let mut n = 0usize;
        let pl = *plan;
        for i in 0..pn {
            let d = parts.part.add(i);
            let dr = &*d;
            let seg = *parts.part_seg.add(i) as usize;
            let px = *parts.seg_pdel.add(seg);
            let vis = *parts.vis.add(i);
            let del_heard = vis == SPV_LIVE_DV
                && sift_pg_pp_call_c(16, base, heap, snap, ptr::null_mut(), 0, 0, err);
            if has_err(err) {
                return ptr::null_mut();
            }
            let meets_pend = !sr.live && sift_proj_part_meets_pend(d.cast(), px.cast());
            let has_pdel_and_cd =
                heap != base && !px.is_null() && (*(*pl).tails.add(seg)).has_col_delta;
            if !live_part_eligible(
                dr.level,
                dr.nrows as u32,
                SIFT_GRANULE_ROWS as u32,
                u32::from(dr.flags),
                vis,
                sr.live,
                del_heard,
                *parts.cd_bloom.add(i),
                sr.att_bloom,
                meets_pend,
                has_pdel_and_cd,
            ) {
                continue;
            }
            let r = if !sr.cursor.is_null() {
                ptr::null()
            } else {
                live_record_inner(stored, d.cast(), 0, coverage, err)
            };
            if has_err(err) {
                return ptr::null_mut();
            }
            if sr.cursor.is_null() && r.is_null() {
                continue;
            }
            *units.add(n) = CLivePart {
                desc: d.cast(),
                record: r,
                entry: (*pl).partitions.add(seg * 192).cast(),
                tail: if sr.live {
                    (*pl).tails.add(seg)
                } else {
                    ptr::null()
                },
                pending: px,
                version: (*pl).manifest_version,
            };
            n += 1;
        }
        *total = parts.n;
        *count = n as c_int;
        units
    }
}

pub(crate) unsafe fn part_hdr_ngranules(part: *const c_void) -> u32 {
    // SAFETY: delegates to `abi_readers::part_hdr_dims`.
    unsafe { part_hdr_dims(part).1 }
}
