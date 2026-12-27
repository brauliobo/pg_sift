//! Rust dimension-join folding, EXPLAIN aggregation, cohort partitioning, and
//! pair-rollup validation for Sift Two-Level Aggregate
//! (replaces `src/host_pg/agg_exec_two_join.c`, 781 LOC).

use crate::abi::pg_leaves::list_len;
use crate::abi::pg_leaves::list_nth_ptr;
use crate::shared::pg_host::TwoHostOp;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::pg::frame::pg_rs_call;

use sift_abi::{
    PgBitmapset, PgCustomScanState, PgExecutorState, PgExplainState, SiftErrBuf, SiftStatus,
};

use crate::abi::spec::{CSiftAggExplainStats, CSiftAggSpec};
use crate::group::summary::{
    sift_agg_group_budget, sift_agg_group_bytes, sift_agg_group_spill_parts,
    sift_agg_group_spill_stats,
};
use crate::host::{explain_group, explain_int, explain_text};
use crate::shared::pg_host::CTgvIo;
use crate::two::abi::{
    CTwoStateTail, SIFT_AGG_XELEM_COLS, TWO_DIM_ANTI, TWO_DIM_INNER, TWO_DIM_LEFT, TWO_DIM_SEMI,
    TWO_DIM_SPINE_LEFT, pg_bms_is_member, pg_exec_proc_node, pg_hash_next, pg_hash_probe_each,
    state_tail, two_call,
};
use crate::two::fold::{TwoFold, sift_two_fold_cells};
use crate::two::hash::{
    CTwoHash, sift_two_hash_close, sift_two_hash_left, sift_two_hash_spilled,
    sift_two_hash_unmatched,
};
use crate::two::join::{
    sift_rs_two_fmt_io_mem, sift_rs_two_pair_elem_check, sift_rs_two_partition_arm_cohorts,
};
use crate::two::plan_bridges::{
    sift_rs_two_accum_arm_stats, sift_rs_two_add_group_stats, sift_rs_two_explain_has_stats,
    sift_rs_two_star_dims_compat, sift_two_xdim_keys_match,
};
use crate::two::plan_exports::{
    sift_rs_two_arms_scan_meta_compat, sift_rs_two_pair_rollup_agg_ok,
    sift_rs_two_pair_rollup_meta_ok,
};

pub unsafe fn two_fold_pair(
    st_ptr: *mut PgCustomScanState,
    fold: *mut TwoFold,
    cell: *mut c_void,
    sp: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    if !st.post.is_null() {
        let mut io = CTgvIo::default()
            .integers(&[0])
            .ptrs((st.post, st.post_cx, cell, sp));
        unsafe { two_call(TwoHostOp::Exec as u32, &mut io, eb) }?;
        let [qualifies, ..] = io.b;
        if !qualifies {
            return Ok(());
        }
    }
    unsafe { super::abi::check(super::fold::sift_rs_two_fold_cell(fold, cell, sp, eb)) }
}

struct TwoSpillEmit {
    st: *mut PgCustomScanState,
    fold: *mut TwoFold,
    err_st: SiftStatus,
    eb: *mut SiftErrBuf,
}

unsafe extern "C" fn fold_spilled_pair(arg: *mut c_void, cell: *mut c_void, sp: *mut c_void) {
    // SAFETY: `arg` points to stack-live `TwoSpillEmit`.
    let se = unsafe { &mut *arg.cast::<TwoSpillEmit>() };
    if se.err_st != SiftStatus::Ok {
        return;
    }
    if let Err(st) = unsafe { two_fold_pair(se.st, se.fold, cell, sp, se.eb) } {
        se.err_st = st;
    }
}

