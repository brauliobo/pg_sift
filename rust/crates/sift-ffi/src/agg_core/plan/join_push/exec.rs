//! PlanCustomPath & CustomExecMethods for Sift Join Key Aggregate.

use core::ffi::{CStr, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_cost::join_push::{PushKeyCollector, push_scan_chunk_plan};
use sift_host::SiftError;

use crate::agg_core::plan::star_abi::{SAGG_J_INNER_EQUI, SAGG_J_SEMI_EQUI};
use crate::agg_plan_ffi::scope_abi::CSiftScopeWeights;
use crate::agg1_exec_ffi::abi::CSiftAggCol;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExplainStats, CSiftAggScanStats, CSiftAggSpec};
use crate::r3_aex_ffi::explain_stats::sift_agg_explain_scan_stats;
use crate::r3_ajsp_ffi::join_lookup_found::explain_lookup_reads;
use crate::r3_ajsp_ffi::join_pg_leaf::{
    jpg, jpg_in, jpg4, list_append, list_copy, list_len, list_make_ptrs, list_nth, mcxt_delete,
    mcxt_reset, p_u64, pc_u64, pg_copy_object, pg_drop_owned_slot, pg_own_box, pg_var_info, u64_p,
    u64_pm,
};
use crate::r3_ajsp_ffi::scope_route::CSiftAggScopeRoute;
use crate::r3_core_ffi::memtrack::{CMemTracker, sift_mem_end, sift_mem_init_sub, sift_mem_used};
use crate::tbc_rest_ffi::agg_join_ffi::exports::child_resno;

use crate::abi::consts::EXEC_FLAG_EXPLAIN_ONLY;

// ---- PlanCustomPath & CustomExecMethods for Sift Join Key Aggregate ----

pub(crate) fn push_plan_path(
    root: u64,
    _rel: u64,
    best: u64,
    tlist: u64,
    _clauses: u64,
    custom_plans: u64,
) -> Result<u64, SiftError> {
    let bp = jpg4(153, best, 0, 0, &[])?;
    let cpriv = bp[2];
    let flags = bp[3];
    let spec_pack = list_nth(cpriv, 0)?;
    let scan_tlist = list_nth(cpriv, 1)?;
    let having = list_nth(cpriv, 2)?;
    let join = list_nth(cpriv, 3)?;
    let spec_ptr = jpg(123, spec_pack, 0, 7)?;
    let dim_var = list_nth(join, 1)?;
    let child_plan = list_nth(custom_plans, 0)?;
    let child_tl = jpg4(78, child_plan, 0, 0, &[])?[1];
    let resno = child_resno(child_tl, dim_var)?;
    if resno == 0 {
        return Err(SiftError::Invariant {
            msg: "sift: the small side of the join does not give its join column".into(),
        });
    }
    let rw_tl = jpg(129, tlist, 0, 0)?;
    let rw_qual = jpg(129, having, 0, 1)?;
    let dv = pg_var_info(dim_var)?;
    let join_meta = list_make_ptrs(&[
        list_nth(join, 0)?,
        jpg(14, resno as i64 as u64, 0, 2)?,
        jpg(14, u64::from(dv.2), 0, 2)?,
    ])?;
    let cs_priv = list_make_ptrs(&[spec_pack, join_meta, list_nth(join, 2)?])?;
    let mut custom_exprs = 0u64;
    jpg(146, spec_ptr, u64_pm(&raw mut custom_exprs), 2)?;
    let plan = jpg_in(
        505,
        0,
        3,
        6,
        &[
            rw_tl,
            rw_qual,
            flags,
            custom_plans,
            scan_tlist,
            cs_priv,
            custom_exprs,
        ],
    )?;
    // SAFETY: `spec_ptr` was unpacked by `sift_agg_spec_unpack`.
    let sp = unsafe { &*pc_u64::<CSiftAggSpec>(spec_ptr) };
    jpg(504, root, u64::from(sp.relid), 2)?;
    if !sp.route.is_null() {
        // SAFETY: `sp.route` is a valid `CSiftAggScopeRoute*`.
        let summary_oid = unsafe { (*sp.route.cast::<CSiftAggScopeRoute>()).summary_oid };
        if summary_oid != 0 {
            jpg(504, root, u64::from(summary_oid), 2)?;
        }
    }
    Ok(plan)
}

