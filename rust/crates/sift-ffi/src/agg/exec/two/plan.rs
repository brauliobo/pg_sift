//! Rust planner path construction for Sift Two-Level Aggregate
//! (replaces `src/host_pg/agg_exec_two_plan.c`, 869 LOC).

use crate::agg::exec::abi::misc::sift_enable_agg;
use crate::agg::exec::abi::pg_sys::cpu_operator_cost;
use crate::agg::exec::abi::pg_sys::cpu_tuple_cost;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::spec::CSiftAggSpec;
use crate::agg::exec::two::abi::{
    CTwoPlan, TWO_ARM_RAW, TWO_ARM_STORED, pg_bms_free, pg_bms_next_member, pg_lappend,
    pg_lappend_int, pg_list_concat, pg_list_copy, pg_list_free, pg_list_len, pg_list_nth,
    pg_list_nth_int, two_call, two_pg_ptr_call,
};
use crate::agg::exec::two::compile::{arms_of, compile_aggs, compile_keys, compile_sets, refused};
use crate::agg::exec::two::disjoint::{
    two_arm_cost, two_arm_read_inner, two_arms_stream, two_disjoint_arms,
};
use crate::agg::exec::two::plan_bridges::CTwoSummaryMemo;
use crate::agg::exec::two::plan_exports::{
    sift_rs_two_accum_arm_costs, sift_rs_two_combine_arm_dim_costs, sift_rs_two_finalize_path_cost,
    sift_rs_two_fold_cost,
};
use crate::agg::exec::two::spine::{
    two_candidates, two_from, two_outer_parallel_safe, two_pack_dims,
};
use crate::tgv_host::{CTgvIo, TWO_OP_AGG_CALL, TWO_OP_PLAN, tgv_pg_rs_call};
use sift_agg_two::plan_cost::{TwoArmCostEntry, TwoArmCostSummary, TwoDimCostEntry};

pub(crate) use crate::agg::exec::two::compile::two_phvs;

use crate::abi::consts::UPPERREL_GROUP_AGG;
const SIFT_AGG_ARM_TWO_LEVEL: u32 = 3;
use crate::abi::consts::AGG_REFUSE_NONE;
const AGG_REFUSE_GROUP_MEMORY: u32 = 25;

unsafe fn spine_private(t: &CTwoPlan, eb: *mut SiftErrBuf) -> Result<*mut c_void, SiftStatus> {
    if t.ndims == 0 {
        return Ok(ptr::null_mut());
    }
    let mut dims: *mut c_void = ptr::null_mut();
    for d in 0..t.ndims {
        // SAFETY: `t.dim` covers `t.ndims`.
        let dm = unsafe { &*t.dim.add(d as usize) };
        let mut il: *mut c_void = ptr::null_mut();
        let mut m = -1;
        loop {
            m = unsafe { pg_bms_next_member(dm.rels, m) };
            if m < 0 {
                break;
            }
            il = unsafe { pg_lappend_int(il, m, eb) }?;
        }
        let mut io = CTgvIo::default();
        io.i[0] = 29; // list_make5(makeInteger(kind), il, cell_keys, spine_keys, list_make4(ops, colls, null_safe, match_quals))
        io.i[1] = i64::from(dm.kind);
        io.p[0] = il;
        io.p[1] = dm.cell_keys;
        io.p[2] = dm.spine_keys;
        io.p[3] = dm.ops;
        io.p[4] = dm.colls;
        io.p[5] = dm.null_safe;
        io.u[0] = dm.match_quals as usize as u64;
        unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
        dims = unsafe { pg_lappend(dims, io.p[0], eb) }?;
    }
    let mut out = unsafe { pg_lappend(ptr::null_mut(), dims, eb) }?;
    out = unsafe { pg_lappend(out, t.post_quals, eb) }?;
    Ok(out)
}

