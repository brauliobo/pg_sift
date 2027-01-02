use super::derived_keys::two_preagg_derived_keys_match;
use crate::common::closed;
pub(super) use crate::consts::SIFT_PART_READ_PAGE_SZ;
use crate::preagg::core::abi::CSiftPreaggCovReq;
use crate::preagg::core::source_ledger::stored_sort;
use crate::preagg::elem::CSiftPreaggPredBind;
use crate::preagg::elem::range::whole_months;
use crate::source::small::sift_r3_rs_derived_list_close_mvcc_cache;
use crate::two::core::abi::{
    CSiftDerivedListBindCtx, CSiftPreaggStored, CSiftTwoExtPlan, CTwoLookupValidation, CTwoPartBind, CTwoPreaggCtx,
    CTwoQualCacheEntry, CTwoUnRun, TWO_KEY_ATTR, TWO_SAGG_C_TEXT, TWO_STAR_MAX_DIMS, TWO_STAR_MAX_PAY, TWO_XELEM_COLS,
    agg_class, apply_dlp_lookup_cert, check_derived_mvcc, stored_slot,
};
use crate::two::core::pg::{
    sift_derived_list_granule_dependent, sift_f2pg_two_cache_close, sift_f2pg_two_derived_open_query,
    sift_f2pg_two_list_copy, sift_f2pg_two_list_expr_type, sift_f2pg_two_list_free, sift_f2pg_two_list_lappend,
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_pfree, sift_f2pg_two_quals_eval_pg, sift_f2pg_two_rdep_check,
    sift_f2pg_two_rel_id, sift_f2pg_two_rstat_inc, sift_f2pg_two_stored_candidates, sift_f2pg_two_stored_open,
    sift_f2pg_two_validation_open, sift_f2pg_two_validation_visit,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, PgList};