struct PushState {
    own_slot: *mut c_void,
    spec: u64,
    key: u64,
    resno: i32,
    elemtype: u32,
    scope_key: u64,
    ops: u64,
    heap: u64,
    index: u64,
    gcx: u64,
    group: u64,
    order: u64,
    stats: CSiftAggScanStats,
    nvalues: i32,
    ran: bool,
    semi: bool,
}

fn push_state_ptr(node: u64) -> Result<*mut PushState, SiftError> {
    let raw = jpg4(94, node, 0, 0, &[])?[2];
    if raw == 0 {
        return Err(SiftError::Invariant {
            msg: "sift: missing PushState".into(),
        });
    }
    Ok(p_u64::<PushState>(raw))
}

fn push_begin(node: u64, estate: u64, eflags: c_int) -> Result<(), SiftError> {
    let cs = jpg4(82, node, 0, 0, &[])?[1];
    let cs80 = jpg4(80, cs, 0, 0, &[])?;
    let custom_plans = cs80[2];
    let cpriv = cs80[3];
    let e86 = jpg4(86, estate, 0, 0, &[])?;
    let qcx = e86[0];
    let snap = e86[1];
    let param_info = e86[2];

    let spec = jpg(123, list_nth(cpriv, 0)?, param_info, 7)?;
    jpg(148, spec, node, 5)?;
    let join = list_nth(cpriv, 1)?;
    let key = list_nth(join, 0)?;
    let resno = jpg(14, list_nth(join, 1)?, 0, 3)? as i64 as i32;
    let elemtype = jpg(14, list_nth(join, 2)?, 0, 3)? as u32;
    let semi = jpg(14, list_nth(cpriv, 2)?, 1, 3)? != 0;

    // SAFETY: `spec` was unpacked by `sift_agg_spec_unpack`.
    let (relid, is_table, route_keys) = unsafe {
        let sp = &*pc_u64::<CSiftAggSpec>(spec);
        let rk = if !sp.route.is_null() {
            (*sp.route.cast::<CSiftAggScopeRoute>()).keys as usize as u64
        } else {
            0
        };
        (sp.relid, sp.is_table, rk)
    };
    let scope_key = if route_keys != 0 {
        jpg(100, route_keys, node, 2)?
    } else {
        0
    };
    let ops = jpg4(507, u64::from(relid), u64::from(is_table), 7, &[1])?[0];
    let index = if is_table {
        0
    } else {
        jpg(104, u64::from(relid), 1, 0)?
    };
    let heap_oid = if is_table {
        u64::from(relid)
    } else {
        jpg4(87, index, 0, 0, &[])?[2]
    };
    let heap = jpg(104, heap_oid, 0, 0)?;
    if (eflags & EXEC_FLAG_EXPLAIN_ONLY) == 0 {
        jpg_in(
            149,
            if is_table { heap } else { index },
            u64::from(is_table),
            0,
            &[snap],
        )?;
    }
    let mut cps = 0u64;
    let ncp = list_len(custom_plans)?;
    for i in 0..ncp {
        let child = list_nth(custom_plans, i)?;
        let ps = jpg_in(100, child, estate, 0, &[eflags as i64 as u64])?;
        cps = list_append(cps, ps)?;
    }
    jpg(94, node, cps, 1)?;

    // SAFETY: `CSiftAggScanStats` is a C POD struct zero-initialized here.
    let stats: CSiftAggScanStats = unsafe { core::mem::zeroed() };
    let (raw, own_slot) = pg_own_box(
        qcx,
        PushState {
            own_slot: ptr::null_mut(),
            spec,
            key,
            resno,
            elemtype,
            scope_key,
            ops,
            heap,
            index,
            gcx: 0,
            group: 0,
            order: 0,
            stats,
            nvalues: 0,
            ran: false,
            semi,
        },
    )?;
    // SAFETY: `raw` is freshly created by `pg_own_box`.
    unsafe { (*raw).own_slot = own_slot };
    jpg(94, node, u64_pm(raw), 2)?;
    Ok(())
}