unsafe fn build_two_path(
    t: &mut CTwoPlan,
    output_rel: *mut c_void,
    having: *mut c_void,
    groups: f64,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut sio = CTgvIo::default();
    sio.i[0] = 10; // sift_two_plan_sort(t)
    sio.p[0] = (t as *mut CTwoPlan).cast();
    unsafe { two_call(TWO_OP_AGG_CALL, &mut sio, eb) }?;
    let sorted = t.sorted && !t.sort.is_null();
    let mut parallel_safe = unsafe { two_outer_parallel_safe(t, output_rel, having, eb) }?;
    let mut memo = CTwoSummaryMemo {
        oid: [0; 32],
        share: [0.0; 32],
        read_cost: [0.0; 32],
        n: 0,
    };
    let mut arm_entries = Vec::with_capacity(t.narms.max(1) as usize);
    let mut stream_specs: Vec<*const CSiftAggSpec> = Vec::new();
    let mut arms: *mut c_void = ptr::null_mut();
    let mut stored_arms: *mut c_void = ptr::null_mut();
    for i in 0..t.narms {
        // SAFETY: `t.arm` covers `t.narms`.
        let arm = unsafe { &*t.arm.add(i as usize) };
        let mut group: *const c_void = ptr::null();
        let mut ispec: *mut CSiftAggSpec = ptr::null_mut();
        let read =
            unsafe { two_arm_read_inner(arm.path, !arm.id.is_null(), &mut group, &mut ispec, eb) }?;
        let mut arm_fold = 0.0f64;
        let mut sum_oid = 0u32;
        let mut sum_read = 0.0f64;
        let arm_cost = unsafe {
            two_arm_cost(
                arm.path,
                read,
                group,
                ispec,
                &mut arm_fold,
                &mut memo,
                Some(&mut sum_oid),
                Some(&mut sum_read),
                eb,
            )
        }?;
        let mut raw_arm_fold = arm_fold;
        let mut raw_arm_cost = arm_cost;
        if read == TWO_ARM_STORED {
            raw_arm_cost = unsafe {
                two_arm_cost(
                    arm.path,
                    TWO_ARM_RAW,
                    group,
                    ispec,
                    &mut raw_arm_fold,
                    ptr::null_mut(),
                    None,
                    None,
                    eb,
                )
            }?;
            stored_arms = unsafe { pg_lappend_int(stored_arms, i, eb) }?;
        }
        let mut pio = CTgvIo::default();
        pio.i[0] = 30; // arm.path->rows, arm.rel->rows, arm.path->parallel_safe, group && group->path.parallel_aware
        pio.p[0] = arm.path;
        pio.p[1] = arm.rel;
        pio.p[2] = group.cast_mut();
        unsafe { two_call(TWO_OP_PLAN, &mut pio, eb) }?;
        arm_entries.push(TwoArmCostEntry {
            path_rows: pio.f[0],
            rel_rows: pio.f[1],
            arm_cost,
            arm_fold,
            raw_arm_cost,
            raw_arm_fold,
            sum_read,
            read,
            sum_oid,
        });
        if (read == TWO_ARM_RAW || read == TWO_ARM_STORED)
            && !ispec.is_null()
            && !pio.b[1]
            && stream_specs.len() < 32
        {
            stream_specs.push(ispec.cast_const());
        }
        parallel_safe &= pio.b[0];
        arms = unsafe { pg_lappend(arms, arm.path, eb) }?;
    }
    let mut sum = TwoArmCostSummary::default();
    unsafe { sift_rs_two_accum_arm_costs(arm_entries.as_ptr(), t.narms, &mut sum) };
    if t.narms > 1 && !stored_arms.is_null() {
        let mut cio = CTgvIo::default();
        cio.i[0] = 11; // sift_two_cohort_worth_stored(t, stored_arms)
        cio.p[0] = (t as *mut CTwoPlan).cast();
        cio.p[1] = stored_arms;
        unsafe { two_call(TWO_OP_AGG_CALL, &mut cio, eb) }?;
        if !cio.b[0] {
            unsafe { pg_list_free(stored_arms) };
            stored_arms = ptr::null_mut();
        }
    }
    let mut dim_entries = Vec::with_capacity(t.ndims.max(0) as usize);
    for d in 0..t.ndims {
        // SAFETY: `t.dim` covers `t.ndims`.
        let dm = unsafe { &*t.dim.add(d as usize) };
        let mut dio = CTgvIo::default();
        dio.i[0] = 31; // path->total_cost, path->rows, path->parallel_safe
        dio.p[0] = dm.path;
        unsafe { two_call(TWO_OP_PLAN, &mut dio, eb) }?;
        dim_entries.push(TwoDimCostEntry {
            total_cost: dio.f[0],
            rows: dio.f[1],
            npairs: unsafe { pg_list_len(dm.cell_keys, eb) }?,
            _pad: 0,
        });
        parallel_safe &= dio.b[0];
    }
    let mut cost_io = CTgvIo::default();
    cost_io.i[0] = 12; // shared_savings, dim_cost, input->rows
    cost_io.p[0] = arms;
    cost_io.p[1] = t.input;
    unsafe { two_call(TWO_OP_AGG_CALL, &mut cost_io, eb) }?;
    let mut startup = 0.0f64;
    let mut cells = 0.0f64;
    let mut fold_cells = 0.0f64;
    let can_stream = unsafe { two_arms_stream(&stream_specs, t.narms, eb) }?;
    unsafe {
        sift_rs_two_combine_arm_dim_costs(
            &sum,
            !stored_arms.is_null(),
            can_stream,
            cost_io.f[0],
            cost_io.f[1],
            if dim_entries.is_empty() {
                ptr::null()
            } else {
                dim_entries.as_ptr()
            },
            t.ndims,
            f64::from_bits(cost_io.u[0]),
            cpu_tuple_cost,
            cpu_operator_cost,
            &mut startup,
            &mut cells,
            &mut fold_cells,
        );
    }
    for d in 0..t.ndims {
        // SAFETY: `t.dim` covers `t.ndims`.
        arms = unsafe { pg_lappend(arms, (*t.dim.add(d as usize)).path, eb) }?;
    }
    let mut gio = CTgvIo::default();
    gio.i[0] = 13; // sift_agg_spec_has_gen && !sift_two_gen_fits
    gio.p[0] = (t as *mut CTwoPlan).cast();
    gio.f[0] = cells;
    gio.f[1] = groups;
    unsafe { two_call(TWO_OP_AGG_CALL, &mut gio, eb) }?;
    if gio.b[0] {
        let _ = unsafe {
            refused(
                t,
                AGG_REFUSE_GROUP_MEMORY,
                "the states of a generic aggregate for the groups pass the hash memory limit",
                eb,
            )
        }?;
        return Ok(ptr::null_mut());
    }
    let mut jquals = unsafe { pg_list_copy(t.post_quals, eb) }?;
    for d in 0..t.ndims {
        let mq = unsafe { pg_list_copy((*t.dim.add(d as usize)).match_quals, eb) }?;
        jquals = unsafe { pg_list_concat(jquals, mq, eb) }?;
    }
    let mut fio = CTgvIo::default();
    fio.i[0] = 14; // fold_cost PG inputs: join/test QualCost, having_sel, spill_cost
    fio.p[0] = (t as *mut CTwoPlan).cast();
    fio.p[1] = jquals;
    fio.p[2] = having;
    fio.f[0] = fold_cells;
    fio.f[1] = groups;
    unsafe { two_call(TWO_OP_AGG_CALL, &mut fio, eb) }?;
    let fold_extra = sift_rs_two_fold_cost(
        f64::from_bits(fio.u[0]),
        f64::from_bits(fio.u[1]),
        f64::from_bits(fio.u[2]),
        f64::from_bits(fio.u[3]),
        !having.is_null(),
        fio.f[0],
        fold_cells,
        groups,
        fio.f[1],
    );
    let mut total = 0.0f64;
    unsafe {
        sift_rs_two_finalize_path_cost(
            startup,
            cells,
            fold_cells,
            fold_extra,
            (*t.spec).nkeys,
            (*t.spec).naggs,
            sorted,
            groups,
            cpu_operator_cost,
            cpu_tuple_cost,
            &mut startup,
            &mut total,
            &mut (*t.spec).groups_est,
        );
    }
    let mut arm_id_attnos: *mut c_void = ptr::null_mut();
    let disjoint = unsafe { two_disjoint_arms(t, &mut arm_id_attnos, eb) }?;
    let single_id = if t.narms == 1 {
        unsafe { pg_list_nth_int(arm_id_attnos, 0, eb) }?
    } else {
        0
    };
    let mut disjoint_arms: *mut c_void = ptr::null_mut();
    let mut a = -1;
    loop {
        a = unsafe { pg_bms_next_member(disjoint, a) };
        if a < 0 {
            break;
        }
        disjoint_arms = unsafe { pg_lappend_int(disjoint_arms, a, eb) }?;
    }
    unsafe { pg_bms_free(disjoint) };
    let sp_priv = unsafe { spine_private(t, eb) }?;
    let mut bio = CTgvIo::default();
    bio.i[0] = 15; // finalize CustomPath via sift_agg_make_path + sift_two_labels + spec_pack
    bio.p[0..6].copy_from_slice(&[
        (t as *mut CTwoPlan).cast(),
        output_rel,
        having,
        arms,
        sp_priv,
        disjoint_arms,
    ]);
    bio.u[0..4].copy_from_slice(&[
        arm_id_attnos as usize as u64,
        stored_arms as usize as u64,
        startup.to_bits(),
        total.to_bits(),
    ]);
    bio.f[0] = groups;
    bio.i[1] = i64::from(single_id);
    bio.b[0] = sorted;
    bio.b[1] = parallel_safe;
    unsafe { two_call(TWO_OP_AGG_CALL, &mut bio, eb) }?;
    Ok(bio.p[0])
}

