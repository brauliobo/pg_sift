use super::*;
use crate::plan::dim::cache::SiftDimTry;
use crate::plan::dim::keyed_open::{self, keyed_next};
use crate::plan::dim::plan::{dimcache_read_cx_res, sift_dimcache_find, sift_dimcache_keep};
use crate::plan::host::client::slot_has_row;
use crate::plan::host::pg;
use crate::plan::join::lookup_found::sift_agg_found_open;
use crate::plan::join::shared_dim::{
    sift_agg_shared_dim_abort, sift_agg_shared_dim_cx, sift_agg_shared_dim_open, sift_agg_shared_dim_publish,
};
use crate::plan::s1::exec::{star_lazy, star_leaves};
use crate::plan::scope::scan_shell::{star_read, star_take_row};
use crate::plan::star::exec::star_dim_add_key;
use sift_abi::PgNode;
use sift_pg_base::pg::McxtOps;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::zero::FromZeros;
pub fn star_build_dim(r: &mut CSiftAggStarRun, d: usize, pass: u32) -> Result<(), SiftError> {
    unsafe {
        let x_ptr = r.x;
        let (x, _mcxt) = { (&*x_ptr, sift_pg_base::pg::PgMcxtGuard::switch(r.cx().cast())) };
        let budget = star_dim_budget_impl(r, d)?;
        let pres = star_shape_preserves_dim(x.dim[d].mode);
        let (mut gm_all, mut gm_any) = (0u32, 0u32);
        for i in 0..(x.ndims as usize) {
            gm_all |= x.dim[i].guard_dims;
            gm_any |= x.dim[i].guard_any_row;
        }
        star_free_dim(r, d)?;
        r.clear_dc(d);
        if pass == 0 {
            r.radix[d].close();
        }
        if pass == 0 && (gm_all & (1u32 << d)) == 0 && star_try_scope_probe(r, d as i32, budget)? {
            return Ok(());
        }
        if pass == 0 && !r.fact.ops.is_null() && !(x.ntests > 0 && !x.quals_first) && (gm_all & (1u32 << d)) == 0 {
            if let (Some(ps), Some(cx)) = { (PgRef::from_raw(r.ps[d].cast()), PgRef::from_raw(r.cx.cast())) } {
                let found = sift_agg_found_open(&r.fact, x, d as i32, ps, cx, &mut r.fstats)?;
                r.set_found(d, found);
            }
        }
        if !r.found[d].is_null() {
            r.pass[d].dirty = false;
            return Ok(());
        }
        if r.radix[d].get().is_some_and(|radix| radix.has_parts()) {
            star_load_radix(r, d, budget, pass)?;
            r.dim[d].nnull = r.nulls[d];
            r.pass[d].any_row = true;
            r.have[d] = true;
            r.pass[d].dirty = false;
            return Ok(());
        }
        let prefer_lazy = r.deferred == crate::plan::star::run_exports::STAR_DEFERRED_PREFER_LAZY;
        if pass == 0 && !prefer_lazy && r.leaves[d].is_null() {
            r.keyed_read =
                keyed_open::dimcache_keyed_open(PgRef::from_raw(r.ps[d].cast()), PgRef::from_raw(r.qcx.cast()))?
                    .map_or(ptr::null_mut(), |reader| reader.as_ptr().cast());
        }
        if pass == 0 && r.keyed_read.is_null() && (gm_any & (1u32 << d)) == 0 {
            let lazy_ok = {
                let ok = star_lazy_try(
                    PgRef::from_raw(r.ps[d].cast()),
                    PgRef::from_raw(x_ptr.cast()),
                    d as i32,
                    budget,
                    r.unfiltered_fact_rows,
                    PgRef::from_raw(r.fact_src.cast()),
                    PgRef::from_raw(r.cx.cast()),
                    PgRef::from_raw((&raw mut r.dim[d]).cast()),
                    prefer_lazy,
                )?;
                if ok
                    && !r.dim[d].lazy.is_null()
                    && (star_lazy::starlazy_col_to_key_fields(PgRef::from_raw(r.dim[d].lazy.cast()))?.0 >> 32) != 0
                {
                    r.nshared += 1;
                }
                ok
            };
            if lazy_ok {
                r.have[d] = true;
                r.pass[d].dirty = false;
                return Ok(());
            }
        }
        if pass == 0 {
            let sh = crate::plan::scope::scan_shell::star_shape(x, d, budget)?;
            let hit = {
                let state = PgRef::from_raw(r.ps[d].cast())
                    .ok_or_else(|| SiftError::invariant("missing dimension plan state"))?;
                r.dc[d] =
                    crate::plan::dim::plan::sift_dimcache_try(state, &x.dim[d], &sh, PgRef::from_raw(r.cx.cast()))?
                        .map_or(ptr::null_mut(), |t| t.as_ptr().cast());
                if !r.dc[d].is_null() && sift_dimcache_find(&mut *r.dc[d].cast(), budget, &mut r.dim[d])? {
                    true
                } else {
                    if !r.dc[d].is_null() && !(&*r.dc[d].cast::<SiftDimTry>()).stamped {
                        r.dc[d] = ptr::null_mut();
                    }
                    false
                }
            };
            if hit {
                return finish_cached_dim_hit(r, d, false);
            }
        }
        let mut keep = pass == 0 && !r.dc[d].is_null();
        let mut share = None;
        let mut hit = false;
        if pass == 0 && (gm_any & (1u32 << d)) == 0 {
            let sh = crate::plan::scope::scan_shell::star_shape(x, d, budget)?;
            if let Some(ps) = PgRef::from_raw(r.ps[d].cast()) {
                share = sift_agg_shared_dim_open(ps, &x.dim[d], &sh, &mut r.dim[d], &mut hit)?;
            }
            if keep
                && !hit
                && let Some(shared) = share.take()
            {
                sift_agg_shared_dim_abort(&*shared.as_ptr());
            }
        }
        if hit {
            return finish_cached_dim_hit(r, d, true);
        }
        if r.read[d] {
            if let Some(lv) = r.leaves_mut(d) {
                dim_leaves_close(lv)?;
            } else {
                let _mcxt_q = sift_pg_base::pg::PgMcxtGuard::switch(r.qcx.cast());
                let _ = pg::rescan(r.ps[d].cast())?;
            }
        }
        r.read[d] = true;
        r.pass[d].any_row = false;
        r.nulls[d] = 0;
        if r.leaves[d].is_null() && r.keyed_read.is_null() {
            r.keyed_read =
                keyed_open::dimcache_keyed_open(PgRef::from_raw(r.ps[d].cast()), PgRef::from_raw(r.qcx.cast()))?
                    .map_or(ptr::null_mut(), |reader| reader.as_ptr().cast());
        }
        let mut rd_buf = [0u64; 256];
        let (rd_shape, dim_cx, mut dim_mcxt, cx) = {
            star_read(x, d, budget, &mut *rd_buf.as_mut_ptr().cast())?;
            let rd_shape = &*(rd_buf.as_ptr().cast::<CSiftStarShape>());
            let dim_cx = if keep {
                dimcache_read_cx_res(&mut *r.dc[d].cast())?.as_ptr().cast::<PgNode>()
            } else if let Some(shared) = share {
                sift_agg_shared_dim_cx(&*shared.as_ptr()).as_ptr().cast()
            } else {
                r.cx.cast()
            };
            let dim_mcxt = Some(sift_pg_base::pg::PgMcxtGuard::switch(dim_cx.cast()));
            sift_star_dim_init(&mut r.dim[d], rd_shape);
            (rd_shape, dim_cx, dim_mcxt, sift_pg_base::pg::McxtRef::from_raw(r.cx.cast()))
        };
        let dedup = star_filters(rd_shape.mode) && !rd_shape.on && !star_period(rd_shape.mode) && rd_shape.npay == 0;
        let mut spilled = false;
        loop {
            let next = {
                let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(r.qcx.cast());
                if !r.keyed_read.is_null() {
                    keyed_next(&mut *r.keyed_read.cast())
                        .map(|slot| slot.map_or(ptr::null_mut(), |s| s.as_ptr().cast()))
                } else if let Some(lv) = r.leaves_mut(d) {
                    dim_leaves_next(lv).map(|slot| slot.as_ptr())
                } else {
                    pg::proc_node(r.ps[d].cast()).map(|out| out.slot)
                }
            };
            let slot = next?.cast::<sift_abi::HostSlot>();
            if !slot_has_row(slot) {
                break;
            }
            r.pass[d].any_row = true;
            let _ = pg::ast_check_stack()?;
            let _ = pg::reset_context(r.rowcx.cast())?;
            let mut row: CSiftStarRow = FromZeros::new_zeroed();
            let anynull = {
                let _mcxt_row = sift_pg_base::pg::PgMcxtGuard::switch(r.rowcx.cast());
                star_take_row(
                    &x.dim[d],
                    &*rd_buf.as_ptr().cast(),
                    sift_pg_base::pg::borrow::PgRef::from_raw(slot.cast()),
                    pres,
                    &mut row,
                )?
            };
            if anynull {
                r.nulls[d] += 1;
                if pres {
                    r.radix[d].open(cx)?.put_null(rd_shape, &row)?;
                }
                continue;
            }
            if spilled {
                r.radix[d].open(cx)?.put(rd_shape, &row)?;
                continue;
            }
            let added = if dedup {
                star_dim_add_key(&mut r.dim[d], &row)
            } else {
                star_leaves::add_dimension_row(&mut r.dim[d], &row)?
            };
            if !added {
                let mut nparts = 1u32;
                dim_mcxt = None;
                if star_parts_split(rd_shape) && sift_star_dim_splits(&r.dim[d], 2) {
                    let pm = star_leaves::aggstarrun_ps_fields(r.as_node(), d as u64)?;
                    let er = f64::from_bits(pm.0).max(f64::from(r.dim[d].nrows));
                    let avs = if r.dim[d].nrows > 0 {
                        (r.dim[d].bytes as f64) / f64::from(r.dim[d].nrows)
                    } else {
                        pm.1 as f64
                    };
                    let maxp = star_leaves::star_run_star_join_parts()? as u32;
                    nparts = core::iter::successors(Some(2u32), |&n| (n < maxp).then_some(n << 1))
                        .find(|&n| {
                            n >= maxp || sift_star_table_est(rd_shape, er / f64::from(n), avs) <= (budget as f64)
                        })
                        .unwrap_or(maxp);
                }
                let radix = r.radix[d].open(cx)?;
                radix.spill(&r.dim[d], nparts)?;
                let _ = star_leaves::star_dim_free((&raw mut r.dim[d]).cast())?;
                if let Some(shared) = share.take() {
                    sift_agg_shared_dim_abort(&*shared.as_ptr());
                }
                keep = false;
                radix.put(rd_shape, &row)?;
                r.pass[d].nparts = nparts;
                r.pass[d].part = 0;
                spilled = true;
            } else if dedup && rd_shape.nkeys == 0 {
                break;
            }
        }
        if let Some(reader) = core::ptr::NonNull::new(r.keyed_read) {
            keyed_open::dimcache_keyed_close(reader.cast())?;
            r.keyed_read = ptr::null_mut();
        }
        drop(dim_mcxt);
        if spilled {
            star_load_radix(r, d, budget, pass)?;
        } else {
            {
                {
                    let _mcxt_dim = sift_pg_base::pg::PgMcxtGuard::switch(dim_cx.cast());
                    let _ = star_leaves::star_dim_finish((&raw mut r.dim[d]).cast())?;
                    r.dim[d].nnull = r.nulls[d];
                }
                if keep {
                    r.built += 1;
                    r.kept[d] = sift_dimcache_keep(&*r.dc[d].cast(), &r.dim[d])?;
                } else if let Some(shared) = share {
                    sift_agg_shared_dim_publish(&*shared.as_ptr(), &r.dim[d]);
                    r.shared[d] = true;
                }
            }
        }
        r.dim[d].nnull = r.nulls[d];
        r.have[d] = true;
        r.pass[d].dirty = false;
        Ok(())
    }
}
pub fn star_record_and_pair(r: &mut CSiftAggStarRun) -> Result<(), SiftError> {
    let ndims = r.ext().ndims as usize;
    let (mut live, mut peak) = (0u64, 0u64);
    unsafe {
        for d in 0..ndims {
            if r.have[d] {
                live += r.dim[d].bytes;
                peak = peak.max(star_leaves::star_dim_peak_extra(PgRef::from_raw(
                    (&raw const r.dim[d]) as *mut sift_abi::PgNode,
                ))?);
            }
        }
        r.bytes = r.bytes.max(live + peak);
        let (eb, td) = (PgRef::from_raw(r.exec_budget().cast()), PgRef::from_raw((&raw mut r.tracked_dim).cast()));
        if peak > 0 {
            let _ = star_leaves::budget_update(eb, td, live + peak)?;
        }
        let _ = star_leaves::budget_update(eb, td, live)?;
    }
    let mut pushes = [false; SIFT_STAR_MAX_DIMS];
    for (d, slot) in pushes.iter_mut().take(ndims).enumerate() {
        *slot = star_filters_fact_impl(r, d)?;
    }
    star_set_pair_empty(r, &pushes)
}
pub fn star_open_impl(r: &mut CSiftAggStarRun, pass: u32, scans: u32) -> Result<u64, SiftError> {
    let x_ptr = r.x;
    let x = unsafe { &*x_ptr };
    let ndims = x.ndims as usize;
    if pass == 0 {
        for d in 0..ndims {
            r.pass[d] = StarPassDim {
                part: 0,
                nparts: r.pass[d].nparts,
                chunk: 0,
                chunk_more: false,
                keyed: false,
                in_keys: false,
                dirty: true,
                any_row: false,
            };
        }
    } else if !star_next_pass(&mut r.pass[..ndims]) {
        return Ok(SSO_DONE);
    }
    r.passes = pass + 1;
    r.scans_left = scans;
    let (mut pres, mut any_raises) = (false, false);
    for d in 0..ndims {
        pres |= star_shape_preserves_dim(x.dim[d].mode);
        if r.pass[d].dirty {
            star_free_dim(r, d)?;
        }
        if (d as i32) != r.deferred
            && x.dim[d].guard_dims == 0
            && r.pass[d].dirty
            && star_leaves::subplan_is_quiet(r.as_node(), d as u64)? != 0
        {
            any_raises = true;
        }
    }
    if r.deferred >= 0 {
        r.dim[r.deferred as usize] = FromZeros::new_zeroed();
    }
    let (mut gd, mut dt, mut hs, mut md, mut pc) = (
        [0u32; SIFT_STAR_MAX_DIMS],
        [false; SIFT_STAR_MAX_DIMS],
        [false; SIFT_STAR_MAX_DIMS],
        [0u32; SIFT_STAR_MAX_DIMS],
        [0.0f64; SIFT_STAR_MAX_DIMS],
    );
    for d in 0..ndims {
        gd[d] = x.dim[d].guard_dims;
        dt[d] = r.pass[d].dirty;
        hs[d] = x.dim[d].scope_summary_oid != 0;
        md[d] = x.dim[d].mode;
        pc[d] = f64::from_bits(star_leaves::star_run_aggstarrun_ps_fields(r.as_node(), d as u64)?);
    }
    let mut order: [c_int; SIFT_STAR_MAX_DIMS] = [0; SIFT_STAR_MAX_DIMS];
    let norder = star_order_build_dims(
        ndims,
        r.deferred,
        any_raises,
        x.nmain as usize,
        &gd[..ndims],
        &dt[..ndims],
        &hs[..ndims],
        &md[..ndims],
        &pc[..ndims],
        &mut order[..ndims],
    );
    let mut emptied = false;
    for &d_i in &order[..norder] {
        let d = d_i as usize;
        if emptied {
            star_skip_dim(r, d)?;
        } else {
            star_build_dim(r, d, pass)?;
            if !pres
                && !any_raises
                && x.probe_empty != SAGG_EMPTY_ALL
                && d < (x.nmain as usize)
                && star_shape_emptied_by_dim(x.dim[d].mode)
                && r.found(d).is_none()
                && r.dim[d].nrows == 0
                && r.dim[d].nnull == 0
            {
                emptied = true;
            }
        }
    }
    for d in 0..ndims {
        if (d as i32) != r.deferred && x.dim[d].guard_dims != 0 {
            if emptied || !star_guards_ok_impl(r, d) {
                star_skip_dim(r, d)?;
            } else if r.pass[d].dirty {
                star_build_dim(r, d, pass)?;
            }
        }
    }
    r.mem_used()?;
    let mut split = 0u32;
    for d in 0..ndims {
        split += u32::from(star_dim_split(r, d));
    }
    star_record_and_pair(r)?;
    if split > 1 && pres {
        return Err(SiftError::limit(
            "more than one star join dimension exceeded its work_mem budget",
            "Increase work_mem or run the statement with sift.enable_agg = off.",
        ));
    }
    let ncheck = if x.elem.semi { x.nmain } else { x.td_after } as usize;
    for d in 0..ncheck {
        let pe = x.probe_empty == SAGG_EMPTY_ALL || (x.probe_empty == SAGG_EMPTY_ANY && r.dim[d].nnull > 0);
        if star_preserves_only_dim(x.dim[d].mode)
            && r.found(d).is_none()
            && r.dim[d].nrows == 0
            && !star_streams_nulls(r, d)?
            && !pe
        {
            let empty_none = x.probe_empty != SAGG_EMPTY_ALL
                && ((x.dim_empty_none >> d) & 1) != 0
                && r.found(d).is_none()
                && r.dim[d].nrows == 0
                && r.dim[d].nnull == 0;
            return if empty_none { Ok(SSO_EMPTY) } else { first_row_open(r) };
        }
    }
    if !pres && star_dim_none_empty_impl(r)? {
        return Ok(SSO_EMPTY);
    }
    if !pres && star_joins_none_impl(r)? {
        return first_row_open(r);
    }
    Ok(SSO_SCAN)
}
