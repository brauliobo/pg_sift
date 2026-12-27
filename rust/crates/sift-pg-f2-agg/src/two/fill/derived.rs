//! Two-level preagg derived-list binding, stored cube selection, month/day split combination,
//! and lookup validation (`two_preagg_derived.c`).

use crate::guard::run_ffi;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::derived_bind::{derived_list_elem_leaf, derived_outputs_match};

use crate::common::{err_failed, err_status, finish_out};
use crate::preagg::elem::CSiftPreaggPredBind;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::source::small::sift_r3_rs_derived_list_close_mvcc_cache;
use crate::two::core::abi::{
    CSiftDerivedListBindCtx, CSiftPreaggStored, CSiftTwoExtPlan, CTwoLookupValidation,
    CTwoPartBind, CTwoPreaggCtx, CTwoQualCacheEntry, CTwoUnRun, TWO_PREAGG_GRANULE,
    TWO_STAR_MAX_PAY, TWO_XELEM_COLS, apply_dlp_lookup_cert, check_derived_mvcc, dlh_bypass_leaf,
    dlh_fk_leaf, dlh_list_group1, dlh_lookup_relid, dlh_n_out, dlh_out_attnum, dlh_raw_key_leaf,
    dlp_lookup_stale, dlp_set_lookup_stale, dlp_set_mvcc_cached, dlp_source, dlp_where, offer_leaf,
    pg_list_ptrs, stored_slot,
};
use crate::two::core::pg::{
    sift_derived_list_granule_dependent, sift_f2pg_two_cache_close,
    sift_f2pg_two_derived_open_query, sift_f2pg_two_list_copy, sift_f2pg_two_list_free,
    sift_f2pg_two_list_lappend, sift_f2pg_two_mcxt_alloc, sift_f2pg_two_misc_op,
    sift_f2pg_two_pfree, sift_f2pg_two_quals_eval_pg, sift_f2pg_two_rdep_check,
    sift_f2pg_two_rel_id, sift_f2pg_two_rstat_inc, sift_f2pg_two_sort_stored,
    sift_f2pg_two_stored_candidates, sift_f2pg_two_stored_open, sift_f2pg_two_validation_open,
    sift_f2pg_two_validation_visit,
};
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListHdr;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_scope::preagg::lookup::deps_sec::sift_lookup_deps_has_slot_refs;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;

use super::derived_keys::two_preagg_derived_keys_match;

pub(super) use crate::consts::SIFT_PART_READ_PAGE_SZ;

#[inline]
pub(super) fn two_part_bind_worse(a: &CTwoPartBind, b: &CTwoPartBind) -> bool {
    a.cov_miss > b.cov_miss || (a.cov_miss == b.cov_miss && a.score >= b.score)
}

#[inline]
pub(crate) fn two_preagg_read_rel(pb: &CTwoPartBind, o: &CSiftF2GranOffer) -> *mut c_void {
    if !pb.derived.is_null() {
        // SAFETY: `pb.derived` checked non-null.
        unsafe { dlp_source(pb.derived) }
    } else if !pb.stored.is_null() {
        // SAFETY: `pb.stored` checked non-null.
        unsafe { (*pb.stored).index.cast() }
    } else {
        o.rel.cast()
    }
}