pub unsafe fn two_fold_unmatched(
    st_ptr: *mut PgCustomScanState,
    fold: *mut TwoFold,
    hash: *mut CTwoHash,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let arm0 = list_nth_ptr(st.arms, 0);
    let mut nio = CTgvIo::default().integers(&[2]).ptrs((arm0,));
    unsafe { two_call(TwoHostOp::Exec as u32, &mut nio, eb) }?;
    let [_, null_slot, ..] = nio.p;
    let none = null_slot;
    let mut res = Ok(());
    loop {
        let sp = unsafe { sift_two_hash_unmatched(hash) };
        if sp.is_null() {
            break;
        }
        if let Err(s) = unsafe { two_fold_pair(st_ptr, fold, none, sp, eb) } {
            res = Err(s);
            break;
        }
    }
    let _ = unsafe {
        super::ops::drop_slot(none.cast())
            .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e))
    };
    res
}

pub unsafe fn two_fold_hashed(
    st_ptr: *mut PgCustomScanState,
    fold: *mut TwoFold,
    hash: *mut CTwoHash,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let narms = list_len(st.arms);
    if unsafe { sift_two_hash_spilled(hash) } {
        let arm0 = if narms > 0 {
            list_nth_ptr(st.arms, 0)
        } else {
            ptr::null_mut()
        };
        for i in 0..narms {
            let arm = list_nth_ptr(st.arms, i);
            while let Some(cell) = unsafe { pg_exec_proc_node(arm, eb) }? {
                unsafe {
                    super::abi::check(super::hash_spill::sift_rs_two_hash_put_cell(hash, cell, eb))
                }?;
            }
        }
        let mut se = TwoSpillEmit {
            st: st_ptr,
            fold,
            err_st: SiftStatus::Ok,
            eb,
        };
        let mut jio = CTgvIo::default().integers(&[6]).ptrs((
            hash,
            arm0,
            fold_spilled_pair as *mut c_void,
            (&raw mut se),
        ));
        unsafe { two_call(TwoHostOp::Exec as u32, &mut jio, eb) }?;
        return if se.err_st == SiftStatus::Ok {
            Ok(())
        } else {
            Err(se.err_st)
        };
    }
    for i in 0..narms {
        let arm = list_nth_ptr(st.arms, i);
        while let Some(cell) = unsafe { pg_exec_proc_node(arm, eb) }? {
            unsafe {
                pg_hash_probe_each(hash, cell, eb, |sp| {
                    two_fold_pair(st_ptr, fold, cell, sp, eb)
                })
            }?;
        }
    }
    if unsafe { sift_two_hash_left(hash) } {
        unsafe { two_fold_unmatched(st_ptr, fold, hash, eb) }?;
    }
    Ok(())
}

unsafe fn store_dim(
    st: &CTwoStateTail,
    d: c_int,
    sp: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        super::ops_exec::store_dimension(
            st.dim_slot.cast(),
            sp,
            i64::from(*st.dim_off.add(d as usize)),
            i64::from(*st.dim_ncols.add(d as usize)),
        )
        .map_err(|e| crate::guard::write_error(eb, &e))
    }
}