fn small_side(
    node: u64,
    st: &PushState,
    mt: &mut CMemTracker,
    budget: u64,
) -> Result<(u64, i32, u64), SiftError> {
    let cps = jpg4(94, node, 0, 0, &[])?[1];
    let child = list_nth(cps, 0)?;
    let mut coll = PushKeyCollector::new(budget);
    jpg(151, 0, 0, 8)?;
    loop {
        let s = jpg4(506, child, 0, 0, &[])?;
        jpg(154, 0, 0, 0)?;
        if s[1] != 0 {
            break;
        }
        let g = jpg4(506, s[0], st.resno as u64, 2, &[])?;
        if g[1] == 0 {
            let k = jpg(129, u64::from(st.elemtype), g[0], 3)? as i64;
            if !coll.insert(k) {
                return Err(SiftError::Limit {
                    msg: "the join keys of the small side of a push exceed half of hash memory"
                        .into(),
                    detail: String::new(),
                    hint: "Raise work_mem or hash_mem_multiplier.".into(),
                });
            }
        }
    }
    let (vals, used) = coll.finish();
    let n = vals.len() as i32;
    let v = if n > 0 {
        let bytes = (n as usize) * size_of::<i64>();
        let dst = jpg_in(144, u64_pm(mt), u64_pm(mt.root_cx), 4, &[bytes as u64])?;
        // SAFETY: `dst` has `n` writable `i64` elements from `sift_mem_alloc`.
        unsafe {
            ptr::copy_nonoverlapping(vals.as_ptr(), p_u64::<i64>(dst), n as usize);
        }
        dst
    } else {
        0
    };
    Ok((v, n, used))
}

fn push_scan(
    node: u64,
    st: &mut PushState,
    estate: u64,
    mt: &mut CMemTracker,
    v: u64,
    n: i32,
    array: bool,
) -> Result<(), SiftError> {
    let fvar = jpg(15, st.key, 0, 6)?;
    let fv = pg_var_info(fvar)?;
    // SAFETY: `CSiftScopeWeights` is a C POD struct zero-initialized before setting fields.
    let mut weights: CSiftScopeWeights = unsafe { core::mem::zeroed() };
    weights.col = CSiftAggCol {
        attno: i32::from(fv.1),
        typid: fv.2,
        // SAFETY: remaining `CSiftAggCol` fields are zero-initialized.
        ..unsafe { core::mem::zeroed() }
    };
    weights.sorted = pc_u64::<i64>(v);
    weights.nsorted = n.max(0) as u32;
    weights.byval = true;

    // SAFETY: `st.spec` is a valid `CSiftAggSpec*`.
    let mut spec: CSiftAggSpec = unsafe { *pc_u64::<CSiftAggSpec>(st.spec) };
    if array {
        let q = pg_copy_object(st.key)?;
        let n_us = n.max(0) as usize;
        let mut datums: Vec<u64> = Vec::with_capacity(n_us);
        for i in 0..n_us {
            // SAFETY: `v` points to `n_us` valid `i64` elements.
            let val = unsafe { *pc_u64::<i64>(v).add(i) };
            datums.push(jpg(129, u64::from(st.elemtype), val as u64, 4)?);
        }
        let ty = jpg4(503, u64::from(st.elemtype), 0, 0, &[])?;
        let ids = jpg_in(
            103,
            u64_pm(datums.as_mut_ptr()),
            n as u64,
            1,
            &[u64::from(st.elemtype), ty[0], ty[1], ty[2]],
        )?;
        let arr_ty = jpg4(503, u64::from(st.elemtype), 0, 4, &[])?[0];
        let cnode = jpg_in(14, arr_ty, 0, 1, &[(-1i32) as i64 as u64, ids, 0, 0])?;
        jpg(110, q, cnode, 1)?;
        let iql = list_append(list_copy(u64_pm(spec.indexqual))?, q)?;
        spec.indexqual = p_u64(iql);
    } else {
        spec.scope_weights = (&raw const weights).cast();
    }
    jpg(151, u64_pm(mt), 0, 7)?;
    let ecxt = jpg4(82, node, 0, 0, &[])?[3];
    let snap = jpg4(86, estate, 0, 0, &[])?[1];
    if spec.is_table {
        jpg_in(
            507,
            st.ops,
            3,
            8,
            &[
                u64_pm(&raw mut spec),
                st.heap,
                ecxt,
                st.group,
                snap,
                u64_pm(&raw mut st.stats),
            ],
        )?;
    } else {
        jpg_in(
            507,
            st.ops,
            4,
            8,
            &[
                u64_pm(&raw mut spec),
                node,
                ecxt,
                st.index,
                st.group,
                st.heap,
                snap,
                u64_pm(&raw mut st.stats),
            ],
        )?;
    }
    Ok(())
}