fn outputs_match(
    u: &CTwoUnRun,
    ext: &CSiftTwoExtPlan,
    o: &CSiftF2GranOffer,
    h: &SiftDerivedListHdr,
) -> bool {
    // SAFETY: `u.x` is valid.
    unsafe {
        let e = &(*u.x).elem;
        let nel = e.ncols.clamp(0, TWO_XELEM_COLS as c_int) as usize;
        let mut raw_leaf = [0i32; TWO_XELEM_COLS];
        let mut phys_leaf = [0i32; TWO_XELEM_COLS];
        for c in 0..nel {
            raw_leaf[c] = e.col_leaf[c];
            phys_leaf[c] = if raw_leaf[c] >= 0 {
                offer_leaf(o, raw_leaf[c])
            } else {
                -1
            };
        }
        let nj = ext.njexpr.max(0) as usize;
        let nh = dlh_n_out(h).min(2);
        let h_out = dlh_out_attnum(h);
        let h_raw = dlh_raw_key_leaf(h);
        derived_outputs_match(
            opt_slice(ext.jexpr_elem_slot, nj),
            opt_slice(ext.dead_lookup.jexpr_dead_pay, nj),
            &ext.dead_lookup.resid_dead_pay[..nel],
            &ext.dead_lookup.plan.out_attnum[..TWO_STAR_MAX_PAY],
            &h_out[..nh],
            &h_raw[..nh],
            ext.dead_lookup.raw_elem_cols,
            &raw_leaf[..nel],
            &phys_leaf[..nel],
        )
    }
}

unsafe fn quals_match(
    lctx: &mut CSiftDerivedListBindCtx,
    index: *mut HostRel,
    dlp: &SiftDerivedListPart,
    actual: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `index`, `dlp`, `lctx` are valid.
    unsafe {
        let index_oid = sift_f2pg_two_rel_id(index);
        let lookup_oid = dlh_lookup_relid(&dlp.hdr);
        let raw_where = dlp_where(dlp);
        let where_ptr = if raw_where.is_null() {
            c"".as_ptr()
        } else {
            raw_where
        };
        let where_bytes = CStr::from_ptr(where_ptr).to_bytes();
        let entries = pg_list_ptrs(lctx.qual_cache);
        for &ep in &entries {
            let e = &*ep.cast::<CTwoQualCacheEntry>();
            if e.index_oid == index_oid
                && e.lookup_relid == lookup_oid
                && CStr::from_ptr(e.where_str).to_bytes() == where_bytes
            {
                sift_f2pg_two_rstat_inc(1, 1);
                return e.matched;
            }
        }
        sift_f2pg_two_rstat_inc(2, 1);
        let matched = sift_f2pg_two_quals_eval_pg(lctx, index, lookup_oid, raw_where, actual, err);
        return_on_error!(err, false);
        let ent = sift_f2pg_two_mcxt_alloc(
            lctx.cache_cx,
            size_of::<CTwoQualCacheEntry>(),
            0,
            false,
            err,
        )
        .cast::<CTwoQualCacheEntry>();
        let wstr = sift_f2pg_two_mcxt_alloc(lctx.cache_cx, where_bytes.len() + 1, 0, false, err)
            .cast::<u8>();
        if ent.is_null() || wstr.is_null() || err_failed(err) {
            return false;
        }
        sift_pg_base::guard::write_cstr(wstr, where_bytes.as_ref());
        *ent = CTwoQualCacheEntry {
            index_oid,
            lookup_relid: lookup_oid,
            where_str: wstr.cast::<c_char>(),
            matched,
            _pad: [0; 7],
        };
        lctx.qual_cache = sift_f2pg_two_list_lappend(
            lctx.cache_cx,
            lctx.qual_cache,
            ent.cast::<c_void>(),
            false,
            err,
        );
        !err_failed(err) && matched
    }
}

pub(crate) unsafe fn derived_list_matches_lctx(
    lctx: &mut CSiftDerivedListBindCtx,
    o: &CSiftF2GranOffer,
    source: *mut c_void,
    dlp: &SiftDerivedListPart,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `lctx.u` is valid.
    unsafe {
        let u = &*lctx.u;
        let gleaf = (*u.x).elem.group_leaf;
        if gleaf < 0 {
            return false;
        }
        if dlh_list_group1(&dlp.hdr) != offer_leaf(o, gleaf) + 1 {
            return false;
        }
        let mapped = !lctx.ext.is_null()
            && (*lctx.ext).dead_left_dim >= 0
            && (*lctx.ext).dead_lookup.plan.lookup_relid != 0;
        if !mapped {
            return true;
        }
        let ext = &*lctx.ext;
        let bypass = if ext.mapped_raw_leaf < 0 {
            -1
        } else {
            offer_leaf(o, ext.mapped_raw_leaf)
        };
        dlh_lookup_relid(&dlp.hdr) == ext.dead_lookup.plan.lookup_relid
            && dlh_bypass_leaf(&dlp.hdr) == bypass
            && two_preagg_derived_keys_match(u, ext, o, &dlp.hdr, err)
            && !err_failed(err)
            && outputs_match(u, ext, o, &dlp.hdr)
            && quals_match(
                lctx,
                source.cast(),
                dlp,
                ext.dead_lookup.plan.static_quals.cast(),
                err,
            )
    }
}

