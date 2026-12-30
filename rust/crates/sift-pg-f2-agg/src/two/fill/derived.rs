use super::derived_keys::two_preagg_derived_keys_match;
use crate::common::{call_eb, finish_out};
pub(super) use crate::consts::SIFT_PART_READ_PAGE_SZ;
use crate::guard::run_ffi;
use crate::preagg::elem::CSiftPreaggPredBind;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::source::small::sift_r3_rs_derived_list_close_mvcc_cache;
use crate::two::core::abi::{
    CSiftDerivedListBindCtx, CSiftPreaggStored, CSiftTwoExtPlan, CTwoLookupValidation,
    CTwoPartBind, CTwoPreaggCtx, CTwoQualCacheEntry, CTwoUnRun, TWO_STAR_MAX_PAY, TWO_XELEM_COLS,
    apply_dlp_lookup_cert, check_derived_mvcc, dlh_bypass_leaf, dlh_fk_leaf, dlh_list_group1,
    dlh_lookup_relid, dlh_n_out, dlh_out_attnum, dlh_raw_key_leaf, dlp_lookup_stale,
    dlp_set_lookup_stale, dlp_set_mvcc_cached, dlp_source, dlp_where, offer_leaf, pg_list_ptrs,
    stored_slot,
};
use crate::two::core::pg::{
    sift_derived_list_granule_dependent, sift_f2pg_two_cache_close,
    sift_f2pg_two_derived_open_query, sift_f2pg_two_list_copy, sift_f2pg_two_list_free,
    sift_f2pg_two_list_lappend, sift_f2pg_two_mcxt_alloc, sift_f2pg_two_pfree,
    sift_f2pg_two_quals_eval_pg, sift_f2pg_two_rdep_check, sift_f2pg_two_rel_id,
    sift_f2pg_two_rstat_inc, sift_f2pg_two_sort_stored, sift_f2pg_two_stored_candidates,
    sift_f2pg_two_stored_open, sift_f2pg_two_validation_open, sift_f2pg_two_validation_visit,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::derived_bind::{derived_list_elem_leaf, derived_outputs_match};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::{SiftDerivedListHdr, SiftDerivedListPart};
use sift_pg_f2_scope::preagg::lookup::deps_sec::sift_lookup_deps_has_slot_refs;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
#[inline]
pub(super) fn two_part_bind_worse(a: &CTwoPartBind, b: &CTwoPartBind) -> bool {
    a.cov_miss > b.cov_miss || (a.cov_miss == b.cov_miss && a.score >= b.score)
}
#[inline]
pub(crate) fn two_preagg_read_rel(pb: &CTwoPartBind, o: &CSiftF2GranOffer) -> *mut c_void {
    unsafe {
        if !pb.derived.is_null() {
            dlp_source(pb.derived)
        } else if !pb.stored.is_null() {
            (*pb.stored).index.cast()
        } else {
            o.rel.cast()
        }
    }
}
fn outputs_match(
    u: &CTwoUnRun,
    ext: &CSiftTwoExtPlan,
    o: &CSiftF2GranOffer,
    h: &SiftDerivedListHdr,
) -> bool {
    unsafe {
        let e = &(*u.x).elem;
        let nel = e.ncols.clamp(0, TWO_XELEM_COLS as i32) as usize;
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
) -> Result<bool, SiftError> {
    unsafe {
        let index_oid = sift_f2pg_two_rel_id(index);
        let lookup_oid = dlh_lookup_relid(&dlp.hdr);
        let raw_where = dlp_where(dlp);
        let where_ptr = if raw_where.is_null() {
            c"".as_ptr()
        } else {
            raw_where
        };
        let where_bytes = sift_pg_base::cstr::cstr_bytes(where_ptr);
        for &ep in &pg_list_ptrs(lctx.qual_cache) {
            let e = &*ep.cast::<CTwoQualCacheEntry>();
            if e.index_oid == index_oid
                && e.lookup_relid == lookup_oid
                && sift_pg_base::cstr::cstr_bytes(e.where_str) == where_bytes
            {
                sift_f2pg_two_rstat_inc(1, 1);
                return Ok(e.matched);
            }
        }
        sift_f2pg_two_rstat_inc(2, 1);
        let matched = call_eb(|eb| {
            sift_f2pg_two_quals_eval_pg(lctx, index, lookup_oid, raw_where, actual, &mut *eb)
        })?;
        let ent = call_eb(|eb| {
            sift_f2pg_two_mcxt_alloc(lctx.cache_cx, size_of::<CTwoQualCacheEntry>(), 0, false, eb)
        })?
        .cast::<CTwoQualCacheEntry>();
        let wstr = call_eb(|eb| {
            sift_f2pg_two_mcxt_alloc(lctx.cache_cx, where_bytes.len() + 1, 0, false, eb)
        })?
        .cast::<u8>();
        if ent.is_null() || wstr.is_null() {
            return Ok(false);
        }
        sift_pg_base::guard::write_cstr(wstr, where_bytes.as_ref());
        *ent = CTwoQualCacheEntry {
            index_oid,
            lookup_relid: lookup_oid,
            where_str: wstr.cast::<c_char>(),
            matched,
            _pad: [0; 7],
        };
        lctx.qual_cache = call_eb(|eb| {
            sift_f2pg_two_list_lappend(lctx.cache_cx, lctx.qual_cache, ent.cast(), false, eb)
        })?;
        Ok(matched)
    }
}
pub(crate) unsafe fn derived_list_matches_lctx(
    lctx: &mut CSiftDerivedListBindCtx,
    o: &CSiftF2GranOffer,
    source: *mut c_void,
    dlp: &SiftDerivedListPart,
) -> Result<bool, SiftError> {
    unsafe {
        let u = &*lctx.u;
        let gleaf = (*u.x).elem.group_leaf;
        if gleaf < 0 || dlh_list_group1(&dlp.hdr) != offer_leaf(o, gleaf) + 1 {
            return Ok(false);
        }
        let mapped = !lctx.ext.is_null()
            && (*lctx.ext).dead_left_dim >= 0
            && (*lctx.ext).dead_lookup.plan.lookup_relid != 0;
        if !mapped {
            return Ok(true);
        }
        let ext = &*lctx.ext;
        let bypass = if ext.mapped_raw_leaf < 0 {
            -1
        } else {
            offer_leaf(o, ext.mapped_raw_leaf)
        };
        Ok(
            dlh_lookup_relid(&dlp.hdr) == ext.dead_lookup.plan.lookup_relid
                && dlh_bypass_leaf(&dlp.hdr) == bypass
                && two_preagg_derived_keys_match(u, ext, o, &dlp.hdr)?
                && outputs_match(u, ext, o, &dlp.hdr)
                && quals_match(
                    lctx,
                    source.cast(),
                    dlp,
                    ext.dead_lookup.plan.static_quals.cast(),
                )?,
        )
    }
}
pub(crate) unsafe fn derived_list_bind_part_rs(
    lctx: &mut CSiftDerivedListBindCtx,
    o: &CSiftF2GranOffer,
    source: *mut c_void,
    part: *const sift_abi::handles::SiftPart,
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
) -> Result<*mut SiftDerivedListPart, SiftError> {
    unsafe {
        let mapped = !lctx.ext.is_null()
            && (*lctx.ext).dead_left_dim >= 0
            && (*lctx.ext).dead_lookup.plan.lookup_relid != 0;
        if (!mapped && record.is_null()) || (*(*lctx.u).x).elem.group_leaf < 0 {
            return Ok(ptr::null_mut());
        }
        let mut dlp = call_eb(|eb| sift_f2pg_two_derived_open_query(source, part.cast(), eb))?;
        if dlp.is_null() {
            return Ok(ptr::null_mut());
        }
        if mapped {
            let mvcc_ok = call_eb(|eb| {
                check_derived_mvcc(
                    &mut lctx.mvcc_cache,
                    lctx.cache_cx,
                    dlp,
                    stored,
                    record,
                    o.snap,
                    &mut *eb,
                )
            })?;
            if !mvcc_ok {
                sift_pg_base::pg::error::pg_try(|eb| {
                    sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_close(
                        dlp.cast(),
                        eb,
                    )
                })?;
                return Ok(ptr::null_mut());
            }
        } else {
            apply_dlp_lookup_cert(&mut *dlp, stored, record);
            dlp_set_lookup_stale(dlp, false);
            dlp_set_mvcc_cached(dlp, true);
        }
        if derived_list_matches_lctx(lctx, o, source, &*dlp)? {
            return Ok(dlp);
        }
        sift_pg_base::pg::error::pg_try(|eb| {
            sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_release(
                (&raw mut dlp).cast(),
                eb,
            )
        })?;
        Ok(ptr::null_mut())
    }
}
pub unsafe extern "C" fn sift_rs_derived_list_bind_part(
    lctx: *mut CSiftDerivedListBindCtx,
    o: *const CSiftF2GranOffer,
    source: *mut sift_abi::HostRel,
    part: *const sift_abi::handles::SiftPart,
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    out: *mut *mut SiftDerivedListPart,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut res = ptr::null_mut();
        let st = run_ffi(err, || -> Result<(), SiftError> {
            if !lctx.is_null() && !o.is_null() {
                res = derived_list_bind_part_rs(
                    &mut *lctx,
                    &*o,
                    source.cast(),
                    part.cast(),
                    stored,
                    record,
                )?;
            }
            Ok(())
        });
        if st.is_ok() {
            finish_out(out, err, res)
        } else {
            st
        }
    }
}
pub unsafe extern "C" fn sift_rs_two_preagg_open_stored(
    ctx: *mut CTwoPreaggCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || -> Result<(), SiftError> {
            if ctx.is_null() {
                return Ok(());
            }
            let cr = &mut *ctx;
            let ur = &*cr.u;
            let gleaf = (*ur.x).elem.group_leaf;
            if gleaf < 0 {
                return Ok(());
            }
            let (heap, ispec) = (ur.vet_heap, &*cr.inner_spec);
            let oids_list = call_eb(|eb| {
                sift_f2pg_two_stored_candidates(
                    heap,
                    ispec.derived_list_preagg,
                    ispec.derived_list_veto,
                    eb,
                )
            })?;
            let mut oids_buf = [0u32; 64];
            let n = sift_f2pg_two_list_copy(oids_list, true, oids_buf.as_mut_ptr().cast(), 64);
            let mut oids_vec = Vec::new();
            let oids: &[u32] = if n <= 64 {
                &oids_buf[..n.max(0) as usize]
            } else {
                oids_vec.resize(n as usize, 0u32);
                sift_f2pg_two_list_copy(oids_list, true, oids_vec.as_mut_ptr().cast(), n);
                &oids_vec
            };
            sift_f2pg_two_list_free(oids_list);
            for &oid in oids {
                let stored = call_eb(|eb| {
                    sift_f2pg_two_mcxt_alloc(
                        ptr::null_mut(),
                        size_of::<CSiftPreaggStored>(),
                        0,
                        true,
                        eb,
                    )
                })?
                .cast::<CSiftPreaggStored>();
                if stored.is_null() {
                    return Ok(());
                }
                let opened = match call_eb(|eb| {
                    sift_f2pg_two_stored_open(
                        stored,
                        heap,
                        ur.host,
                        oid,
                        ispec.fact_quals,
                        gleaf,
                        eb,
                    )
                }) {
                    Ok(v) => v,
                    Err(e) => {
                        sift_f2pg_two_pfree(stored.cast());
                        return Err(e);
                    }
                };
                if opened {
                    cr.stored = call_eb(|eb| {
                        sift_f2pg_two_list_lappend(
                            ptr::null_mut(),
                            cr.stored,
                            stored.cast(),
                            false,
                            eb,
                        )
                    })?;
                    cr.stored_granules |= sift_f2_agg::preagg::is_per_granule(
                        (*stored).granularity,
                        (*stored).has_lookup,
                    );
                } else {
                    sift_f2pg_two_pfree(stored.cast());
                }
            }
            call_eb(|eb| sift_f2pg_two_sort_stored(cr, eb))
        })
    }
}
unsafe fn close_validations_rs(validations: *mut PgList) -> Result<(), SiftError> {
    if validations.is_null() {
        return Ok(());
    }
    unsafe {
        for &vp in &pg_list_ptrs(validations) {
            let v = &*vp.cast::<CTwoLookupValidation>();
            call_eb(|eb| sift_f2pg_two_cache_close(v.cache, eb))?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_derived_list_close_validations(
    validations: *mut PgList,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { run_ffi(err, || close_validations_rs(validations)) }
}
pub(super) unsafe fn detach_derived_cubes(
    ctx: &mut CTwoPreaggCtx,
    clear_list: bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut release_res = Ok(());
        if !ctx.derived_cubes.is_null() {
            if !ctx.derived_shared {
                let mut dp = (*ctx.derived_cubes).derived;
                release_res = sift_pg_base::pg::error::pg_try(|eb| {
                    sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_release(
                        (&raw mut dp).cast(),
                        eb,
                    )
                });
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
        release_res
    }
}
pub unsafe extern "C" fn sift_rs_two_preagg_close_stored(
    ctx: *mut CTwoPreaggCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || -> Result<(), SiftError> {
            if ctx.is_null() {
                return Ok(());
            }
            let cr = &mut *ctx;
            if !cr.list_bind.is_null() {
                let _ = close_validations_rs((*cr.list_bind).validations);
            }
            let _ = detach_derived_cubes(cr, true);
            if !cr.list_bind.is_null() {
                let _ = call_eb(|eb| {
                    sift_r3_rs_derived_list_close_mvcc_cache((*cr.list_bind).mvcc_cache, eb)
                });
                (*cr.list_bind).mvcc_cache = ptr::null_mut();
            }
            if !cr.stored_shared && !cr.stored.is_null() {
                for &st in &pg_list_ptrs(cr.stored) {
                    let _ = sift_pg_base::pg::error::pg_try(|eb| {
                        sift_pg_f2_storage::storage::leaf::custom_scan::preagg_stored_close(st, eb)
                    });
                }
            }
            Ok(())
        })
    }
}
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
    unsafe {
        let (ur, offer) = (&*u, &*o);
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
            let nel = x.elem.ncols.clamp(0, TWO_XELEM_COLS as i32) as usize;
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
pub unsafe extern "C" fn sift_derived_list_gran_ok(
    derived: *const SiftDerivedListPart,
    pbind: *const CSiftPreaggPredBind,
    o: *const CSiftF2GranOffer,
) -> bool {
    if derived.is_null() || pbind.is_null() || o.is_null() {
        return false;
    }
    unsafe {
        let h = &(*derived).hdr;
        let (pb, offer) = (&*pbind, &*o);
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
) -> Result<bool, SiftError> {
    if lookup.is_null() {
        return Ok(true);
    }
    unsafe {
        if !dlp_lookup_stale(lookup) {
            return Ok(true);
        }
        let offer = &*o;
        let slot = stored_slot(record, offer.g);
        sift_pg_base::pg::error::pg_try(|eb| {
            sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_load_deps(
                lookup.cast(),
                eb,
            )
        })?;
        if !sift_derived_list_granule_dependent(lookup, slot) {
            return Ok(true);
        }
        if record.is_null() || !sift_lookup_deps_has_slot_refs(&*lookup, slot) {
            return Ok(false);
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
            let opened = call_eb(|eb| {
                sift_f2pg_two_validation_open(
                    src_rel.cast(),
                    &*o,
                    cx,
                    lctx.validation_mem,
                    &mut *eb,
                )
            })?;
            if !opened.is_null() {
                let v = call_eb(|eb| {
                    sift_f2pg_two_mcxt_alloc(cx, size_of::<CTwoLookupValidation>(), 0, true, eb)
                })?
                .cast::<CTwoLookupValidation>();
                if v.is_null() {
                    return Ok(false);
                }
                (*v).index = oid;
                (*v).snapshot = offer.snap;
                (*v).cache = opened;
                lctx.validations = call_eb(|eb| {
                    sift_f2pg_two_list_lappend(cx, lctx.validations, v.cast(), false, eb)
                })?;
                cache = opened;
            }
        }
        if cache.is_null() {
            return Ok(false);
        }
        call_eb(|eb| sift_f2pg_two_rdep_check(lookup, slot, cache, &mut *eb))
    }
}
pub unsafe extern "C" fn sift_rs_derived_list_granule_current(
    lctx: *mut CSiftDerivedListBindCtx,
    lookup: *mut SiftDerivedListPart,
    o: *const CSiftF2GranOffer,
    record: *const SiftDerivedRecord,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ok = false;
        let st = run_ffi(err, || -> Result<(), SiftError> {
            if !lctx.is_null() && !o.is_null() {
                ok = derived_list_granule_current_rs(&mut *lctx, lookup, o, record)?;
            }
            Ok(())
        });
        if st.is_ok() {
            finish_out(out, err, ok)
        } else {
            st
        }
    }
}
pub(crate) use super::derived_try::*;