fn push_run(node: u64, st: &mut PushState, estate: u64) -> Result<(), SiftError> {
    let e86 = jpg4(86, estate, 0, 0, &[])?;
    let qcx = e86[0];
    let snap = e86[1];
    let old = jpg(103, qcx, 0, 2)?;
    let slot = jpg4(94, node, 0, 0, &[])?[0];
    let desc = jpg4(506, slot, 0, 3, &[])?[2];
    let budgets = jpg4(128, 0, 0, 0, &[])?;
    let budget = budgets[0] / 2;
    let work_budget = budgets[1];

    st.gcx = jpg_in(103, qcx, u64_p(c"sift agg push groups".as_ptr()), 3, &[1])?;
    st.ran = true;

    // SAFETY: `st.spec` is valid.
    let (route_ptr, is_unnest) = unsafe {
        let sp = &*pc_u64::<CSiftAggSpec>(st.spec);
        let unnest = !sp.ext.is_null() && (*sp.ext).unnest;
        (sp.route.cast::<CSiftAggScopeRoute>(), unnest)
    };
    if !route_ptr.is_null() && st.scope_key != 0 {
        // SAFETY: `route_ptr` is a valid `CSiftAggScopeRoute*`.
        let (has_keys, summary_oid, ord) = unsafe {
            let r = &*route_ptr;
            (!r.keys.is_null(), r.summary_oid, r.ord)
        };
        if has_keys {
            let ecxt = jpg4(82, node, 0, 0, &[])?[3];
            let router = jpg_in(
                144,
                st.ops,
                st.index,
                0,
                &[
                    u64::from(summary_oid),
                    ord as i64 as u64,
                    st.scope_key,
                    ecxt,
                    snap,
                    st.gcx,
                ],
            )?;
            // SAFETY: `route_ptr` is mutable and live for the statement.
            unsafe {
                (*route_ptr).router = pc_u64(router);
            }
            if router != 0 {
                // SAFETY: `kept` and `total` fields of `route_ptr` are writable `i64`.
                let (kept_p, total_p) = unsafe {
                    (
                        u64_pm(&raw mut (*route_ptr).kept),
                        u64_pm(&raw mut (*route_ptr).total),
                    )
                };
                jpg_in(507, st.ops, 2, 8, &[router, kept_p, total_p])?;
            }
        }
    }

    let keys_cx = jpg_in(103, qcx, u64_p(c"sift agg push keys".as_ptr()), 3, &[1])?;
    // SAFETY: `CMemTracker` is initialized by `sift_mem_init_sub`.
    let mut mt: CMemTracker = unsafe { core::mem::zeroed() };
    // SAFETY: `keys_cx` is a valid newly created `MemoryContext`.
    unsafe {
        sift_mem_init_sub(
            &raw mut mt,
            c"agg_lookup".as_ptr(),
            p_u64(keys_cx),
            true,
            budget as usize,
        );
    }

    let res = (|| -> Result<(), SiftError> {
        let (v, n, used_keys) = small_side(node, st, &mut mt, budget)?;
        // SAFETY: `mt` is initialized.
        let mt_used = unsafe { sift_mem_used(&raw mut mt) } as u64;
        let (use_array, chunk) =
            push_scan_chunk_plan(n, budget, mt_used.max(used_keys), work_budget, is_unnest);
        st.nvalues = n;
        st.group = jpg_in(141, st.spec, st.gcx, 0, &[1, desc, budget])?;
        let chunk_cx = jpg_in(
            103,
            u64_pm(mt.root_cx),
            u64_p(c"sift agg push chunk".as_ptr()),
            3,
            &[1],
        )?;
        jpg(103, chunk_cx, 0, 2)?;
        if !use_array {
            push_scan(node, st, estate, &mut mt, v, n, false)?;
        } else {
            let mut from = 0i32;
            while from < n {
                jpg(154, 0, 0, 0)?;
                mcxt_reset(chunk_cx)?;
                let take = chunk.min(n - from);
                let slice_ptr = v + (from as u64) * (size_of::<i64>() as u64);
                push_scan(node, st, estate, &mut mt, slice_ptr, take, true)?;
                from += chunk;
            }
        }
        Ok(())
    })();

    let _ = jpg(103, qcx, 0, 2);
    // SAFETY: `mt` was initialized by `sift_mem_init_sub`; `CurrentMemoryContext` is no longer inside `mt.root_cx`.
    unsafe { sift_mem_end(&raw mut mt) };
    if res.is_ok() {
        jpg(148, st.group, 0, 2)?;
    }
    let _ = jpg(103, old, 0, 2);
    res
}