pub(crate) unsafe fn derived_list_bind_part_rs(
    lctx: &mut CSiftDerivedListBindCtx,
    o: &CSiftF2GranOffer,
    source: *mut c_void,
    part: *const c_void,
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    err: *mut SiftErrBuf,
) -> *mut SiftDerivedListPart {
    // SAFETY: `lctx.u`, `source`, `part`, `o` are valid.
    unsafe {
        let mapped = !lctx.ext.is_null()
            && (*lctx.ext).dead_left_dim >= 0
            && (*lctx.ext).dead_lookup.plan.lookup_relid != 0;
        if (!mapped && record.is_null()) || (*(*lctx.u).x).elem.group_leaf < 0 {
            return ptr::null_mut();
        }
        let mut dlp = sift_f2pg_two_derived_open_query(source, part, err);
        if dlp.is_null() || err_failed(err) {
            return ptr::null_mut();
        }
        if mapped {
            if !check_derived_mvcc(
                &mut lctx.mvcc_cache,
                lctx.cache_cx,
                dlp,
                stored,
                record,
                o.snap,
                err,
            ) {
                let _ = sift_f2pg_two_misc_op(2, dlp.cast::<c_void>(), ptr::null_mut(), err);
                return ptr::null_mut();
            }
        } else {
            apply_dlp_lookup_cert(dlp, stored, record);
            dlp_set_lookup_stale(dlp, false);
            dlp_set_mvcc_cached(dlp, true);
        }
        if derived_list_matches_lctx(lctx, o, source, &*dlp, err) && !err_failed(err) {
            return dlp;
        }
        let _ = sift_f2pg_two_misc_op(4, (&raw mut dlp).cast::<c_void>(), ptr::null_mut(), err);
        ptr::null_mut()
    }
}

/// Binds a derived-list section for `o` (`sift_derived_list_bind_part`).
///
/// # Safety
/// All pointers follow the `two_preagg_derived.h` contract.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_list_bind_part(
    lctx: *mut CSiftDerivedListBindCtx,
    o: *const CSiftF2GranOffer,
    source: *mut c_void,
    part: *const c_void,
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    out: *mut *mut SiftDerivedListPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut res = ptr::null_mut();
    let _ = {
        let _f = || {
            if !lctx.is_null() && !o.is_null() {
                // SAFETY: checked non-null.
                res = unsafe {
                    derived_list_bind_part_rs(&mut *lctx, &*o, source, part, stored, record, err)
                };
            }
            Ok(())
        };
        unsafe { run_ffi(err, _f) }
    };
    // SAFETY: `out` and `err` are valid.
    unsafe { finish_out(out, err, res) }
}