unsafe fn compile_two_path(
    t: &mut CTwoPlan,
    output_rel: *mut c_void,
    having: *mut c_void,
    groups: f64,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut spec: CSiftAggSpec = unsafe { core::mem::zeroed() };
    t.spec = &raw mut spec;
    let mut gio = CTgvIo::default();
    gio.i[0] = 16; // sift_agg_group_exprs_of(root) + concat(output_rel->reltarget->exprs, having)
    gio.p[0] = t.root;
    gio.p[1] = output_rel;
    gio.p[2] = having;
    unsafe { two_call(TWO_OP_AGG_CALL, &mut gio, eb) }?;
    t.group_exprs = gio.p[3];
    if !unsafe { compile_keys(t, eb) }?
        || !unsafe { compile_sets(t, eb) }?
        || !unsafe { compile_aggs(t, gio.p[4], eb) }?
    {
        return Ok(ptr::null_mut());
    }
    unsafe { build_two_path(t, output_rel, having, groups, eb) }
}

/// Direct C-ABI export of `sift_agg_two_upper_paths` (`src/agg/two/two.h`).
///
/// # Safety
/// All PostgreSQL planner pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_two_upper_paths(
    root: *mut c_void,
    stage: c_int,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    extra: *mut c_void,
) {
    if stage != UPPERREL_GROUP_AGG || !sift_enable_agg.load(core::sync::atomic::Ordering::Relaxed) {
        return;
    }
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut io = CTgvIo::default();
            io.i[0] = 32; // pre-check hasAggs/IS_DUMMY_REL, extract having, price_distinct_sorts, cheapest_total
            io.p[0] = root;
            io.p[1] = input_rel;
            io.p[2] = output_rel;
            io.p[3] = extra;
            if let Err(st) = two_call(TWO_OP_PLAN, &mut io, eb) {
                return st;
            }
            if !io.b[0] {
                return SiftStatus::Ok;
            }
            let cands = match two_candidates(root, input_rel, eb) {
                Ok(c) => c,
                Err(st) => return st,
            };
            if cands.is_null() {
                return SiftStatus::Ok;
            }
            let mut mio = CTgvIo::default();
            mio.i[0] = 33; // price_distinct_sorts + cheapest_total(output_rel, &groups)
            mio.p[0] = root;
            mio.p[1] = output_rel;
            if let Err(st) = two_call(TWO_OP_PLAN, &mut mio, eb) {
                return st;
            }
            let having = io.p[4];
            let normal = mio.f[0];
            let groups = mio.f[1];
            let nc = match pg_list_len(cands, eb) {
                Ok(n) => n,
                Err(st) => return st,
            };
            let mut best: *mut c_void = ptr::null_mut();
            let mut best_cost = f64::INFINITY;
            let mut why: *mut c_char = ptr::null_mut();
            let mut why_code = AGG_REFUSE_NONE;
            for i in 0..nc {
                let cand = match pg_list_nth(cands, i, eb) {
                    Ok(c) => c,
                    Err(st) => return st,
                };
                let mut t = CTwoPlan {
                    root,
                    input: input_rel,
                    ..CTwoPlan::default()
                };
                match two_from(&mut t, cand, eb) {
                    Ok(true) => {}
                    Ok(false) => continue,
                    Err(st) => return st,
                }
                match arms_of(&mut t, eb) {
                    Ok(true) => {}
                    Ok(false) => {
                        if t.candidate && why.is_null() {
                            why = t.why;
                            why_code = t.why_code;
                        }
                        continue;
                    }
                    Err(st) => return st,
                }
                let cp = match compile_two_path(&mut t, output_rel, having, groups, eb) {
                    Ok(p) => p,
                    Err(st) => return st,
                };
                if cp.is_null() {
                    if why.is_null() {
                        why = t.why;
                        why_code = t.why_code;
                    }
                    continue;
                }
                let mut cio = CTgvIo::default();
                cio.i[0] = 9; // path->total_cost
                cio.p[0] = cp;
                if let Err(st) = two_call(TWO_OP_PLAN, &mut cio, eb) {
                    return st;
                }
                if best.is_null() || cio.f[0] < best_cost {
                    best = cp;
                    best_cost = cio.f[0];
                }
            }
            let mut fin = CTgvIo::default();
            fin.i[0] = 17; // add_path + arm_priced/force_price or refuse
            fin.p[0..3].copy_from_slice(&[output_rel, best, why.cast()]);
            fin.f[0] = normal;
            fin.u[0..2].copy_from_slice(&[u64::from(why_code), u64::from(SIFT_AGG_ARM_TWO_LEVEL)]);
            match two_call(TWO_OP_AGG_CALL, &mut fin, eb) {
                Ok(()) => SiftStatus::Ok,
                Err(st) => st,
            }
        });
    }
}