use sift_f2_agg::two_preagg::derived_bind::{derived_list_elem_leaf, derived_outputs_match};
use sift_host::SiftError;
use sift_pg_agg_plan::plan::views::StarDimView;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::{SiftDerivedListHdr, SiftDerivedListPart};
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
#[inline]
pub(super) fn two_part_bind_worse(a: &CTwoPartBind, b: &CTwoPartBind) -> bool {
    a.cov_miss > b.cov_miss || (a.cov_miss == b.cov_miss && a.score >= b.score)
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_read_rel<'a>(pb: &CTwoPartBind, o: &GranuleOffer<'a>) -> &'a HostRel => {
    {
        if let Some(part) = pb.derived.as_ref() {
            &*part.source.cast()
        } else if let Some(st) = pb.stored.as_ref() {
            &*st.index
        } else {
            &*o.record().rel
        }
    }
    };
}
crate::scan::pg_safe_fns! {
    outputs_match(u: &CTwoUnRun, ext: &CSiftTwoExtPlan, o: &GranuleOffer<'_>, h: &SiftDerivedListHdr) -> bool => {
    {
        let e = &(&*u.x).elem;
        let nel = e.ncols.clamp(0, TWO_XELEM_COLS as i32) as usize;
        let mut raw_leaf = [0i32; TWO_XELEM_COLS];
        let mut phys_leaf = [0i32; TWO_XELEM_COLS];
        for c in 0..nel {
            raw_leaf[c] = e.col_leaf[c];
            phys_leaf[c] = if raw_leaf[c] >= 0 { o.leaf(raw_leaf[c]) } else { -1 };
        }
        let nj = ext.njexpr.max(0) as usize;
        let nh = usize::from(h.n_out).min(2);
        let h_out = h.out_attnum;
        let h_raw = h.raw_key_leaf.map(i32::from);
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
    };
}
fn quals_match(
    lctx: &mut CSiftDerivedListBindCtx,
    index: &HostRel,
    dlp: &SiftDerivedListPart,
    actual: Option<&PgList>,
) -> Result<bool, SiftError> {
    unsafe {
        let index_oid = sift_f2pg_two_rel_id(Some(index));
        let lookup_oid = dlp.hdr.lookup_relid;
        let raw_where = (*dlp).where_str.cast_const();
        let where_ptr = if raw_where.is_null() { c"".as_ptr() } else { raw_where };
        let where_bytes = sift_pg_base::cstr::cstr_bytes(where_ptr);
        for ep in sift_pg_base::pg::ast::list_iter_ptr::<CTwoQualCacheEntry>(lctx.qual_cache.cast()) {
            let e = &*ep;
            if e.index_oid == index_oid
                && e.lookup_relid == lookup_oid
                && sift_pg_base::cstr::cstr_bytes(e.where_str) == where_bytes
            {
                sift_f2pg_two_rstat_inc(1, 1);
                return Ok(e.matched);
            }
        }
        sift_f2pg_two_rstat_inc(2, 1);
        let matched = sift_f2pg_two_quals_eval_pg(
            lctx,
            index.as_ptr(),
            lookup_oid,
            raw_where,
            actual.map_or(ptr::null(), ptr::from_ref).cast_mut().cast(),
        )?;
        let ent = sift_f2pg_two_mcxt_alloc(lctx.cache_cx.as_ref(), size_of::<CTwoQualCacheEntry>(), 0, false)?
            .into_raw()
            .cast::<core::ffi::c_void>()
            .cast::<CTwoQualCacheEntry>();
        let wstr = sift_f2pg_two_mcxt_alloc(lctx.cache_cx.as_ref(), where_bytes.len() + 1, 0, false)?
            .into_raw()
            .cast::<core::ffi::c_void>()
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
        lctx.qual_cache = sift_f2pg_two_list_lappend(lctx.cache_cx, lctx.qual_cache, ent.cast(), false)?;
        Ok(matched)
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) derived_list_matches_lctx(lctx: &mut CSiftDerivedListBindCtx, o: &GranuleOffer<'_>, source: &HostRel, dlp: &SiftDerivedListPart,) -> Result<bool, SiftError> => {
    {
        let u = &*lctx.u;
        let gleaf = (&*u.x).elem.group_leaf;
        if gleaf < 0 || i32::from(dlp.hdr.list_group1) != o.leaf(gleaf) + 1 {
            return Ok(false);
        }
        let Some(ext) = lctx.ext.as_ref().filter(|e| e.dead_left_dim >= 0 && e.dead_lookup.plan.lookup_relid != 0)
        else {
            return Ok(true);
        };
        let bypass = if ext.mapped_raw_leaf < 0 { -1 } else { o.leaf(ext.mapped_raw_leaf) };
        Ok(dlp.hdr.lookup_relid == ext.dead_lookup.plan.lookup_relid
            && i32::from(dlp.hdr.bypass_leaf) == bypass
            && two_preagg_derived_keys_match(u, ext, o, &dlp.hdr)?
            && outputs_match(u, ext, o, &dlp.hdr)
            && quals_match(lctx, source, dlp, ext.dead_lookup.plan.static_quals.cast::<PgList>().as_ref())?)
    }
    };
}
pub(crate) fn derived_list_bind_part_rs(
    lctx: &mut CSiftDerivedListBindCtx,
    o: &GranuleOffer<'_>,
    source: &HostRel,
    part: &sift_abi::handles::SiftPart,
    stored: Option<&CSiftPreaggStored>,
    record: Option<&SiftDerivedRecord>,
) -> Result<Option<ptr::NonNull<SiftDerivedListPart>>, SiftError> {
    unsafe {
        let mapped = lctx.ext.as_ref().is_some_and(|e| e.dead_left_dim >= 0 && e.dead_lookup.plan.lookup_relid != 0);
        let gleaf = (&*(&*lctx.u).x).elem.group_leaf;
        if (!mapped && record.is_none()) || gleaf < 0 {
            return Ok(None);
        }
        let mut dlp = sift_f2pg_two_derived_open_query(source, part)?;
        if dlp.is_null() {
            return Ok(None);
        }
        if mapped {
            let mvcc_ok =
                check_derived_mvcc(&mut lctx.mvcc_cache, lctx.cache_cx.as_ref(), &mut *dlp, stored, record, o.snap())?;
            if !mvcc_ok {
                sift_pg_base::pg::error::pg_try(|eb| {
                    sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_close(dlp.cast(), eb)
                })?;
                return Ok(None);
            }
        } else {
            apply_dlp_lookup_cert(&mut *dlp, stored, record);
            (*dlp).lookup_stale.set(false);
            (*dlp).mvcc_cached.set(true);
        }
        if derived_list_matches_lctx(lctx, o, source, &*dlp)? {
            return Ok(ptr::NonNull::new(dlp));
        }
        sift_pg_base::pg::error::pg_try(|eb| {
            sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_release((&raw mut dlp).cast(), eb)
        })?;
        Ok(None)
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_bind_part(
    lctx: *mut CSiftDerivedListBindCtx,
    o: &GranuleOffer<'_>,
    source: *mut sift_abi::HostRel,
    part: *const sift_abi::handles::SiftPart,
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
) -> *mut SiftDerivedListPart {
    unsafe {
        sift_pg_base::pg::entry::run(
            ptr::null_mut(),
            || -> Result<*mut SiftDerivedListPart, sift_pg_base::pg::PgError> {
                let res = if !lctx.is_null() {
                    derived_list_bind_part_rs(&mut *lctx, o, &*source, &*part, stored.as_ref(), record.as_ref())?
                        .map_or(ptr::null_mut(), ptr::NonNull::as_ptr)
                } else {
                    ptr::null_mut()
                };
                Ok(res)
            },
        )
    }
}
/// Puts the stored cubes that serve the run best first.
pub(crate) fn sort_stored(cr: &CTwoPreaggCtx) -> Result<(), SiftError> {
    unsafe {
        let (u, outer, spec, is_text) =
            (&*cr.u, &*cr.outer_spec, &*cr.inner_spec, |typid| agg_class(typid) == TWO_SAGG_C_TEXT);
        let mut req: Vec<(c_int, bool)> = Vec::new();
        if let Some(ext) = cr.ext.as_ref() {
            for (i, key) in outer.keys.iter().enumerate() {
                if ext.keys[i].kind == TWO_KEY_ATTR {
                    req.push((cr.sp.attr_raw_leaf[i], is_text(key.typid)));
                }
            }
            for s in 0..ext.n_spine_keys.max(0) as usize {
                if ext.spine_keys[s].kind == TWO_KEY_ATTR {
                    let typid = sift_f2pg_two_list_expr_type(ext.spine_cell_keys.as_ref(), s as c_int);
                    req.push((cr.sp.spine_attr_raw_leaf[s], is_text(typid)));
                }
            }
            let dims = (0..TWO_STAR_MAX_DIMS).filter(|d| (ext.lookup_dims >> d) & 1 != 0);
            req.extend(dims.map(|d| (cr.sp.lookup_leaf[d], false)));
            if ext.mapping_entity_dim >= 0 {
                req.push((cr.sp.entity_raw_leaf, false));
            }
        }
        let (leaves, is_str): (Vec<c_int>, Vec<bool>) = req.into_iter().filter(|&(leaf, _)| leaf >= 0).unzip();
        let periods = usize::try_from(cr.range_dim).ok().and_then(|d| (&*u.pipe).dim[d].as_ref().map(StarDimView::new));
        let req = CSiftPreaggCovReq {
            preds: u.ps.pred,
            npred: u.ps.npred,
            _pad0: 0,
            req_leaves: leaves.as_ptr(),
            req_is_str: is_str.as_ptr(),
            req_month_inv: ptr::null(),
            nreq: leaves.len() as c_int,
            range_leaf: cr.range_leaf,
            range_month_aligned: periods.is_none_or(whole_months),
            _pad1: [0; 3],
            month_leaf: cr.month_leaf,
            cal_stride: cr.cal_stride,
            cal_date_source: cr.cal_date_source,
            _pad2: [0; 7],
        };
        stored_sort(
            cr.stored.as_mut(),
            spec.derived_list_preagg,
            u.vet_heap.cast::<sift_abi::HostRel>().as_ref(),
            u.host.cast::<sift_abi::HostRel>().as_ref(),
            &req,
        )
    }
}
pub(crate) fn open_stored(cr: &mut CTwoPreaggCtx) -> Result<(), SiftError> {
    unsafe {
        let ur = &*cr.u;
        let gleaf = (&*ur.x).elem.group_leaf;
        if gleaf < 0 {
            return Ok(());
        }
        let (heap, ispec) = (ur.vet_heap, &*cr.inner_spec);
        let oids_list = sift_f2pg_two_stored_candidates(heap, ispec.derived_list_preagg, ispec.derived_list_veto)?;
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
            let stored = sift_f2pg_two_mcxt_alloc(None, size_of::<CSiftPreaggStored>(), 0, true)?
                .into_raw()
                .cast::<core::ffi::c_void>()
                .cast::<CSiftPreaggStored>();
            if stored.is_null() {
                return Ok(());
            }
            let opened = match sift_f2pg_two_stored_open(
                &mut *stored,
                &*heap.cast(),
                &*ur.host.cast(),
                oid,
                ispec.fact_quals.cast::<PgList>().as_ref(),
                gleaf,
            ) {
                Ok(v) => v,
                Err(e) => {
                    sift_f2pg_two_pfree(stored);
                    return Err(e);
                }
            };
            if opened {
                cr.stored = sift_f2pg_two_list_lappend(ptr::null_mut(), cr.stored, stored.cast(), false)?;
                let sr = &*stored;
                cr.stored_granules |= sift_f2_agg::preagg::is_per_granule(sr.granularity, sr.has_lookup);
            } else {
                sift_f2pg_two_pfree(stored);
            }
        }
        sort_stored(cr)
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) close_validations_rs(validations: Option<&PgList>) -> Result<(), SiftError> => {
    let Some(validations) = validations else { return Ok(()) };
    {
        for vp in sift_pg_base::pg::ast::list_iter_ptr::<CTwoLookupValidation>(ptr::from_ref(validations).cast()) {
            let v = &*vp;
            sift_f2pg_two_cache_close(v.cache.cast::<u8>().as_mut())?;
        }
        Ok(())
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(super) detach_derived_cubes(ctx: &mut CTwoPreaggCtx, clear_list: bool) -> Result<(), SiftError> => {
    {
        let mut release_res = Ok(());
        if !ctx.derived_cubes.is_null() {
            if !ctx.derived_shared
                && let Some(head) = ctx.derived_cubes.as_mut()
            {
                let mut dp = head.derived;
                release_res = sift_pg_base::pg::error::pg_try(|eb| {
                    sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_release((&raw mut dp).cast(), eb)
                });
                head.derived = dp;
            }
            let mut cand = ctx.derived_cubes;
            while let Some(c) = cand.as_mut() {
                c.derived = ptr::null_mut();
                cand = c.next;
            }
            if clear_list {
                ctx.derived_cubes = ptr::null_mut();
            }
        }
        ctx.pb.derived = ptr::null_mut();
        ctx.derived_shared = false;
        release_res
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) close_stored(cr: &mut CTwoPreaggCtx) -> Result<(), SiftError> => {
    {
        let mut res = match cr.list_bind.as_ref() {
            Some(lb) => close_validations_rs(lb.validations.as_ref()),
            None => Ok(()),
        };
        res = closed(res, detach_derived_cubes(cr, true));
        if let Some(lb) = cr.list_bind.as_mut() {
            let freed = sift_r3_rs_derived_list_close_mvcc_cache(
                lb.mvcc_cache.take().map_or(ptr::null_mut(), ptr::NonNull::as_ptr),
            );
            res = closed(res, freed.map(drop));
        }
        if !cr.stored_shared && !cr.stored.is_null() {
            for st in sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(cr.stored.cast()) {
                let freed = sift_pg_base::pg::error::pg_try(|eb| {
                    sift_pg_f2_storage::storage::leaf::custom_scan::preagg_stored_close(st, eb)
                });
                res = closed(res, freed);
            }
        }
        res
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) sift_derived_list_elem_leaf(u: Option<&CTwoUnRun>, ext_r: Option<&CSiftTwoExtPlan>, o: &GranuleOffer<'_>, derived: Option<&SiftDerivedListPart>, col: c_int,) -> c_int => {
    let Some(u) = u else {
        return -1;
    };
    {
        let (ur, offer) = (u, o);
        let x = &*ur.x;
        let raw = x.elem.col_leaf[col as usize];
        let phys = if raw >= 0 { offer.leaf(raw) } else { -1 };

        let mapped =
            derived.is_some() && ext_r.is_some_and(|e| e.dead_left_dim >= 0 && e.dead_lookup.plan.lookup_relid != 0);
        let (je_slot, je_dead, resid_dead, plan_out) = if let Some(e) = ext_r {
            let nj = e.njexpr.max(0) as usize;
            let nel = x.elem.ncols.clamp(0, TWO_XELEM_COLS as i32) as usize;
            (
                opt_slice(e.jexpr_elem_slot, nj),
                opt_slice(e.dead_lookup.jexpr_dead_pay, nj),
                &e.dead_lookup.resid_dead_pay[..nel],
                &e.dead_lookup.plan.out_attnum[..TWO_STAR_MAX_PAY],
            )
        } else {
            (&[][..], &[][..], &[][..], &[][..])
        };
        let hdr_out = derived.map_or(&[][..], |d| &d.hdr.out_attnum[..usize::from(d.hdr.n_out).min(2)]);
        derived_list_elem_leaf(mapped, raw, phys, je_slot, je_dead, resid_dead, plan_out, hdr_out, col.max(0) as usize)
    }
    };
}
pub extern "C" fn sift_derived_list_gran_ok(
    derived: Option<&SiftDerivedListPart>,
    pbind: Option<&CSiftPreaggPredBind>,
    o: &GranuleOffer<'_>,
) -> bool {
    let (Some(derived), Some(pb)) = (derived, pbind) else {
        return false;
    };
    unsafe {
        let h = &derived.hdr;
        let offer = o;
        let leaves = [i32::from(h.fk_leaf), i32::from(h.list_group1) - 1];
        if offer.gd().is_none() {
            let ng = offer.ngranules();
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
            if sift_f2_exc_has(pb.exc.cast(), pb.nexc, offer.g(), leaf) {
                return false;
            }
        }
        true
    }
}
pub(crate) fn derived_list_granule_current_rs(
    lctx: &mut CSiftDerivedListBindCtx,
    lookup: Option<&mut SiftDerivedListPart>,
    o: &GranuleOffer<'_>,
    record: Option<&SiftDerivedRecord>,
) -> Result<bool, SiftError> {
    let Some(lookup) = lookup else { return Ok(true) };
    unsafe {
        if !lookup.lookup_stale.get() {
            return Ok(true);
        }
        let slot = stored_slot(record, o.g());
        sift_pg_base::pg::error::pg_try(|eb| {
            sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_load_deps(ptr::from_mut(lookup).cast(), eb)
        })?;
        if !sift_derived_list_granule_dependent(&*lookup, slot) {
            return Ok(true);
        }
        if record.is_none() || lookup.refs_len(slot) == 0 {
            return Ok(false);
        }
        sift_f2pg_two_validation_visit();
        let src_rel = lookup.source;
        let oid = sift_f2pg_two_rel_id(src_rel.cast::<sift_abi::HostRel>().as_ref());
        let mut cache: *mut c_void = ptr::null_mut();
        let mut found = false;
        for ep in sift_pg_base::pg::ast::list_iter_ptr::<CTwoLookupValidation>(lctx.validations.cast()) {
            let e = &*ep;
            if e.index == oid && e.snapshot == o.record().snap {
                cache = e.cache;
                found = true;
                break;
            }
        }
        if !found {
            let cx = (&*lctx.validation_mem).root_cx;
            let opened = sift_f2pg_two_validation_open(src_rel.cast(), o, cx, lctx.validation_mem)?;
            if !opened.is_null() {
                let v = sift_f2pg_two_mcxt_alloc(cx.as_ref(), size_of::<CTwoLookupValidation>(), 0, true)?
                    .into_raw()
                    .cast::<core::ffi::c_void>()
                    .cast::<CTwoLookupValidation>();
                let Some(vr) = v.as_mut() else {
                    return Ok(false);
                };
                vr.index = oid;
                vr.snapshot = o.record().snap;
                vr.cache = opened;
                lctx.validations = sift_f2pg_two_list_lappend(cx, lctx.validations, v.cast(), false)?;
                cache = opened;
            }
        }
        if cache.is_null() {
            return Ok(false);
        }
        sift_f2pg_two_rdep_check(lookup, slot, cache)
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_derived_list_granule_current(
    lctx: Option<&mut CSiftDerivedListBindCtx>,
    lookup: Option<&mut SiftDerivedListPart>,
    o: &GranuleOffer<'_>,
    record: Option<&SiftDerivedRecord>,
) -> bool {
    unsafe {
        sift_pg_base::pg::entry::run(ptr::null_mut(), || -> Result<bool, sift_pg_base::pg::PgError> {
            Ok(match lctx {
                Some(lctx) => derived_list_granule_current_rs(lctx, lookup, o, record)?,
                None => false,
            })
        })
    }
}
pub(crate) use super::derived_try::*;