/// Opens candidate stored preagg indexes for `ctx` (`two_preagg_open_stored`).
///
/// # Safety
/// `ctx` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_preagg_open_stored(
    ctx: *mut CTwoPreaggCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = {
        let _f = || {
            if ctx.is_null() {
                return Ok(());
            }
            // SAFETY: `ctx` checked non-null.
            unsafe {
                let cr = &mut *ctx;
                let ur = &*cr.u;
                let gleaf = (*ur.x).elem.group_leaf;
                if gleaf < 0 {
                    return Ok(());
                }
                let heap = ur.vet_heap;
                let ispec = &*cr.inner_spec;
                let oids_list = sift_f2pg_two_stored_candidates(
                    heap,
                    ispec.derived_list_preagg,
                    ispec.derived_list_veto,
                    err,
                );
                return_on_error!(err, Ok(()));
                let mut oids_buf = [0u32; 64];
                let n = sift_f2pg_two_list_copy(
                    oids_list,
                    true,
                    oids_buf.as_mut_ptr().cast::<c_void>(),
                    64,
                );
                let mut oids_vec = Vec::new();
                let oids: &[u32] = if n <= 64 {
                    &oids_buf[..n.max(0) as usize]
                } else {
                    oids_vec.resize(n as usize, 0u32);
                    sift_f2pg_two_list_copy(
                        oids_list,
                        true,
                        oids_vec.as_mut_ptr().cast::<c_void>(),
                        n,
                    );
                    &oids_vec
                };
                sift_f2pg_two_list_free(oids_list);
                for &oid in oids {
                    let stored = sift_f2pg_two_mcxt_alloc(
                        ptr::null_mut(),
                        size_of::<CSiftPreaggStored>(),
                        0,
                        true,
                        err,
                    )
                    .cast::<CSiftPreaggStored>();
                    if stored.is_null() || err_failed(err) {
                        return Ok(());
                    }
                    let opened = sift_f2pg_two_stored_open(
                        stored,
                        heap,
                        ur.host,
                        oid,
                        ispec.fact_quals,
                        gleaf,
                        err,
                    );
                    if err_failed(err) {
                        sift_f2pg_two_pfree(stored.cast::<c_void>());
                        return Ok(());
                    }
                    if opened {
                        cr.stored = sift_f2pg_two_list_lappend(
                            ptr::null_mut(),
                            cr.stored,
                            stored.cast::<c_void>(),
                            false,
                            err,
                        );
                        return_on_error!(err, Ok(()));
                        cr.stored_granules |= (*stored).granularity == TWO_PREAGG_GRANULE;
                    } else {
                        sift_f2pg_two_pfree(stored.cast::<c_void>());
                    }
                }
                sift_f2pg_two_sort_stored(cr, err);
            }
            Ok(())
        };
        unsafe { run_ffi(err, _f) }
    };
    err_status(err)
}

unsafe fn close_validations_rs(validations: *mut PgList, err: *mut SiftErrBuf) {
    if validations.is_null() {
        return;
    }
    // SAFETY: `validations` is a PG `List *` of `CTwoLookupValidation *`.
    unsafe {
        for &vp in &pg_list_ptrs(validations) {
            let v = &*vp.cast::<CTwoLookupValidation>();
            sift_f2pg_two_cache_close(v.cache, err);
            return_on_error!(err);
        }
    }
}

/// Closes open lookup validation caches (`sift_derived_list_close_validations`).
///
/// # Safety
/// `validations` must be null or a valid PG `List *`; `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_list_close_validations(
    validations: *mut PgList,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = {
        let _f = || {
            // SAFETY: `validations` is a PG list of validation entries.
            unsafe { close_validations_rs(validations, err) };
            Ok(())
        };
        unsafe { run_ffi(err, _f) }
    };
    err_status(err)
}

pub(super) unsafe fn detach_derived_cubes(
    ctx: &mut CTwoPreaggCtx,
    clear_list: bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `ctx.derived_cubes` linked list is valid in `ctx.pcx`.
    unsafe {
        if !ctx.derived_cubes.is_null() {
            if !ctx.derived_shared {
                let mut dp = (*ctx.derived_cubes).derived;
                let _ =
                    sift_f2pg_two_misc_op(4, (&raw mut dp).cast::<c_void>(), ptr::null_mut(), err);
                (*ctx.derived_cubes).derived = dp;
            }
            let mut cand = ctx.derived_cubes;
            while !cand.is_null() {
                (*cand).derived = ptr::null_mut();
                cand = (*cand).next;
            }
            if clear_list {
                ctx.derived_cubes = ptr::null_mut();
            }
        }
        ctx.pb.derived = ptr::null_mut();
        ctx.derived_shared = false;
    }
}