pub(crate) fn cb_push_group_next(ctx: *mut c_void, slot: u64) -> Result<u64, SiftError> {
    // SAFETY: `ctx` is a valid `*mut PushState`.
    let st = unsafe { &*ctx.cast::<PushState>() };
    let s3 = jpg4(506, slot, 0, 3, &[])?;
    jpg_in(141, st.group, s3[0], 1, &[s3[1]])
}

fn push_next(node: u64) -> Result<u64, SiftError> {
    let st_ptr = push_state_ptr(node)?;
    // SAFETY: `st_ptr` is a live boxed `PushState` owned by `es_query_cxt`.
    let st = unsafe { &mut *st_ptr };
    let slot = jpg4(94, node, 0, 0, &[])?[0];
    let ps82 = jpg4(82, node, 0, 0, &[])?;
    let estate = ps82[2];
    let ecxt = ps82[3];
    if !st.ran {
        push_run(node, st, estate)?;
    }
    // SAFETY: `st.spec` is a valid `CSiftAggSpec*`.
    let nord = unsafe { (*pc_u64::<CSiftAggSpec>(st.spec)).nord };
    if nord > 0 && st.order == 0 {
        st.order = jpg_in(141, st.gcx, st.spec, 2, &[slot, u64_pm(st)])?;
    }
    jpg(107, slot, 0, 1)?;
    let per_tup = jpg(101, ecxt, 0, 2)?;
    jpg(103, per_tup, 0, 2)?;
    let has_row = if st.order != 0 {
        jpg(141, st.order, slot, 3)? != 0
    } else {
        cb_push_group_next((st as *mut PushState).cast(), slot)? != 0
    };
    if !has_row {
        return Ok(0);
    }
    jpg(102, slot, 0, 1)
}

fn push_release(st: &mut PushState) -> Result<(), SiftError> {
    if st.order != 0 {
        jpg(148, st.order, 0, 4)?;
        st.order = 0;
    }
    if st.group != 0 {
        jpg(148, st.group, 0, 3)?;
        st.group = 0;
    }
    if st.gcx != 0 {
        mcxt_delete(st.gcx)?;
        st.gcx = 0;
    }
    // SAFETY: `st.spec` is valid.
    unsafe {
        let sp = &*pc_u64::<CSiftAggSpec>(st.spec);
        if !sp.route.is_null() {
            (*sp.route.cast::<CSiftAggScopeRoute>()).router = ptr::null();
        }
    }
    Ok(())
}