unsafe fn probe_dims(
    st_ptr: *mut PgCustomScanState,
    fold: *mut TwoFold,
    hashes: &[*mut CTwoHash],
    cell: *mut c_void,
    d: c_int,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    if d == st.ndims {
        return unsafe { two_fold_pair(st_ptr, fold, cell, st.dim_slot, eb) };
    }
    let kind = unsafe { *st.dim_kind.add(d as usize) };
    let mut pio =
        CTgvIo::default()
            .integers(&[10])
            .ptrs((st.hash_cx, st.dim_slot, hashes[d as usize], cell));
    unsafe { two_call(TwoHostOp::Exec as u32, &mut pio, eb) }?;
    let next_sp = |eb_inner: *mut SiftErrBuf| -> Result<*mut c_void, SiftStatus> {
        unsafe { pg_hash_next(hashes[d as usize], eb_inner) }
    };
    if kind == TWO_DIM_SEMI {
        let sp = next_sp(eb)?;
        if !sp.is_null() {
            unsafe { store_dim(st, d, sp, eb) }?;
            unsafe { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
        }
        return Ok(());
    }
    if kind == TWO_DIM_ANTI {
        if next_sp(eb)?.is_null() {
            unsafe { store_dim(st, d, ptr::null_mut(), eb) }?;
            unsafe { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
        }
        return Ok(());
    }
    let mut matched = false;
    loop {
        let sp = next_sp(eb)?;
        if sp.is_null() {
            break;
        }
        matched = true;
        unsafe { store_dim(st, d, sp, eb) }?;
        unsafe { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
    }
    if !matched && kind == TWO_DIM_LEFT {
        unsafe { store_dim(st, d, ptr::null_mut(), eb) }?;
        unsafe { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
    }
    Ok(())
}

pub unsafe fn two_fold_arms(
    st_ptr: *mut PgCustomScanState,
    fold: *mut TwoFold,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = state_tail(st_ptr);
        let narms = list_len(st.arms);
        if st.ndims == 0 {
            for i in 0..narms {
                let arm = list_nth_ptr(st.arms, i);
                while let Some(cell) = pg_exec_proc_node(arm, eb)? {
                    two_fold_pair(st_ptr, fold, cell, ptr::null_mut(), eb)?;
                }
            }
            return Ok(());
        }
        let mut cio = CTgvIo::default().integers(&[0]).ptrs((st_ptr,));
        two_call(TwoHostOp::StateCss as u32, &mut cio, eb)?;
        let [_, custom_ps_value, scan_desc_value, ..] = cio.p;
        let custom_ps = custom_ps_value;
        let scan_desc = scan_desc_value;
        let dk0 = *st.dim_kind;
        if st.ndims == 1 && (dk0 == TWO_DIM_INNER || dk0 == TWO_DIM_SPINE_LEFT) {
            let new_hash = super::abi::output(|out| {
                super::hash::sift_rs_two_hash_new(
                    list_nth_ptr(st.dims, 0),
                    list_nth_ptr(custom_ps.cast(), 0),
                    st.hash_cx,
                    st.gcx,
                    true,
                    out,
                    eb,
                )
            })?;
            let hash = new_hash;
            let res = two_fold_hashed(st_ptr, fold, hash, eb);
            sift_two_hash_close(hash);
            return res;
        }
        let nd = st.ndims as usize;
        let mut hashes: Vec<*mut CTwoHash> = vec![ptr::null_mut(); nd];
        let mut none: *mut c_void = ptr::null_mut();
        let res = (|| -> Result<(), SiftStatus> {
            for (d, slot) in hashes.iter_mut().enumerate() {
                let new_hash = super::abi::output(|out| {
                    super::hash::sift_rs_two_hash_new(
                        list_nth_ptr(st.dims, d as c_int),
                        list_nth_ptr(custom_ps.cast(), d as c_int),
                        st.hash_cx,
                        st.gcx,
                        false,
                        out,
                        eb,
                    )
                })?;
                *slot = new_hash;
            }
            for i in 0..narms {
                let arm = list_nth_ptr(st.arms, i);
                let disj = pg_bms_is_member(i, st.disjoint_arms);
                let afold = if disj {
                    let new_fold =
                        super::direct::new_fold(st.spec, st.inputs, st.fold_cx, st.gcx, scan_desc)
                            .map_err(|e| crate::guard::write_error(eb, &e))?;
                    new_fold
                } else {
                    fold
                };

                super::ops::clear_slot(st.dim_slot.cast())
                    .map_err(|e| crate::guard::write_error(eb, &e))?;
                loop {
                    let mut pio = CTgvIo::default().integers(&[4]).ptrs((arm,));
                    two_call(TwoHostOp::Exec as u32, &mut pio, eb)?;
                    let [has_row, ..] = pio.b;
                    if !has_row {
                        break;
                    }
                    {
                        let [_, probe_slot, ..] = pio.p;
                        probe_dims(st_ptr, afold, &hashes, probe_slot, 0, eb)
                    }?;
                }
                if disj {
                    let folded_group = super::abi::output(|out| {
                        super::fold::sift_rs_two_fold_finish(afold, out, eb)
                    })?;
                    let idx = st.n_arm_groups as usize;
                    *st.arm_groups.add(idx) = folded_group;
                    st.n_arm_groups += 1;
                    st.cells += sift_two_fold_cells(afold);
                    st.disjoint_folds += 1;
                }
            }
            if sift_two_hash_left(hashes[0]) {
                let arm0 = list_nth_ptr(st.arms, 0);
                let mut nio = CTgvIo::default().integers(&[2]).ptrs((arm0,));
                two_call(TwoHostOp::Exec as u32, &mut nio, eb)?;
                let [_, null_slot, ..] = nio.p;
                none = null_slot;

                super::ops::clear_slot(st.dim_slot.cast())
                    .map_err(|e| crate::guard::write_error(eb, &e))?;
                loop {
                    let sp = sift_two_hash_unmatched(hashes[0]);
                    if sp.is_null() {
                        break;
                    }
                    store_dim(st, 0, sp, eb)?;
                    probe_dims(st_ptr, fold, &hashes, none, 1, eb)?;
                }
            }
            Ok(())
        })();
        if !none.is_null() {
            let _ = super::ops::drop_slot(none.cast())
                .map_err(|e| crate::guard::write_error(ptr::null_mut(), &e));
        }
        for h in hashes {
            if !h.is_null() {
                sift_two_hash_close(h);
            }
        }
        res
    }
}

unsafe fn two_add_group_stats(g: *const c_void, ex: &mut CSiftAggExplainStats, sum_peak: bool) {
    if g.is_null() {
        return;
    }
    let mut puts = 0u64;
    let mut bytes = 0u64;
    // SAFETY: reads group spill stats, parts, bytes, and budget directly in Rust.
    unsafe {
        sift_agg_group_spill_stats(g, &mut puts, &mut bytes);
        let parts = sift_agg_group_spill_parts(g);
        let peak = sift_agg_group_bytes(g);
        let budget = sift_agg_group_budget(g);
        sift_rs_two_add_group_stats(ex, puts, bytes, parts, peak, budget, sum_peak);
    }
}

pub unsafe fn two_explain_routes(
    st_ptr: *mut PgCustomScanState,
    es: *mut PgExplainState,
    analyze: bool,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let narms = list_len(st.arms);
    let mut routes = Vec::with_capacity(narms as usize);
    let mut keys = Vec::with_capacity(narms as usize);
    for i in 0..narms {
        let arm = list_nth_ptr(st.arms, i);
        let Some(state) = (unsafe { super::explain::arm_state(arm) })
            .map_err(|e| unsafe { crate::guard::write_error(eb, &e) })?
        else {
            continue;
        };
        let Some(spec) = (unsafe { state.spec.as_ref() }) else {
            continue;
        };
        let Some(route) = (unsafe {
            spec.route
                .cast::<crate::shared::plan_scope_route_cache::CSiftAggScopeRoute>()
                .as_ref()
        }) else {
            continue;
        };
        if route.keys.is_null() && (!analyze || route.router.is_null()) {
            continue;
        }
        routes.push((route, spec.relid));
        keys.push(sift_agg_two::cohort::ExplainRouteKey {
            eff_oid: if route.summary_oid == 0 {
                spec.relid
            } else {
                route.summary_oid
            },
            ord: route.ord as u32,
            once: route.once,
            has_router: !route.router.is_null(),
            kept: route.kept as u64,
            total: route.total as u64,
        });
    }
    let sel = sift_agg_two::cohort::dedup_explain_routes(&keys, analyze, 16);
    if let Some(&first) = sel.first() {
        let emit_one = |idx: usize| unsafe {
            let (route, relid) = routes[idx];
            crate::abi::pg_leaves::c_try(|| {
                crate::host::sift_agg_scope_route_explain(route, relid, es)
            })
            .map_err(|e| crate::guard::write_error(eb, &e))
        };
        emit_one(first)?;
        if sel.len() > 1 {
            let grp = c"Scope Routes".as_ptr();
            let s1 = unsafe { explain_group(true, es, grp, grp, false, eb) };
            if s1 != SiftStatus::Ok {
                return Err(s1);
            }
            for sidx in sel {
                let rlbl = c"Route".as_ptr();
                let s2 = unsafe { explain_group(true, es, rlbl, ptr::null(), true, eb) };
                if s2 != SiftStatus::Ok {
                    return Err(s2);
                }
                emit_one(sidx)?;
                let s3 = unsafe { explain_group(false, es, rlbl, ptr::null(), true, eb) };
                if s3 != SiftStatus::Ok {
                    return Err(s3);
                }
            }
            let s4 = unsafe { explain_group(false, es, grp, grp, false, eb) };
            if s4 != SiftStatus::Ok {
                return Err(s4);
            }
        }
    }
    Ok(())
}

pub unsafe fn two_explain_arms(
    st_ptr: *mut PgCustomScanState,
    es: *mut PgExplainState,
    text_fmt: bool,
    verbose: bool,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let st = state_tail(st_ptr);
        let mut ex: CSiftAggExplainStats = core::mem::zeroed();
        let mut star_passes = 0u32;
        two_add_group_stats(st.group, &mut ex, true);
        for i in 0..st.n_arm_groups.max(0) as usize {
            two_add_group_stats(*st.arm_groups.add(i), &mut ex, true);
        }
        ex.spill_count += st.inner_spill_count;
        ex.spill_bytes += st.inner_spill_bytes;
        ex.spill_partitions += st.inner_spill_parts;
        ex.peak_mem_bytes = ex.peak_mem_bytes.max(st.inner_peak_bytes);
        ex.budget_mem_bytes = ex.budget_mem_bytes.max(st.inner_budget_bytes);
        let narms = list_len(st.arms);
        for i in 0..narms {
            let arm = list_nth_ptr(st.arms, i);

            if let Some(state) =
                super::explain::arm_state(arm).map_err(|e| crate::guard::write_error(eb, &e))?
            {
                sift_rs_two_accum_arm_stats(&mut ex, &state.stats);
                star_passes = star_passes.max(state.star_passes);
                two_add_group_stats(state.group.cast(), &mut ex, false);
            }
        }
        if text_fmt {
            if star_passes > 1 {
                let s = explain_int(
                    es,
                    c"Lookup Passes".as_ptr(),
                    ptr::null(),
                    i64::from(star_passes),
                    eb,
                );
                if s != SiftStatus::Ok {
                    return Err(s);
                }
            }
            if ex.spill_count > 0 || verbose {
                let mut buf = [0; 160];

                sift_rs_two_fmt_io_mem(
                    ex.peak_mem_bytes,
                    ex.budget_mem_bytes,
                    ex.spill_count,
                    ex.spill_bytes,
                    ex.spill_partitions,
                    buf.as_mut_ptr(),
                    buf.len(),
                );

                let s = explain_text(es, c"I/O and Memory".as_ptr(), buf.as_ptr(), eb);
                if s != SiftStatus::Ok {
                    return Err(s);
                }
            }
            return Ok(());
        }
        if sift_rs_two_explain_has_stats(&ex) {
            super::explain::explain_aggregate(es, &ex)
                .map_err(|e| crate::guard::write_error(eb, &e))?;
        }
        Ok(())
    }
}

struct DimCompatCtx {
    x: *const crate::abi::spec::CSiftAggExt,
    y: *const crate::abi::spec::CSiftAggExt,
    pa: *const c_void,
    pb: *const c_void,
    estate: *mut PgExecutorState,
    eb: *mut SiftErrBuf,
}

unsafe extern "C" fn dim_compat_cb(arg: *mut c_void, d: c_int, j: c_int) -> bool {
    // SAFETY: `arg` points to stack-live `DimCompatCtx`.
    let c = unsafe { &*arg.cast::<DimCompatCtx>() };
    // SAFETY: `x.dim[d]` and `y.dim[j]` are valid within `ndims`.
    let xdim = unsafe { &(*c.x).dim[d as usize] };
    let ydim = unsafe { &(*c.y).dim[j as usize] };
    if !unsafe { sift_two_xdim_keys_match(xdim, ydim, true) } {
        return false;
    }
    let mut io = CTgvIo::default()
        .integers(&[1, i64::from(d), i64::from(j)])
        .ptrs((c.estate, c.pa.cast_mut(), c.pb.cast_mut()));
    let ok = unsafe { two_call(TwoHostOp::Extplan as u32, &mut io, c.eb) }.is_ok();
    let [compatible, ..] = io.b;
    ok && compatible
}

unsafe fn arms_scan_compatible(a: *const c_void, b: *const c_void, eb: *mut SiftErrBuf) -> bool {
    let mut io = CTgvIo::default()
        .integers(&[2])
        .ptrs((a.cast_mut(), b.cast_mut()));
    let failed = unsafe { two_call(TwoHostOp::Extplan as u32, &mut io, eb) }.is_err();
    let [available, same_quals, ..] = io.b;
    if failed || !available {
        return false;
    }
    let [
        flags,
        summaries,
        ordinals,
        relation_ids,
        index_ids,
        dimensions,
        ..,
    ] = io.u;
    let f = flags;
    let [_, sources_a, sources_b, keys_a, keys_b, ..] = io.i;
    if !sift_rs_two_arms_scan_meta_compat(
        sources_a as c_int,
        sources_b as c_int,
        (f & 1) != 0,
        (f & 2) != 0,
        (f & 4) != 0,
        (f & 8) != 0,
        (f & 16) != 0,
        (f & 32) != 0,
        (f & 64) != 0,
        (f & 128) != 0,
        (f & 256) != 0,
        (f & 512) != 0,
        (f & 1024) != 0,
        (summaries & 0xffff_ffff) as u32,
        (summaries >> 32) as u32,
        (ordinals & 0xffff_ffff) as u32,
        (ordinals >> 32) as u32,
        (f & 2048) != 0,
        (f & 4096) != 0,
        (f & 8192) != 0,
        (f & 16384) != 0,
        (f & 32768) != 0,
        (f & 65536) != 0,
        (f & 131072) != 0,
        (relation_ids & 0xffff_ffff) as u32,
        (relation_ids >> 32) as u32,
        (index_ids & 0xffff_ffff) as u32,
        (index_ids >> 32) as u32,
        keys_a as c_int,
        keys_b as c_int,
        (dimensions & 0xffff_ffff) as u32,
        (dimensions >> 32) as u32,
    ) {
        return false;
    }
    if (f & 1) != 0 {
        let [_, _, _, _, _, estate_addr, ..] = io.i;
        let [_, _, plan_a, plan_b, paths_a, paths_b, ..] = io.p;
        let mut ctx = DimCompatCtx {
            x: plan_a.cast(),
            y: plan_b.cast(),
            pa: paths_a,
            pb: paths_b,
            estate: estate_addr as usize as *mut PgExecutorState,
            eb,
        };
        let npa = list_len(ctx.pa.cast());
        let npb = list_len(ctx.pb.cast());
        if !unsafe {
            sift_rs_two_star_dims_compat(
                ctx.x,
                ctx.y,
                npa,
                npb,
                (&raw mut ctx).cast(),
                dim_compat_cb,
            )
        } {
            return false;
        }
    }
    same_quals
}

struct ArmsCompatCtx {
    ists: *const *mut c_void,
    eb: *mut SiftErrBuf,
}

unsafe extern "C" fn arms_compat_cb(arg: *mut c_void, rep: c_int, arm: c_int) -> bool {
    // SAFETY: `arg` points to stack-live `ArmsCompatCtx`.
    let c = unsafe { &*arg.cast::<ArmsCompatCtx>() };
    // SAFETY: `rep` and `arm` index `c.ists`.
    unsafe { arms_scan_compatible(*c.ists.add(rep as usize), *c.ists.add(arm as usize), c.eb) }
}

pub unsafe fn two_partition_cohorts_inner(
    order: *const c_int,
    nord: c_int,
    narms: c_int,
    eligible: *const PgBitmapset,
    csss: *mut *mut c_void,
    ists: *mut *mut c_void,
    has_pair: bool,
    pair_a0: c_int,
    pair_a1: c_int,
    cohort_of: *mut c_int,
    cohort_sz: *mut c_int,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut elig = vec![false; narms.max(1) as usize];
        for &a in sift_pg_base::guard::opt_slice(order, nord.max(0) as usize) {
            if !pg_bms_is_member(a, eligible) {
                continue;
            }
            let mut io = CTgvIo::default()
                .integers(&[3])
                .ptrs((*csss.add(a as usize), *ists.add(a as usize)));
            two_call(TwoHostOp::Extplan as u32, &mut io, eb)?;
            let [eligible_value, ..] = io.b;
            if eligible_value {
                elig[a as usize] = true;
            }
        }
        let mut ctx = ArmsCompatCtx {
            ists: ists.cast_const(),
            eb,
        };
        Ok(sift_rs_two_partition_arm_cohorts(
            order,
            nord,
            narms,
            elig.as_ptr(),
            has_pair,
            pair_a0,
            pair_a1,
            cohort_of,
            cohort_sz,
            (&raw mut ctx).cast(),
            arms_compat_cb,
        ))
    }
}

/// Direct C-ABI export of `sift_two_partition_cohorts` (`src/agg/two/ffi.h`).
///
/// # Safety
/// All pointers satisfy C-ABI contracts.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_two_partition_cohorts(
    order: *const c_int,
    nord: c_int,
    narms: c_int,
    eligible: *const PgBitmapset,
    csss: *mut *mut c_void,
    ists: *mut *mut c_void,
    has_pair: bool,
    pair_a0: c_int,
    pair_a1: c_int,
    cohort_of: *mut c_int,
    cohort_sz: *mut c_int,
) -> c_int {
    let mut out = 0;
    // SAFETY: runs inside `pg_rs_call` with zero live `Drop` locals.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            match two_partition_cohorts_inner(
                order, nord, narms, eligible, csss, ists, has_pair, pair_a0, pair_a1, cohort_of,
                cohort_sz, eb,
            ) {
                Ok(n) => {
                    out = n;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    out
}

pub unsafe fn two_pair_rollup_ok(
    outer_spec: *const CSiftAggSpec,
    ist0: *const c_void,
    ist1: *const c_void,
    p0: *const c_void,
    p1: *const c_void,
    sub_ecol: c_int,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if sub_ecol < 0 || !arms_scan_compatible(ist0, ist1, eb) {
            return Ok(false);
        }
        let mut m0 = [0u64; 5];
        let mut m1 = [0u64; 5];
        let mut io = CTgvIo::default().integers(&[4]).ptrs((
            ist0.cast_mut(),
            ist1.cast_mut(),
            p0.cast_mut(),
            p1.cast_mut(),
            m0.as_mut_ptr(),
            m1.as_mut_ptr(),
        ));
        two_call(TwoHostOp::Extplan as u32, &mut io, eb)?;
        let [comparable, ..] = io.b;
        if !comparable {
            return Ok(false);
        }
        let [rewrite_id, left_leaves, right_leaves, ..] = io.u;
        let rewrite_dist_id = rewrite_id;
        let leaves0 = left_leaves as usize as *const c_int;
        let leaves1 = right_leaves as usize as *const c_int;
        let [_, left_count, right_count, ..] = io.i;
        let n0 = left_count as c_int;
        let n1 = right_count as c_int;
        let mut map = [0; SIFT_AGG_XELEM_COLS];
        let mut identity = true;
        if !sift_rs_two_pair_elem_check(
            leaves0,
            n0,
            leaves1,
            n1,
            map.as_mut_ptr(),
            &mut identity,
            m0.as_ptr(),
            m1.as_ptr(),
            5,
        ) {
            return Ok(false);
        }
        let mut pay0 = [0u32; 16];
        let mut pay1 = [0u32; 16];
        let mut mio = CTgvIo::default()
            .integers(&[5, i64::from(n0), i64::from(sub_ecol)])
            .ptrs((
                outer_spec.cast_mut(),
                ist0.cast_mut(),
                ist1.cast_mut(),
                p0.cast_mut(),
                p1.cast_mut(),
                map.as_mut_ptr(),
            ))
            .flags(&[identity])
            .unsigned(&[
                pay0.as_mut_ptr() as usize as u64,
                pay1.as_mut_ptr() as usize as u64,
            ]);
        two_call(TwoHostOp::Extplan as u32, &mut mio, eb)?;
        let [_, equivalent, ..] = mio.b;
        if !equivalent {
            return Ok(false);
        }
        let [metadata, ..] = mio.p;
        let meta_i = metadata.cast::<c_int>();
        let ok_meta = {
            let p0_mrl = *meta_i.add(0);
            let p1_mrl = *meta_i.add(1);
            let p0_dld = *meta_i.add(2);
            let p1_dld = *meta_i.add(3);
            let p0_med = *meta_i.add(4);
            let p1_med = *meta_i.add(5);
            let p0_nsk = *meta_i.add(6);
            let p1_nsk = *meta_i.add(7);
            let p0_mdr = *meta_i.add(8);
            let p1_mdr = *meta_i.add(9);
            let p0_mip = *meta_i.add(10);
            let p1_mip = *meta_i.add(11);
            let n_lpay = *meta_i.add(12);
            let [
                _,
                _,
                lookup_dims,
                filter_union,
                key_flags,
                aggregate_counts,
                ..,
            ] = mio.u;
            sift_rs_two_pair_rollup_meta_ok(
                sub_ecol,
                p0_mrl,
                p1_mrl,
                p0_dld,
                p1_dld,
                p0_med,
                p1_med,
                (lookup_dims & 0xffff_ffff) as u32,
                (lookup_dims >> 32) as u32,
                pay0.as_ptr(),
                pay1.as_ptr(),
                n_lpay,
                filter_union,
                p0_nsk,
                p1_nsk,
                (key_flags & 1) != 0,
                (key_flags & 2) != 0,
                (key_flags & 4) != 0,
                (key_flags & 8) != 0,
                (aggregate_counts & 0xffff_ffff) as u32,
                (aggregate_counts >> 32) as u32,
                p0_mdr,
                p1_mdr,
                p0_mip,
                p1_mip,
            )
        };
        if !ok_meta {
            return Ok(false);
        }
        let mut m = rewrite_dist_id;
        while m != 0 {
            let j = m.trailing_zeros() as c_int;
            m &= m - 1;
            let mut aio = CTgvIo::default()
                .integers(&[6, i64::from(j)])
                .ptrs((p0.cast_mut(), p1.cast_mut()));
            two_call(TwoHostOp::Extplan as u32, &mut aio, eb)?;
            if !{
                let [_, _, left_index, right_index, ..] = aio.i;
                let [left_distinct, right_distinct, same_bin, ..] = aio.b;
                let [left_type, right_type, ..] = aio.u;
                sift_rs_two_pair_rollup_agg_ok(
                    left_type as u32,
                    right_type as u32,
                    left_distinct,
                    right_distinct,
                    left_index as c_int,
                    right_index as c_int,
                    same_bin,
                    map.as_ptr(),
                    n0,
                )
            } {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