/// Closes stored preaggs, validation caches, and MVCC caches (`two_preagg_close_stored`).
///
/// # Safety
/// `ctx` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_preagg_close_stored(
    ctx: *mut CTwoPreaggCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = {
        let _f = || {
            if ctx.is_null() {
                return Ok(());
            }
            // SAFETY: `ctx` checked non-null.
            unsafe {
                let cr = &mut *ctx;
                if !cr.list_bind.is_null() {
                    close_validations_rs((*cr.list_bind).validations, err);
                }
                detach_derived_cubes(cr, true, err);
                if !cr.list_bind.is_null() {
                    let _ =
                        sift_r3_rs_derived_list_close_mvcc_cache((*cr.list_bind).mvcc_cache, err);
                    (*cr.list_bind).mvcc_cache = ptr::null_mut();
                }
                if !cr.stored_shared && !cr.stored.is_null() {
                    for &st in &pg_list_ptrs(cr.stored) {
                        let _ = sift_f2pg_two_misc_op(0, st, ptr::null_mut(), err);
                    }
                }
            }
            Ok(())
        };
        unsafe { run_ffi(err, _f) }
    };
    err_status(err)
}

/// Resolves the physical or derived leaf index of element column `col` (`sift_derived_list_elem_leaf`).
///
/// # Safety
/// `u` and `o` must be valid; `ext` and `derived` may be null.
pub(crate) unsafe fn sift_derived_list_elem_leaf(
    u: *const CTwoUnRun,
    ext: *const CSiftTwoExtPlan,
    o: *const CSiftF2GranOffer,
    derived: *const SiftDerivedListPart,
    col: c_int,
) -> c_int {
    if u.is_null() || o.is_null() {
        return -1;
    }
    // SAFETY: `u`, `o`, and optional `ext`/`derived` are valid per caller contract.
    unsafe {
        let ur = &*u;
        let offer = &*o;
        let x = &*ur.x;
        let raw = x.elem.col_leaf[col as usize];
        let phys = if raw >= 0 { offer_leaf(offer, raw) } else { -1 };
        let mapped = !derived.is_null()
            && !ext.is_null()
            && (*ext).dead_left_dim >= 0
            && (*ext).dead_lookup.plan.lookup_relid != 0;
        let (je_slot, je_dead, resid_dead, plan_out) = if ext.is_null() {
            (&[][..], &[][..], &[][..], &[][..])
        } else {
            let e = &*ext;
            let nj = e.njexpr.max(0) as usize;
            let nel = x.elem.ncols.clamp(0, TWO_XELEM_COLS as c_int) as usize;
            (
                opt_slice(e.jexpr_elem_slot, nj),
                opt_slice(e.dead_lookup.jexpr_dead_pay, nj),
                &e.dead_lookup.resid_dead_pay[..nel],
                &e.dead_lookup.plan.out_attnum[..TWO_STAR_MAX_PAY],
            )
        };
        let hdr_out_arr;
        let hdr_out = if derived.is_null() {
            &[][..]
        } else {
            let d = &*derived;
            hdr_out_arr = dlh_out_attnum(&d.hdr);
            &hdr_out_arr[..dlh_n_out(&d.hdr).min(2)]
        };
        derived_list_elem_leaf(
            mapped,
            raw,
            phys,
            je_slot,
            je_dead,
            resid_dead,
            plan_out,
            hdr_out,
            col.max(0) as usize,
        )
    }
}