fn push_end(node: u64) -> Result<(), SiftError> {
    let raw = jpg4(94, node, 0, 0, &[])?[2];
    if raw == 0 {
        return Ok(());
    }
    let own_slot = {
        // SAFETY: `raw` is a live boxed `PushState` owned by `es_query_cxt`.
        let st = unsafe { &mut *p_u64::<PushState>(raw) };
        push_release(st)?;
        let cps = jpg4(94, node, 0, 0, &[])?[1];
        let ncp = list_len(cps)?;
        for i in 0..ncp {
            jpg(106, list_nth(cps, i)?, 0, 0)?;
        }
        if st.heap != 0 {
            jpg(108, st.heap, 1, 0)?;
            st.heap = 0;
        }
        if st.index != 0 {
            jpg(108, st.index, 1, 1)?;
            st.index = 0;
        }
        st.own_slot
    };
    jpg(94, node, 0, 2)?;
    pg_drop_owned_slot(own_slot)
}

fn push_rescan(node: u64) -> Result<(), SiftError> {
    let st_ptr = push_state_ptr(node)?;
    // SAFETY: `st_ptr` is a live boxed `PushState` owned by `es_query_cxt`.
    let st = unsafe { &mut *st_ptr };
    push_release(st)?;
    jpg(148, st.spec, 0, 6)?;
    st.ran = false;
    st.nvalues = 0;
    // SAFETY: `CSiftAggScanStats` is POD.
    st.stats = unsafe { core::mem::zeroed() };
    jpg(148, node, 0, 8)?;
    Ok(())
}

fn explain_text(es: u64, k: &CStr, v: &CStr) -> Result<(), SiftError> {
    jpg_in(109, es, u64_p(k.as_ptr()), 0, &[u64_p(v.as_ptr())])?;
    Ok(())
}

fn explain_int(es: u64, k: &CStr, val: i64) -> Result<(), SiftError> {
    jpg_in(109, es, u64_p(k.as_ptr()), 2, &[0, val as u64])?;
    Ok(())
}

fn push_explain(node: u64, es: u64) -> Result<(), SiftError> {
    let st_ptr = push_state_ptr(node)?;
    // SAFETY: `st_ptr` is a live boxed `PushState` owned by `es_query_cxt`.
    let st = unsafe { &*st_ptr };
    // SAFETY: `st.spec` is valid.
    let (is_table, relid, route_ptr) = unsafe {
        let sp = &*pc_u64::<CSiftAggSpec>(st.spec);
        (sp.is_table, sp.relid, sp.route as usize as u64)
    };
    let src_oid = jpg4(87, if is_table { st.heap } else { st.index }, 0, 0, &[])?[0];
    jpg_in(151, es, src_oid, 0, &[u64::from(is_table)])?;
    explain_text(es, c"Join Key Filter", c"Pushed into source scan")?;
    let cps = jpg4(94, node, 0, 0, &[])?[1];
    let mode = u64::from(if st.semi {
        SAGG_J_SEMI_EQUI
    } else {
        SAGG_J_INNER_EQUI
    });
    jpg_in(151, cps, mode, 2, &[es])?;
    if st.ran {
        explain_int(es, c"Join Key Values Pushed", i64::from(st.nvalues))?;
        explain_int(es, c"Join Key Filters", 1)?;
    }
    jpg_in(151, st.spec, st.order, 3, &[es])?;
    explain_lookup_reads(cps, es)?;
    jpg_in(151, route_ptr, u64::from(relid), 4, &[es])?;
    if jpg(104, es, 0, 3)? != 0 && st.ran {
        // SAFETY: `CSiftAggExplainStats` is a C POD struct zero-initialized here.
        let mut ex: CSiftAggExplainStats = unsafe { core::mem::zeroed() };
        // SAFETY: `st.stats` and `ex` are valid.
        unsafe { sift_agg_explain_scan_stats(&raw const st.stats, &raw mut ex) };
        jpg(151, es, u64_p(&raw const ex), 5)?;
    }
    Ok(())
}

pub(crate) fn push_cscan_exec(
    op: u32,
    node: u64,
    a: u64,
    b: u64,
    flags: c_int,
) -> Result<u64, SiftError> {
    match op {
        1 => {
            push_begin(node, a, flags)?;
            Ok(0)
        }
        2 => push_next(node),
        3 => {
            push_end(node)?;
            Ok(0)
        }
        4 => {
            push_rescan(node)?;
            Ok(0)
        }
        5 => {
            push_explain(node, b)?;
            Ok(0)
        }
        _ => Ok(0),
    }
}
