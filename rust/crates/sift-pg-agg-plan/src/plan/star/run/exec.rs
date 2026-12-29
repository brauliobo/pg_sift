use super::*;
use crate::plan::dim::keyed_open::keyed_next;
use crate::plan::host::client::slot_has_row;
use crate::plan::host::pg;
use crate::plan::s1::exec::star_lazy;
use crate::plan::s1::exec::star_leaves;
use crate::plan::star::lazy::exec::StarLazyTryArgs;
use core::ffi::c_void;
use core::mem;
use sift_pg_agg_abi::externs::sift_cpg_mcxt_switch;
use sift_planner::star_run_plan::StarOrderBuildDimsArgs;
pub fn star_build_dim(r_u64: *mut sift_abi::PgNode, d: usize, pass: u32) -> Result<(), SiftError> {
    let r = unsafe { &mut *r_u64.cast::<CSiftAggStarRun>() };
    let x = unsafe { &*r.x };
    let old = pg::switch(r.cx.cast());
    let budget = star_dim_budget_impl(r_u64, d)?;
    let pres = star_shape_preserves_dim(x.dim[d].mode);
    let (mut gm_all, mut gm_any) = (0u32, 0u32);
    for i in 0..(x.ndims as usize) {
        gm_all |= x.dim[i].guard_dims;
        gm_any |= x.dim[i].guard_any_row;
    }
    star_free_dim(r, d)?;
    r.dc[d] = ptr::null_mut();
    if pass == 0 && !r.radix[d].is_null() {
        let _ = star_leaves::star_radix_free(r.radix[d].cast())?;
        r.radix[d] = ptr::null_mut();
    }
    if pass == 0 && (gm_all & (1u32 << d)) == 0 && star_try_scope_probe(r_u64, d as i32, budget)? {
        let _ = pg::switch(old);
        return Ok(());
    }
    if pass == 0
        && !r.fact.ops.is_null()
        && !(x.ntests > 0 && !x.quals_first)
        && (gm_all & (1u32 << d)) == 0
    {
        r.found[d] = (star_leaves::found_open(
            (&raw const r.fact).cast_mut().cast(),
            r.x.cast_mut().cast(),
            d as u64,
            r.ps[d].cast(),
            r.cx.cast(),
            (&raw mut r.fstats).cast(),
        )?)
        .cast();
    }
    if !r.found[d].is_null() {
        r.pass[d].dirty = false;
        let _ = pg::switch(old);
        return Ok(());
    }
    if !r.radix[d].is_null() && star_leaves::starradix_parts_fields(r.radix[d].cast())?.1 != 0 {
        star_load_radix(r_u64, d, budget, pass)?;
        r.dim[d].nnull = r.nulls[d];
        r.pass[d].any_row = true;
        r.have[d] = true;
        r.pass[d].dirty = false;
        let _ = pg::switch(old);
        return Ok(());
    }
    let prefer_lazy = r.deferred == crate::plan::star::run_exports::STAR_DEFERRED_PREFER_LAZY;
    if pass == 0 && !prefer_lazy && r.leaves[d].is_null() {
        r.keyed_read = star_leaves::dimcache_keyed_open(r.ps[d].cast(), r.qcx.cast())?.cast();
    }
    if pass == 0
        && r.keyed_read.is_null()
        && (gm_any & (1u32 << d)) == 0
        && star_lazy_try(StarLazyTryArgs {
            ps: r.ps[d].cast(),
            x_u64: r.x.cast_mut().cast(),
            d: d as i32,
            budget,
            unfiltered_fact_rows: r.unfiltered_fact_rows,
            fact: r.fact_src.cast_mut().cast(),
            cx: r.cx.cast(),
            dim_u64: (&raw mut r.dim[d]).cast(),
            allow_cube_outer: prefer_lazy,
        })?
    {
        if !r.dim[d].lazy.is_null()
            && (star_lazy::starlazy_col_to_key_fields(r.dim[d].lazy.cast())?.0 >> 32) != 0
        {
            r.nshared += 1;
        }
        r.have[d] = true;
        r.pass[d].dirty = false;
        let _ = pg::switch(old);
        return Ok(());
    }
    let mut sh: CSiftStarShape = unsafe { mem::zeroed() };
    if pass == 0 {
        let _ = star_leaves::star_shape_of(
            r.x.cast_mut().cast(),
            d as u64,
            budget,
            (&raw mut sh).cast(),
        )?;
        r.dc[d] = star_leaves::dimcache_try(
            r.ps[d].cast(),
            (&raw const x.dim[d]).cast_mut().cast(),
            (&raw const sh).cast_mut().cast(),
            r.cx.cast(),
        )?
        .cast();
        if !r.dc[d].is_null()
            && star_leaves::dimcache_find(r.dc[d].cast(), budget, (&raw mut r.dim[d]).cast())? != 0
        {
            return finish_cached_dim_hit(r, d, old, false);
        }
        if !r.dc[d].is_null() && star_leaves::dimcache_stamped(r.dc[d].cast())? == 0 {
            r.dc[d] = ptr::null_mut();
        }
    }
    let mut keep = pass == 0 && !r.dc[d].is_null();
    let mut share = core::ptr::null_mut::<sift_abi::PgNode>();
    let mut hit = false;
    if pass == 0 && (gm_any & (1u32 << d)) == 0 {
        sh = unsafe { star_fill_shape(r.x, d, budget) }?;
        let so = star_leaves::shared_dim_open(
            r.ps[d].cast(),
            (&raw const x.dim[d]).cast_mut().cast(),
            (&raw const sh).cast_mut().cast(),
            (&raw mut r.dim[d]).cast(),
        )?;
        share = (so.0 as usize as *mut sift_abi::PgNode).cast();
        hit = so.1 != 0;
        if keep && !hit && !share.is_null() {
            let _ = star_leaves::shared_dim_abort(share.cast())?;
            share = core::ptr::null_mut();
        }
    }
    if hit {
        return finish_cached_dim_hit(r, d, old, true);
    }
    if r.read[d] {
        if !r.leaves[d].is_null() {
            dim_leaves_close(r.leaves[d].cast())?;
        } else {
            let o2 = pg::switch(r.qcx.cast());
            let _ = pg::rescan(r.ps[d].cast())?;
            let _ = pg::switch(o2);
        }
    }
    r.read[d] = true;
    r.pass[d].any_row = false;
    r.nulls[d] = 0;
    if r.leaves[d].is_null() && r.keyed_read.is_null() {
        r.keyed_read = star_leaves::dimcache_keyed_open(r.ps[d].cast(), r.qcx.cast())?.cast();
    }
    let mut rd_buf = [0u64; 256];
    let _ = star_lazy::star_read_of(
        r.x.cast_mut().cast(),
        budget,
        rd_buf.as_mut_ptr().cast(),
        d as i64,
    )?;
    let rd_shape = unsafe { &*(rd_buf.as_ptr().cast::<CSiftStarShape>()) };
    let dim_cx = if keep {
        star_leaves::dimcache_read_cx(r.dc[d].cast())?
    } else if !share.is_null() {
        star_leaves::shared_dim_cx(share.cast())?
    } else {
        r.cx.cast()
    };
    let _ = pg::switch(dim_cx);
    unsafe { sift_star_dim_init(&mut r.dim[d], rd_shape) };
    let dedup = star_filters(rd_shape.mode)
        && !rd_shape.on
        && !star_period(rd_shape.mode)
        && rd_shape.npay == 0;
    let mut spilled = false;
    loop {
        let old_cx = unsafe { sift_cpg_mcxt_switch(r.qcx.cast()) };
        let next = if !r.keyed_read.is_null() {
            unsafe { keyed_next(r.keyed_read.cast()) }.map(|slot| slot)
        } else if !r.leaves[d].is_null() {
            dim_leaves_next(r.leaves[d].cast())
        } else {
            pg::proc_node(r.ps[d].cast()).map(|out| out.slot)
        };
        unsafe { sift_cpg_mcxt_switch(old_cx) };
        let slot = next?.cast::<sift_abi::HostSlot>();
        if !slot_has_row(slot) {
            break;
        }
        r.pass[d].any_row = true;
        let _ = pg::ast_check_stack()?;
        let _ = pg::reset_context(r.rowcx.cast())?;
        let o4 = pg::switch(r.rowcx.cast());
        let mut row: CSiftStarRow = unsafe { mem::zeroed() };
        let anynull = star_leaves::star_take_row(
            r.x.cast_mut().cast(),
            d as u64,
            rd_buf.as_ptr().cast_mut().cast(),
            slot.cast(),
            u64::from(pres),
            (&raw mut row).cast(),
        )? != 0;
        let _ = pg::switch(o4);
        if anynull {
            r.nulls[d] += 1;
            if pres {
                let cur = pg::switch(r.cx.cast());
                if r.radix[d].is_null() {
                    r.radix[d] = star_leaves::star_radix_new(r.cx.cast())?.cast();
                }
                star_radix_put_row(
                    r.radix[d].cast(),
                    &rd_buf,
                    (&raw const row).cast_mut().cast::<c_void>().cast(),
                    1,
                )?;
                let _ = pg::switch(cur);
            }
            continue;
        }
        if spilled {
            star_radix_put_row(
                r.radix[d].cast(),
                &rd_buf,
                (&raw const row).cast_mut().cast::<c_void>().cast(),
                0,
            )?;
            continue;
        }
        let add = if dedup {
            star_leaves::add_keyed_dimension_row
        } else {
            star_leaves::add_dimension_row
        };
        let added = add(
            (&raw mut r.dim[d]).cast(),
            (&raw const row).cast_mut().cast(),
        )?;
        if !added {
            let mut nparts = 1u32;
            let _ = pg::switch(r.cx.cast());
            if star_parts_split(rd_shape) && unsafe { sift_star_dim_splits(&r.dim[d], 2) } {
                let pm = star_leaves::aggstarrun_ps_fields(r_u64, d as u64)?;
                let er = f64::from_bits(pm.0).max(f64::from(r.dim[d].nrows));
                let avs = if r.dim[d].nrows > 0 {
                    (r.dim[d].bytes as f64) / f64::from(r.dim[d].nrows)
                } else {
                    pm.1 as f64
                };
                let maxp = star_leaves::star_run_star_join_parts()? as u32;
                let mut n = 2u32;
                while n < maxp
                    && sift_star_table_est(rd_shape, er / f64::from(n), avs) > (budget as f64)
                {
                    n <<= 1;
                }
                nparts = n;
            }
            if r.radix[d].is_null() {
                r.radix[d] = star_leaves::star_radix_new(r.cx.cast())?.cast();
            }
            let _ = star_leaves::star_radix_spill_dim(
                r.radix[d].cast(),
                (&raw const r.dim[d]).cast_mut().cast(),
                u64::from(nparts),
            )?;
            let _ = star_leaves::star_dim_free((&raw mut r.dim[d]).cast())?;
            if !share.is_null() {
                let _ = star_leaves::shared_dim_abort(share.cast())?;
                share = core::ptr::null_mut();
            }
            keep = false;
            star_radix_put_row(
                r.radix[d].cast(),
                &rd_buf,
                (&raw const row).cast_mut().cast::<c_void>().cast(),
                0,
            )?;
            r.pass[d].nparts = nparts;
            r.pass[d].part = 0;
            spilled = true;
        } else if dedup && rd_shape.nkeys == 0 {
            break;
        }
    }
    if !r.keyed_read.is_null() {
        let _ = star_leaves::dimcache_keyed_close(r.keyed_read.cast())?;
        r.keyed_read = ptr::null_mut();
    }
    let _ = pg::switch(r.cx.cast());
    if spilled {
        star_load_radix(r_u64, d, budget, pass)?;
    } else {
        let _ = pg::switch(dim_cx);
        let _ = star_leaves::star_dim_finish((&raw mut r.dim[d]).cast())?;
        r.dim[d].nnull = r.nulls[d];
        let _ = pg::switch(r.cx.cast());
        if keep {
            r.built += 1;
            r.kept[d] =
                star_leaves::dimcache_keep(r.dc[d].cast(), (&raw mut r.dim[d]).cast())? != 0;
        } else if !share.is_null() {
            let _ = star_leaves::shared_dim_publish(share.cast(), (&raw mut r.dim[d]).cast())?;
            r.shared[d] = true;
        }
    }
    r.dim[d].nnull = r.nulls[d];
    r.have[d] = true;
    r.pass[d].dirty = false;
    let _ = pg::switch(old);
    Ok(())
}
pub fn star_record_and_pair(r_u64: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *r_u64.cast::<CSiftAggStarRun>();
        let ndims = ((*r.x).ndims) as usize;
        let (mut live, mut peak) = (0u64, 0u64);
        for d in 0..ndims {
            if r.have[d] {
                live += r.dim[d].bytes;
                peak = peak.max(star_leaves::star_dim_peak_extra(
                    (&raw const r.dim[d]).cast_mut().cast(),
                )?);
            }
        }
        r.bytes = r.bytes.max(live + peak);
        if peak > 0 {
            let _ = star_leaves::budget_update(
                r.exec_budget.cast(),
                (&raw mut r.tracked_dim).cast(),
                live + peak,
            )?;
        }
        let _ = star_leaves::budget_update(
            r.exec_budget.cast(),
            (&raw mut r.tracked_dim).cast(),
            live,
        )?;
        let mut pushes = [false; SIFT_STAR_MAX_DIMS];
        for (d, slot) in pushes.iter_mut().take(ndims).enumerate() {
            *slot = star_filters_fact_impl(r_u64, d)?;
        }
        star_set_pair_empty(r, &pushes)
    }
}
pub fn star_open_impl(
    r_u64: *mut sift_abi::PgNode,
    pass: u32,
    scans: u32,
) -> Result<u64, SiftError> {
    unsafe {
        let r = &mut *r_u64.cast::<CSiftAggStarRun>();
        let x = &*r.x;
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
                && star_leaves::subplan_is_quiet(r_u64, d as u64)? != 0
            {
                any_raises = true;
            }
        }
        if r.deferred >= 0 {
            r.dim[r.deferred as usize] = mem::zeroed();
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
            pc[d] = f64::from_bits(star_leaves::star_run_aggstarrun_ps_fields(r_u64, d as u64)?);
        }
        let mut order: [c_int; SIFT_STAR_MAX_DIMS] = [0; SIFT_STAR_MAX_DIMS];
        let norder = star_order_build_dims(StarOrderBuildDimsArgs {
            ndims,
            deferred: r.deferred,
            any_raises,
            nmain: x.nmain as usize,
            guard_dims: &gd[..ndims],
            dirty: &dt[..ndims],
            has_scope_summary: &hs[..ndims],
            modes: &md[..ndims],
            plan_costs: &pc[..ndims],
            order_out: &mut order[..ndims],
        });
        let mut emptied = false;
        for &d_i in &order[..norder] {
            let d = d_i as usize;
            if emptied {
                star_skip_dim(r_u64, d)?;
            } else {
                star_build_dim(r_u64, d, pass)?;
                if !pres
                    && !any_raises
                    && x.probe_empty != SAGG_EMPTY_ALL
                    && d < (x.nmain as usize)
                    && star_shape_emptied_by_dim(x.dim[d].mode)
                    && r.found[d].is_null()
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
                    star_skip_dim(r_u64, d)?;
                } else if r.pass[d].dirty {
                    star_build_dim(r_u64, d, pass)?;
                }
            }
        }
        let _ = star_leaves::mem_used((&raw mut r.mt).cast())?;
        let mut split = 0u32;
        for d in 0..ndims {
            split += u32::from(star_dim_split(r, d));
        }
        star_record_and_pair(r_u64)?;
        if split > 1 && pres {
            return Err(SiftError::limit(
                "more than one star join dimension exceeded its work_mem budget",
                "Increase work_mem or run the statement with sift.enable_agg = off.",
            ));
        }
        let ncheck = if x.elem.semi { x.nmain } else { x.td_after } as usize;
        for d in 0..ncheck {
            let pe = x.probe_empty == SAGG_EMPTY_ALL
                || (x.probe_empty == SAGG_EMPTY_ANY && r.dim[d].nnull > 0);
            if star_preserves_only_dim(x.dim[d].mode)
                && r.found[d].is_null()
                && r.dim[d].nrows == 0
                && !star_streams_nulls(r, d)?
                && !pe
            {
                let empty_none = x.probe_empty != SAGG_EMPTY_ALL
                    && ((x.dim_empty_none >> d) & 1) != 0
                    && r.found[d].is_null()
                    && r.dim[d].nrows == 0
                    && r.dim[d].nnull == 0;
                return if empty_none {
                    Ok(SSO_EMPTY)
                } else {
                    first_row_open(r.x.cast_mut().cast(), r.first.cast())
                };
            }
        }
        if !pres && star_dim_none_empty_impl(r)? {
            return Ok(SSO_EMPTY);
        }
        if !pres && star_joins_none_impl(r)? {
            return first_row_open(r.x.cast_mut().cast(), r.first.cast());
        }
        Ok(SSO_SCAN)
    }
}