/// Checks whether a granule/part has no variant exceptions on derived-list leaves (`sift_derived_list_gran_ok`).
///
/// # Safety
/// `derived`, `pbind`, and `o` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_gran_ok(
    derived: *const SiftDerivedListPart,
    pbind: *const CSiftPreaggPredBind,
    o: *const CSiftF2GranOffer,
) -> bool {
    if derived.is_null() || pbind.is_null() || o.is_null() {
        return false;
    }
    // SAFETY: checked non-null.
    unsafe {
        let h = &(*derived).hdr;
        let pb = &*pbind;
        let offer = &*o;
        let leaves = [dlh_fk_leaf(h), dlh_list_group1(h) - 1];
        if offer.gd.is_null() {
            let ng = (*offer.desc.cast::<CSiftPartDesc>()).ngranules;
            for &leaf in &leaves {
                for g in 0..ng {
                    if sift_f2_exc_has(pb.exc.cast(), pb.nexc, g, leaf) {
                        return false;
                    }
                }
            }
            return true;
        }
        for &leaf in &leaves {
            if sift_f2_exc_has(pb.exc.cast(), pb.nexc, offer.g, leaf) {
                return false;
            }
        }
        true
    }
}

pub(crate) unsafe fn derived_list_granule_current_rs(
    lctx: &mut CSiftDerivedListBindCtx,
    lookup: *mut SiftDerivedListPart,
    o: *const CSiftF2GranOffer,
    record: *const SiftDerivedRecord,
    err: *mut SiftErrBuf,
) -> bool {
    if lookup.is_null() {
        return true;
    }
    // SAFETY: `lookup` and `o` are valid.
    unsafe {
        if !dlp_lookup_stale(lookup) {
            return true;
        }
        let offer = &*o;
        let slot = stored_slot(record, offer.g);
        let _ = sift_f2pg_two_misc_op(5, lookup.cast::<c_void>(), ptr::null_mut(), err);
        return_on_error!(err, false);
        if !sift_derived_list_granule_dependent(lookup, slot) {
            return true;
        }
        if record.is_null() || !sift_lookup_deps_has_slot_refs(lookup, slot) {
            return false;
        }
        sift_f2pg_two_validation_visit();
        let src_rel = dlp_source(lookup);
        let oid = sift_f2pg_two_rel_id(src_rel.cast());
        let mut cache: *mut c_void = ptr::null_mut();
        let mut found = false;
        for &ep in &pg_list_ptrs(lctx.validations) {
            let e = &*ep.cast::<CTwoLookupValidation>();
            if e.index == oid && e.snapshot == offer.snap {
                cache = e.cache;
                found = true;
                break;
            }
        }
        if !found {
            let cx = (*lctx.validation_mem).root_cx;
            let opened =
                sift_f2pg_two_validation_open(src_rel.cast(), o, cx, lctx.validation_mem, err);
            return_on_error!(err, false);
            if !opened.is_null() {
                let v =
                    sift_f2pg_two_mcxt_alloc(cx, size_of::<CTwoLookupValidation>(), 0, true, err)
                        .cast::<CTwoLookupValidation>();
                if v.is_null() || err_failed(err) {
                    return false;
                }
                (*v).index = oid;
                (*v).snapshot = offer.snap;
                (*v).cache = opened;
                lctx.validations = sift_f2pg_two_list_lappend(
                    cx,
                    lctx.validations,
                    v.cast::<c_void>(),
                    false,
                    err,
                );
                return_on_error!(err, false);
                cache = opened;
            }
        }
        if cache.is_null() {
            return false;
        }
        sift_f2pg_two_rdep_check(lookup, slot, cache, err) && !err_failed(err)
    }
}

/// Validates that a stale derived-list granule has no dirty lookup deps (`sift_derived_list_granule_current`).
///
/// # Safety
/// Pointers must be valid per `two_preagg_derived.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_derived_list_granule_current(
    lctx: *mut CSiftDerivedListBindCtx,
    lookup: *mut SiftDerivedListPart,
    o: *const CSiftF2GranOffer,
    record: *const SiftDerivedRecord,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ok = false;
    let _ = {
        let _f = || {
            if !lctx.is_null() && !o.is_null() {
                // SAFETY: checked non-null.
                ok = unsafe { derived_list_granule_current_rs(&mut *lctx, lookup, o, record, err) };
            }
            Ok(())
        };
        unsafe { run_ffi(err, _f) }
    };
    // SAFETY: `out` and `err` are valid.
    unsafe { finish_out(out, err, ok) }
}

pub(crate) use super::derived_try::*;