unsafe fn two_plan_path_inner(
    root: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    custom_plans: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 34; // extract best->custom_private & arm_used
    io.p[0] = root;
    io.p[1] = best;
    unsafe { two_call(TWO_OP_PLAN, &mut io, eb) }?;
    let priv_l = io.p[2];
    let rest = unsafe { pg_list_nth(priv_l, 4, eb) }?;
    let dims0 = unsafe { pg_list_nth(rest, 2, eb) }?;
    let mut inputs = unsafe { pg_list_nth(priv_l, 3, eb) }?;
    let ncp = unsafe { pg_list_len(custom_plans, eb) }?;
    let ndims = if dims0.is_null() {
        0
    } else {
        unsafe { pg_list_len(pg_list_nth(dims0, 0, eb)?, eb) }?
    };
    let dims = unsafe { two_pack_dims(dims0, ncp - ndims, custom_plans, &mut inputs, eb) }?;
    let mut mk = CTgvIo::default();
    mk.i[0] = 35; // build CustomScan node
    mk.p = [best, tlist, custom_plans, inputs, dims, rest];
    unsafe { two_call(TWO_OP_PLAN, &mut mk, eb) }?;
    Ok(mk.p[0])
}

/// `PlanCustomPath` callback for `sift_agg_two_path_methods`.
///
/// # Safety
/// All PostgreSQL planner pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_two_plan_path(
    root: *mut c_void,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    _clauses: *mut c_void,
    custom_plans: *mut c_void,
) -> *mut c_void {
    unsafe { two_pg_ptr_call(|eb| two_plan_path_inner(root, best, tlist, custom_plans, eb)) }
}
