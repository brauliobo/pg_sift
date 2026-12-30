use super::cache::*;
use crate::common::err_failed;
use crate::map::cohort_kmap::two_preagg_filter_cells;
use crate::preagg::elem::sift_agg_preagg_range_month_aligned;
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS,
    sift_agg_preagg_cube_has_month_dim, sift_agg_preagg_date_bounds_month_viable,
};
use crate::preagg::source_plan::sift_preagg_cube_has_cal_leaf;
use crate::two::core::abi::{
    CInterval, CSiftPreaggStored, CTwoCompIndex, CTwoKeyValue, CTwoPartBind, CTwoPreaggCtx,
    TWO_DATEBIN_MONTH, TWO_KEY_ATTR, TWO_KEY_ELEM, TWO_KEY_MONTH, TWO_KEY_SHIFTED_MONTH,
    TWO_MUNIT_MONTH, TWO_PDIM_DATE_DAY, TWO_PDIST_EMPTY, TWO_PDIST_MODE_MASK, TWO_PG_BLCKSZ,
    TWO_PG_MAX_ALLOC, TWO_PREAGG_PART, TWO_SVEC_BOOL, TWO_SVEC_I32, TWO_SVEC_STRVIEW, cell_day,
    is_any_month_dim, pag_dist_ref, pag_group, pg_list_ptrs, preagg_span_ref, resolve_key_kind,
    vstr_make,
};
use crate::two::core::comp::two_preagg_build_comp_index;
use crate::two::core::pg::{
    sift_f2pg_two_dist_span_read, sift_f2pg_two_list_copy, sift_f2pg_two_pfree,
    sift_f2pg_two_rel_has_emb_preagg, sift_f2pg_two_rel_id, sift_f2pg_two_rstat_inc,
};
use crate::two::fold::par::{TwoDistSet, TwoFoldGran, two_preagg_cal_key};
use core::ffi::c_int;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_f2_agg::two_preagg::comp_exec::{two_ctx_needs_hybrid_month, two_dist_span_ok};
use sift_f2_agg::two_preagg::shared_coord::{
    SharedCompKey, SharedDimKey, SharedDistKey, SharedGranKey, SharedSelKey,
};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
pub(crate) unsafe fn two_preagg_shared_sel_get(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: &CPreaggGran,
    read_rel: *mut sift_abi::HostRel,
    read_gen: u64,
    read_slot: u32,
) -> Result<*mut TwoSharedSel, SiftError> {
    if ctx.shared.is_null()
        || !ctx.eev.is_null()
        || !ctx.sp.entity_star.is_null()
        || gran.ncells == 0
    {
        return Ok(ptr::null_mut());
    }
    unsafe {
        let sh = &mut *ctx.shared.cast::<TwoSharedScanState>();
        let mapped_nn = ctx
            .ext
            .as_ref()
            .map_or(0, |e| e.mapped_notnull_elem_mask & !ctx.pb.gran_nn_mask);
        let sk = SharedSelKey {
            gran: SharedGranKey {
                relid: sift_f2pg_two_rel_id(read_rel),
                part_gen: read_gen,
                sec_tag: (&*ctx.pb.pp).sec_tag,
                cube: ctx.pb.cube,
                slot: read_slot,
                spec_key: gran.read_key,
            },
            nn_meas: ctx.pb.nn_meas,
            is_list: ctx.pb.is_list,
            use_vq_cells: ctx.use_vq_cells,
            partial: ctx.mplan.partial,
            nmonths: ctx.mplan.nmonths,
            mapped_notnull: mapped_nn,
        };
        if let Some(p) = sh.caches.sel_get(sk) {
            sift_f2pg_two_rstat_inc(11, 1);
            return Ok(p as *mut TwoSharedSel);
        }
        let nc = gran.ncells as usize;
        let mut pass = vec![false; nc];
        let mut sel = vec![0u32; nc];
        let nsel = two_preagg_filter_cells(
            ctx,
            o,
            cd,
            gran.cells,
            gran.ncells,
            pass.as_mut_ptr(),
            sel.as_mut_ptr(),
        )?;
        let s = Box::into_raw(Box::new(TwoSharedSel {
            refs: 1,
            nsel,
            pass,
            sel,
        }));
        sh.caches.sel_put(sk, s as usize);
        Ok(s)
    }
}
pub(crate) unsafe fn two_preagg_shared_comp_get(
    ctx: &CTwoPreaggCtx,
    _o: &CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    read_rel: *mut sift_abi::HostRel,
    read_gen: u64,
    read_slot: u32,
    err: &mut SiftErrBuf,
) -> *mut TwoSharedComp {
    if ctx.shared.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let sh = &mut *ctx.shared.cast::<TwoSharedScanState>();
        let cdr = &*cd;
        let nd = usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS);
        let mut dm = [0i32; 16];
        dm[..nd].copy_from_slice(&ctx.pb.comp_dim_map[..nd]);
        let ck = SharedCompKey {
            relid: sift_f2pg_two_rel_id(read_rel),
            part_gen: read_gen,
            comp_cube: ctx.pb.comp_cube,
            slot: read_slot,
            filter_dim: ctx.pb.comp_filter_dim,
            ndims: nd,
            dim_map: dm,
        };
        if let Some(p) = sh.caches.comp_get(&ck) {
            sift_f2pg_two_rstat_inc(12, 1);
            return p as *mut TwoSharedComp;
        }
        let mut comp_gran = CPreaggGran::default();
        two_preagg_shared_read_gran(
            ctx.shared.cast(),
            read_rel,
            read_gen,
            ctx.pb.pp,
            ctx.pb.comp_cube,
            read_slot,
            ptr::null(),
            0,
            &mut comp_gran,
            err,
        );
        if err_failed(err) || comp_gran.ncells == 0 {
            return ptr::null_mut();
        }
        let mut sc = Box::new(TwoSharedComp {
            refs: 1,
            gran: comp_gran,
            ix: CTwoCompIndex {
                cd: ptr::null(),
                gran: ptr::null(),
                mask: 0,
                _pad: 0,
                slots: ptr::null_mut(),
            },
        });
        preagg_span_ref(sc.gran.span);
        let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sh.span_cx);
        let gptr = &raw const sc.gran;
        two_preagg_build_comp_index(&ctx.pb, cdr, gptr, &mut sc.ix, err);
        drop(_old_mcxt);
        let sc = Box::into_raw(sc);
        if err_failed(err) {
            two_shared_comp_unref(sc);
            return ptr::null_mut();
        }
        sh.caches.comp_put(ck, sc as usize);
        sc
    }
}
unsafe fn two_preagg_shared_dim_get(
    ctx: &CTwoPreaggCtx,
    cd: *const CSiftPreaggCubeDesc,
    gran: &CPreaggGran,
    pb: &CTwoPartBind,
    read_rel: *mut sift_abi::HostRel,
    read_gen: u64,
    read_slot: u32,
    dim: c_int,
    vec_type: u8,
    is_month: bool,
    ssel: *const TwoSharedSel,
) -> *mut TwoSharedDim {
    if ctx.shared.is_null()
        || ssel.is_null()
        || gran.ncells == 0
        || dim < 0
        || (u32::from(vec_type) == TWO_SVEC_STRVIEW && !ctx.derived_shared)
    {
        return ptr::null_mut();
    }
    unsafe {
        let sselr = &*ssel;
        if sselr.nsel == 0 {
            return ptr::null_mut();
        }
        let sh = &mut *ctx.shared.cast::<TwoSharedScanState>();
        let ext = ctx.ext.as_ref();
        let month_unit = if is_month {
            ext.map_or(TWO_MUNIT_MONTH as u8, |e| e.month_unit as u8)
        } else {
            TWO_MUNIT_MONTH as u8
        };
        let month_shifted = is_month && ext.is_some_and(|e| e.month_shifted);
        let shift = if month_shifted {
            ext.map_or_else(CInterval::default, |e| e.month_const_iv)
        } else {
            CInterval::default()
        };
        let dk = SharedDimKey {
            gran: SharedGranKey {
                relid: sift_f2pg_two_rel_id(read_rel),
                part_gen: read_gen,
                sec_tag: (&*pb.pp).sec_tag,
                cube: pb.cube,
                slot: read_slot,
                spec_key: gran.read_key,
            },
            dim,
            vec_type,
            is_month,
            month_unit,
            month_shifted,
            cal_stride: pb.eb.cal_stride,
            cal_typid: pb.eb.cal_typid,
            cal_date_source: pb.eb.cal_date_source,
            shift_month: shift.month,
            shift_day: shift.day,
            shift_time: shift.time,
            ssel_ptr: ssel as usize,
        };
        if let Some(p) = sh.caches.dim_get(&dk) {
            sift_f2pg_two_rstat_inc(13, 1);
            return p as *mut TwoSharedDim;
        }
        let nc = gran.ncells as usize;
        let mut vals = vec![CTwoKeyValue::default(); nc];
        let mut valid = vec![0u8; nc];
        let (mut ok, cdr, du) = (true, &*cd, dim as usize);
        for si in 0..(sselr.nsel as usize) {
            let c = sselr.sel[si];
            let cu = c as usize;
            let grp = &*pag_group(cdr, gran.cells, c);
            if ((grp.dim_null_mask >> (du as u32)) & 1) != 0 {
                continue;
            }
            if is_month {
                let mut val = 0i64;
                if !two_preagg_cal_key(pb, grp, ctx.ext, false, 0, ptr::null(), &mut val) {
                    continue;
                }
                vals[cu].words[0] = if u32::from(vec_type) == TWO_SVEC_I32 {
                    (val as i32 as u32) as u64
                } else {
                    val as u64
                };
                valid[cu] = 1;
            } else {
                let value = if cdr.dim_kind[du] == TWO_PDIM_DATE_DAY {
                    i64::from(cell_day(cdr, grp, du))
                } else {
                    grp.keys[du]
                };
                if u32::from(vec_type) == TWO_SVEC_STRVIEW {
                    let dict = &pb.dict[du];
                    let offs = opt_slice(dict.d.off, dict.d.n as usize + 1);
                    let idx = usize::try_from(value).ok();
                    let (Some(&o0), Some(&o1)) = (
                        idx.and_then(|j| offs.get(j)),
                        idx.and_then(|j| offs.get(j + 1)),
                    ) else {
                        ok = false;
                        break;
                    };
                    vals[cu] = vstr_make(dict.d.bytes.cast::<u8>().add(o0 as usize), o1 - o0);
                } else if u32::from(vec_type) == TWO_SVEC_I32 {
                    vals[cu].words[0] = (value as i32 as u32) as u64;
                } else if u32::from(vec_type) == TWO_SVEC_BOOL {
                    vals[cu].words[0] = u64::from(value != 0);
                } else {
                    vals[cu].words[0] = value as u64;
                }
                valid[cu] = 1;
            }
        }
        let sd = Box::into_raw(Box::new(TwoSharedDim {
            refs: 1,
            ok,
            vals,
            valid,
        }));
        sh.caches.dim_put(dk, sd as usize);
        sd
    }
}
pub(crate) unsafe fn two_preagg_shared_dist_get(
    ctx: &CTwoPreaggCtx,
    cd: &CSiftPreaggCubeDesc,
    gran: &CPreaggGran,
    read_rel: *mut sift_abi::HostRel,
    read_gen: u64,
    read_slot: u32,
    dim: u8,
    bin: u8,
    cap: u32,
    ssel: *const TwoSharedSel,
    budget: u64,
) -> Result<*mut TwoSharedDist, SiftError> {
    if ctx.shared.is_null() || ssel.is_null() {
        return Ok(ptr::null_mut());
    }
    unsafe {
        let sselr = &*ssel;
        if sselr.nsel == 0 {
            return Ok(ptr::null_mut());
        }
        let sh = &mut *ctx.shared.cast::<TwoSharedScanState>();
        let dk = SharedDistKey {
            relid: sift_f2pg_two_rel_id(read_rel),
            part_gen: read_gen,
            cube: ctx.pb.cube,
            slot: read_slot,
            spec_key: gran.read_key,
            dim,
            bin,
            cap,
            ssel_ptr: ssel as usize,
        };
        if let Some(p) = sh.caches.dist_get(dk) {
            sift_f2pg_two_rstat_inc(14, 1);
            return Ok(p as *mut TwoSharedDist);
        }
        let cdr = cd;
        let mut lo = u64::MAX;
        let (mut hi, mut used, mut nvalues) = (0u64, 0u64, 0u64);
        for si in 0..(sselr.nsel as usize) {
            let grp = pag_group(cdr, gran.cells, sselr.sel[si]);
            let dref = &*pag_dist_ref(cdr, grp, c_int::from(dim), c_int::from(bin));
            if (dref.mode & TWO_PDIST_MODE_MASK) == TWO_PDIST_EMPTY {
                continue;
            }
            nvalues += u64::from(cap.min(two_preagg_dist_capacity(dref)));
            if dref.len > 0 {
                lo = lo.min(u64::from(dref.off));
                hi = hi.max(u64::from(dref.off) + u64::from(dref.len));
                used += u64::from(dref.len);
            }
        }
        let mut span = 0u64;
        if used > 0 {
            span = two_dist_span_ok(lo, hi, used, budget, TWO_PG_BLCKSZ, TWO_PG_MAX_ALLOC);
            if span == 0 {
                return Ok(ptr::null_mut());
            }
        }
        if (used == 0 && nvalues == 0) || nvalues.max(1) * 8 > TWO_PG_MAX_ALLOC {
            return Ok(ptr::null_mut());
        }
        let bytes: *mut u8 = if used > 0 {
            sift_f2pg_two_dist_span_read(gran.rel.cast(), gran.pp, lo, span)?
        } else {
            ptr::null_mut()
        };
        let mut sets = vec![TwoDistSet::default(); gran.ncells as usize];
        let mut values = vec![0i64; nvalues.max(1) as usize];
        let mut off = 0u32;
        for si in 0..(sselr.nsel as usize) {
            let c = sselr.sel[si];
            let grp = pag_group(cdr, gran.cells, c);
            let dref = &*pag_dist_ref(cdr, grp, c_int::from(dim), c_int::from(bin));
            decode_dist_ref_set(
                dref,
                bytes,
                lo,
                cap,
                values.as_mut_ptr(),
                &mut sets[c as usize],
                &mut off,
            );
        }
        sift_f2pg_two_pfree(bytes.cast());
        let sd = Box::into_raw(Box::new(TwoSharedDist {
            refs: 1,
            sets,
            values,
        }));
        sh.caches.dist_put(dk, sd as usize);
        Ok(sd)
    }
}
pub(crate) unsafe fn two_preagg_shared_attach_dims(
    ctx: &CTwoPreaggCtx,
    f: &mut TwoFoldGran,
    cd: *const CSiftPreaggCubeDesc,
    read_rel: *mut sift_abi::HostRel,
    read_gen: u64,
    read_slot: u32,
) {
    if ctx.shared.is_null() || f.nsel == 0 || f.shared_sel.is_null() {
        return;
    }
    unsafe {
        let plan = &*ctx.plan;
        let mut m = f.key_mask;
        while m != 0 {
            let i = m.trailing_zeros() as usize;
            m &= m - 1;
            let (key, kind) = resolve_key_kind(ctx, i);
            let kv_type = (&*ctx.keyvec[i]).r#type as u8;
            if (kind == TWO_KEY_MONTH || kind == TWO_KEY_SHIFTED_MONTH) && !f.has_const_month {
                f.shared_dim[i] = two_preagg_shared_dim_get(
                    ctx,
                    cd,
                    &f.gran,
                    &f.bind,
                    read_rel,
                    read_gen,
                    read_slot,
                    f.bind.eb.month_key_dim,
                    kv_type,
                    true,
                    f.shared_sel,
                );
            } else if kind == TWO_KEY_ATTR || kind == TWO_KEY_ELEM {
                let dim = if kind == TWO_KEY_ATTR {
                    f.bind.attr_dim[i]
                } else {
                    let idx = key.map_or(plan.key_ecol[i], |k| k.idx) as usize;
                    f.bind.cdim[idx]
                };
                if dim >= 0 {
                    f.shared_dim[i] = two_preagg_shared_dim_get(
                        ctx,
                        cd,
                        &f.gran,
                        &f.bind,
                        read_rel,
                        read_gen,
                        read_slot,
                        dim,
                        kv_type,
                        false,
                        f.shared_sel,
                    );
                }
            }
        }
    }
}
fn stored_plan_layout_calendar_viable(ctx: &CTwoPreaggCtx, st: &CSiftPreaggStored) -> bool {
    if st.granularity != TWO_PREAGG_PART || st.plan_layout.ncubes <= 0 {
        return true;
    }
    let target_stride = if ctx.cal_stride != 0 {
        ctx.cal_stride
    } else {
        TWO_DATEBIN_MONTH
    };
    let date_source = if ctx.cal_stride != 0 {
        ctx.cal_date_source
    } else {
        true
    };
    unsafe {
        let u = &*ctx.u;
        let rdim: *const u8 = if ctx.range_dim >= 0
            && let Some(pipe) = u.pipe.as_ref()
        {
            pipe.dim[ctx.range_dim as usize].cast()
        } else {
            ptr::null()
        };
        for c in 0..(st.plan_layout.ncubes as usize) {
            let cd = &st.plan_layout.cube[c];
            if ctx.month_leaf >= 0
                && !sift_preagg_cube_has_cal_leaf(cd, ctx.month_leaf, target_stride, date_source)
            {
                continue;
            }
            let mut cube_ok = true;
            for d in 0..usize::from(cd.ndims).min(SIFT_PREAGG_MAX_DIMS) {
                if !is_any_month_dim(cd.dim_kind[d]) {
                    continue;
                }
                let mut decided = false;
                if !sift_agg_preagg_date_bounds_month_viable(
                    rdim.cast(),
                    ctx.range_leaf,
                    u.ps.pred,
                    u.ps.npred,
                    c_int::from(cd.dim_leaf[d]),
                    ctx.allow_partial_month,
                    &mut decided,
                ) && decided
                {
                    cube_ok = false;
                    break;
                }
            }
            if cube_ok {
                return true;
            }
        }
        false
    }
}
pub(crate) unsafe fn two_preagg_prune_stored_static(
    ctx: &mut CTwoPreaggCtx,
    host: *mut sift_abi::HostRel,
) -> bool {
    if ctx.stored.is_null() {
        return true;
    }
    unsafe {
        let no_emb = !host.is_null() && !sift_f2pg_two_rel_has_emb_preagg(host.cast());
        let list = pg_list_ptrs(ctx.stored);
        for (idx, &sp) in list.iter().enumerate() {
            if idx < 64
                && ((ctx.stored_rejected_mask >> idx) & 1) == 0
                && !stored_plan_layout_calendar_viable(ctx, &*sp.cast::<CSiftPreaggStored>())
            {
                ctx.stored_rejected_mask |= 1u64 << idx;
            }
        }
        if no_emb && !two_preagg_has_viable_stored(ctx) {
            ctx.permanent_no_cube = true;
            return false;
        }
        true
    }
}
pub(crate) fn two_preagg_ctx_needs_hybrid_month(ctx: &CTwoPreaggCtx) -> bool {
    if !ctx.allow_partial_month || ctx.stored.is_null() {
        return false;
    }
    unsafe {
        let u = &*ctx.u;
        let aligned = ctx.range_dim >= 0
            && u.pipe.as_ref().is_some_and(|pipe| {
                let d = pipe.dim[ctx.range_dim as usize];
                !d.is_null() && sift_agg_preagg_range_month_aligned(d)
            });
        if aligned {
            return false;
        }
        let mut buf = [ptr::null_mut::<u8>(); 64];
        let n = sift_f2pg_two_list_copy(ctx.stored, false, buf.as_mut_ptr().cast(), 64);
        if n <= 0 {
            return false;
        }
        let cnt = (n as usize).min(64);
        let mut is_gran = [false; 64];
        let mut has_mon = [false; 64];
        for i in 0..cnt {
            let st = &*buf[i].cast::<CSiftPreaggStored>();
            is_gran[i] = sift_f2_agg::preagg::is_per_granule(st.granularity, st.has_lookup);
            let mut hm = false;
            for c in 0..(st.plan_layout.ncubes.max(0) as usize) {
                if sift_agg_preagg_cube_has_month_dim(&st.plan_layout.cube[c]) {
                    hm = true;
                    break;
                }
            }
            has_mon[i] = hm;
        }
        two_ctx_needs_hybrid_month(
            ctx.allow_partial_month,
            aligned,
            ctx.stored_rejected_mask,
            &is_gran[..cnt],
            &has_mon[..cnt],
        )
    }
}
