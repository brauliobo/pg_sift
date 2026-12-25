//! Window planner hooks & CustomScan executor (`sift_agg_window_upper_paths`,
//! `sift_rs_pwt_win_*`) (replaces `src/host_pg/agg_exec_win_node.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg1_exec_ffi::{INT4OID, INT8OID};
use crate::flip5_agg_exec::win_whole::{sift_agg_window_whole_cost, sift_agg_window_whole_fits};
use crate::guard::run_ffi;
use crate::r3_aex_ffi::unnest_leaf_ffi::{
    CSiftAggWindowSpec, sift_rs_win_encode_frame_bits, sift_rs_win_finish_total_cost,
};
use crate::r3_aex_ffi::win_partsort::sift_win_ps_type_ok;
use crate::r3_aex_ffi::win_plan_ffi::sift_agg_winx_order_free;
use crate::r3_aex_ffi::window_abi::{
    CSiftWinFrame, SWIN_MODE_DISTINCT_FIRST, SWIN_MODE_DISTINCT_LAST, SWIN_MODE_WINDOW,
};
use crate::r3_agv_ffi::misc::sift_agg_forced;
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_vec_type;

use super::abi::{
    AGG_REFUSE_WINDOW_FIRST, CSiftAggInCol, CSiftAggRelSource, CSiftAggSplitQuals,
    CSiftWinFrameSpec, PG_CMD_SELECT, PG_TC_CMP_PROC, PG_TC_EQ_OPR, PG_TC_GT_OPR, PG_TC_LT_OPR,
    PG_UPPERREL_DISTINCT, PG_UPPERREL_WINDOW, PWT_TAG_CONST, PWT_TAG_PARAM, PWT_TAG_VAR,
    PWT_TAG_WINDOWFUNC,
};
use super::pg_leaves::{
    agg_enabled, c_try, copyObjectImpl, cpu_operator_cost, cpu_tuple_cost, cstr_from_ptr,
    estimate_num_groups, fast, get_equality_op_for_ordering_op, get_opname,
    get_sortgroupclause_expr, getBaseType, lappend, lappend_int, list_concat, list_concat_copy,
    list_copy, list_copy_head, list_copy_tail, list_len, list_nth_i32, list_nth_ptr,
    make_pathkeys_for_sortclauses, makeConst, mcxt_cur, methods_ptr, node_fields, node_tag,
    palloc0, pg_op, pwt_pg_entry, sift_agg_add_path, sift_agg_arm_refused_by, sift_agg_base_rel_ok,
    sift_agg_col_order_ok, sift_agg_plan_scan, sift_agg_rel_sorted_by, sift_agg_rel_sources_alloc,
    sift_agg_scan_tlist, sift_agg_source_scan_price, sift_agg_source_usable, sift_agg_split_quals,
    sift_agg_stage_target, sift_agg_win_compatible_order, sift_agg_win_frame,
    sift_agg_win_rolling_frame, sift_collation_deterministic, u64_p, work_mem,
};
use super::win_func::sift_agg_win_order_free;
use super::win_regroup_run::sift_win_regroup_fits;
use super::winx_glue::sift_agg_winx_filters;

use super::win_plan_node::*;

/* ---- Planner ---- */

struct WinPlan {
    root: *mut c_void,
    rel: *mut c_void,
    out: *mut c_void,
    src: *const CSiftAggRelSource,
    part: *mut c_void,
    ord: *mut c_void,
    funcs: *mut c_void,
    scan_tlist: *mut c_void,
    quals: *mut c_void,
    bound: *mut c_void,
    frames: *mut c_void,
    mode: i32,
    topk_func: i32,
    range: i32,
    has_frame: bool,
    frame: CSiftWinFrame,
    part_mode: i32,
    ord_flags: *mut c_void,
}

impl WinPlan {
    fn new(
        root: *mut c_void,
        rel: *mut c_void,
        out: *mut c_void,
        src: *const CSiftAggRelSource,
        mode: i32,
        part_mode: i32,
    ) -> Self {
        Self {
            root,
            rel,
            out,
            src,
            part: ptr::null_mut(),
            ord: ptr::null_mut(),
            funcs: ptr::null_mut(),
            scan_tlist: ptr::null_mut(),
            quals: ptr::null_mut(),
            bound: ptr::null_mut(),
            frames: ptr::null_mut(),
            mode,
            topk_func: -1,
            range: 0,
            has_frame: false,
            frame: CSiftWinFrame {
                mode: 0,
                start_kind: 0,
                end_kind: 0,
                exclude: 0,
                start_off: 0,
                end_off: 0,
            },
            part_mode,
            ord_flags: ptr::null_mut(),
        }
    }
}

unsafe fn clause_var(
    root: *mut c_void,
    sgc: *mut c_void,
    relid: u32,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: reads `root->parse->targetList` and fetches SortGroupClause expr.
    unsafe {
        let rtf = node_fields(19, root)?;
        let qf = node_fields(20, u64_p(rtf[0]))?;
        let e = c_try(|| get_sortgroupclause_expr(sgc, u64_p(qf[2])))?;
        if node_tag(e) != PWT_TAG_VAR {
            return Ok(ptr::null_mut());
        }
        let vf = node_fields(0, e)?;
        Ok(if (vf[0] as u32) == relid && vf[2] == 0 {
            e
        } else {
            ptr::null_mut()
        })
    }
}

unsafe fn sort_is(sgc: *const c_void, reverse: bool) -> Result<bool, SiftError> {
    let sf = node_fields(12, sgc)?;
    let sortop = sf[0] as u32;
    let nf = sf[1] != 0;
    let mut desc = false;
    // SAFETY: `get_equality_op_for_ordering_op` runs under `c_try`.
    let eq = unsafe { c_try(|| get_equality_op_for_ordering_op(sortop, &raw mut desc)) }?;
    Ok(eq != 0 && desc == reverse && nf == reverse)
}

unsafe fn vars_of(
    p: &WinPlan,
    clauses: *const c_void,
    reverse: bool,
    out: &mut *mut c_void,
) -> Result<bool, SiftError> {
    let rf = node_fields(17, p.rel)?;
    let relid = rf[0] as u32;
    let n = list_len(clauses);
    // SAFETY: validates each clause is a plain Var in expected sort order.
    unsafe {
        for i in 0..n {
            let sgc = list_nth_ptr(clauses, i);
            let v = clause_var(p.root, sgc, relid)?;
            if v.is_null() || !sort_is(sgc, reverse)? {
                return Ok(false);
            }
            let vf = node_fields(0, v)?;
            if !c_try(|| sift_agg_col_order_ok(vf[3] as u32, vf[5] as u32, true))? {
                return Ok(false);
            }
            *out = c_try(|| lappend(*out, v))?;
        }
    }
    Ok(true)
}

unsafe fn streamed_pathkeys(
    root: *mut c_void,
    wc: *const c_void,
    mode: i32,
) -> Result<*mut c_void, SiftError> {
    if mode == WIN_REGROUP {
        return Ok(ptr::null_mut());
    }
    let wcf = node_fields(11, wc)?;
    let pclause: *mut c_void = u64_p(wcf[1]);
    let oclause: *mut c_void = u64_p(wcf[2]);
    let np = list_len(pclause);
    // SAFETY: verifies ascending partition clauses and builds pathkeys.
    unsafe {
        for i in 0..np {
            if !sort_is(list_nth_ptr(pclause, i), false)? {
                return Ok(ptr::null_mut());
            }
        }
        let rtf = node_fields(19, root)?;
        let qf = node_fields(20, u64_p(rtf[0]))?;
        if list_len(u64_p(qf[5])) > 1 {
            let cat = c_try(|| list_concat_copy(pclause, oclause))?;
            return c_try(|| make_pathkeys_for_sortclauses(root, cat, u64_p(qf[2])));
        }
        Ok(u64_p(rtf[6]))
    }
}

unsafe fn int_vars(vars: *const c_void) -> Result<bool, SiftError> {
    let n = list_len(vars);
    for i in 0..n {
        let v = list_nth_ptr(vars, i);
        let vf = node_fields(0, v)?;
        let mut c: CSiftAggInCol = unsafe { core::mem::zeroed() };
        // SAFETY: `sift_agg_vec_type` is pure Rust.
        if !unsafe { sift_agg_vec_type(vf[3] as u32, vf[4] as i64 as i32, (&raw mut c).cast()) }
            || !is_key_type(&c)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

unsafe fn count_node(n: *const c_void, plan_val: &mut i64) -> Result<bool, SiftError> {
    *plan_val = 1;
    let tag = node_tag(n);
    if tag == PWT_TAG_PARAM {
        let pf = node_fields(2, n)?;
        let pt = pf[2] as u32;
        return Ok(pf[0] == 0 && (pt == INT4OID || pt == INT8OID));
    }
    if tag != PWT_TAG_CONST {
        return Ok(false);
    }
    let cf = node_fields(1, n)?;
    let ct = cf[0] as u32;
    if cf[1] != 0 || (ct != INT4OID && ct != INT8OID) {
        return Ok(false);
    }
    *plan_val = if ct == INT4OID {
        i64::from(cf[2] as i32)
    } else {
        cf[2] as i64
    };
    Ok(true)
}

unsafe fn run_condition(p: &mut WinPlan) -> Result<bool, SiftError> {
    p.topk_func = -1;
    p.bound = ptr::null_mut();
    let nf = list_len(p.funcs);
    // SAFETY: inspects `wf->runCondition` across window functions.
    unsafe {
        for i in 0..nf {
            let wf = list_nth_ptr(p.funcs, i);
            let wff = node_fields(9, wf)?;
            let rcs: *mut c_void = u64_p(wff[6]);
            let nr = list_len(rcs);
            for j in 0..nr {
                let rc = list_nth_ptr(rcs, j);
                let rcf = node_fields(10, rc)?;
                let opno = rcf[0] as u32;
                let left = rcf[1] != 0;
                let arg: *mut c_void = u64_p(rcf[2]);
                let name_p = c_try(|| get_opname(opno))?;
                let name = cstr_from_ptr(name_p);
                let upper = !name_p.is_null() && name == if left { "<=" } else { ">=" };
                let strict = !name_p.is_null() && name == if left { "<" } else { ">" };
                let mut k = 0i64;
                if (p.topk_func >= 0 && p.topk_func != i)
                    || !(upper || strict)
                    || !count_node(arg, &mut k)?
                    || (node_tag(arg) == PWT_TAG_CONST && k < 1 + i64::from(strict))
                {
                    return Ok(false);
                }
                p.topk_func = i;
                let copied = c_try(|| copyObjectImpl(arg))?;
                let sconst = c_try(|| {
                    makeConst(
                        INT8OID,
                        -1,
                        0,
                        size_of::<i64>() as i32,
                        u64::from(strict),
                        false,
                        true,
                    )
                })?;
                p.bound = c_try(|| lappend(lappend(p.bound, copied), sconst))?;
            }
        }
    }
    Ok(true)
}

unsafe fn private_of(p: &WinPlan) -> Result<*mut c_void, SiftError> {
    // SAFETY: packs `WinPlan` fields into PG `List` matching `PRIV_*` layout.
    unsafe {
        let rf = node_fields(17, p.rel)?;
        let fbits = sift_rs_win_encode_frame_bits(
            p.has_frame,
            p.frame.mode,
            p.frame.start_kind,
            p.frame.end_kind,
            p.frame.exclude,
        );
        let mut ints: *mut c_void = ptr::null_mut();
        for v in [
            (*p.src).reloid as i32,
            rf[0] as i32,
            p.mode,
            p.topk_func,
            p.range,
            p.part_mode,
            i32::from((*p.src).is_table),
            fbits,
        ] {
            ints = c_try(|| lappend_int(ints, v))?;
        }
        let of_copy = c_try(|| list_copy(p.ord_flags))?;
        ints = c_try(|| list_concat(ints, of_copy))?;
        let flist = if p.has_frame {
            let c0 = c_try(|| {
                makeConst(
                    INT8OID,
                    -1,
                    0,
                    size_of::<i64>() as i32,
                    p.frame.start_off as u64,
                    false,
                    true,
                )
            })?;
            let c1 = c_try(|| {
                makeConst(
                    INT8OID,
                    -1,
                    0,
                    size_of::<i64>() as i32,
                    p.frame.end_off as u64,
                    false,
                    true,
                )
            })?;
            c_try(|| lappend(lappend(ptr::null_mut(), c0), c1))?
        } else {
            ptr::null_mut()
        };
        let mut priv_: *mut c_void = ptr::null_mut();
        for item in [
            ints,
            p.scan_tlist,
            p.part,
            p.ord,
            p.funcs,
            p.bound,
            flist,
            p.quals,
            p.frames,
        ] {
            priv_ = c_try(|| lappend(priv_, item))?;
        }
        Ok(priv_)
    }
}

unsafe fn vars_of_tlist(tlist: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut vars: *mut c_void = ptr::null_mut();
    let n = list_len(tlist);
    // SAFETY: extracts `Var` TargetEntry expressions.
    unsafe {
        for i in 0..n {
            let te = list_nth_ptr(tlist, i);
            let e: *mut c_void = u64_p(node_fields(8, te)?[0]);
            if node_tag(e) == PWT_TAG_VAR {
                vars = c_try(|| lappend(vars, e))?;
            }
        }
    }
    Ok(vars)
}

unsafe fn planned_keep(p: &WinPlan, spec: &CSiftAggWindowSpec) -> u64 {
    let len = list_len(p.bound);
    let mut i = 0;
    while i < len {
        if node_tag(list_nth_ptr(p.bound, i)) != PWT_TAG_CONST {
            return 0;
        }
        i += 2;
    }
    // SAFETY: `spec` is valid.
    unsafe { window_keep(spec) }
}

unsafe fn window_finish(
    p: &mut WinPlan,
    pathkeys: *mut c_void,
    rows: f64,
) -> Result<bool, SiftError> {
    // SAFETY: validates compiled spec, quals, sort order/regroup fit, prices, and adds path.
    unsafe {
        let rf = node_fields(17, p.rel)?;
        let relid = rf[0] as u32;
        let rel_rows = f64::from_bits(rf[5]);
        let bri: *mut c_void = u64_p(rf[7]);
        let nbri = list_len(bri);
        for i in 0..nbri {
            let ri = list_nth_ptr(bri, i);
            let rif = node_fields(13, ri)?;
            if rif[0] != 0 {
                return Ok(false);
            }
            p.quals = c_try(|| lappend(p.quals, u64_p(rif[1])))?;
        }
        let priv_ = private_of(p)?;
        let mut inp = (*p.src).input;
        let mut spec: CSiftAggWindowSpec = core::mem::zeroed();
        if !build_window_spec(priv_, &raw mut inp, ptr::null_mut(), &raw mut spec)? {
            return Ok(false);
        }
        let order_free = if !spec.winx.is_null() {
            sift_agg_winx_order_free(&raw const (*spec.winx).spec)
        } else {
            sift_agg_win_order_free(&raw const spec.win)
        };
        if spec.win.n_ord == 0 && (spec.win.n_part == 0 || !order_free) {
            return Ok(false);
        }
        let mut probe: CSiftAggSplitQuals = core::mem::zeroed();
        let cur_cx = mcxt_cur();
        if !c_try(|| {
            sift_agg_split_quals(
                cur_cx,
                p.root,
                p.quals,
                relid,
                ptr::null_mut(),
                &raw mut inp,
                &raw mut probe,
            )
        })? {
            return Ok(false);
        }
        if !spec.winx.is_null() {
            let nf = (*spec.winx).spec.nfilters.max(0) as usize;
            let fbuf = palloc0(nf.max(1) * 41616)?;
            if !sift_agg_winx_filters(cur_cx, p.funcs, relid, ptr::null_mut(), &raw mut inp, fbuf) {
                return Ok(false);
            }
        }
        let whole = p.part_mode == WIN_PARTSORT && spec.win.n_part == 0;
        if p.part_mode == WIN_PARTSORT {
            for c in 0..(inp.ncols as usize) {
                if !sift_win_ps_type_ok(inp.col[c].vtype) {
                    return Ok(false);
                }
            }
        }
        let mut atts = Vec::with_capacity((spec.win.n_part + spec.win.n_ord).max(0) as usize);
        for i in 0..(spec.win.n_part as usize) {
            atts.push(i32::from(inp.col[*spec.part_slot.add(i) as usize].attno));
        }
        if p.part_mode == WIN_EXACT {
            for i in 0..(spec.win.n_ord as usize) {
                atts.push(i32::from(inp.col[*spec.ord_slot.add(i) as usize].attno));
            }
        }
        if p.part_mode == WIN_REGROUP {
            let tlist_vars = vars_of_tlist(p.scan_tlist)?;
            let est_g = c_try(|| {
                estimate_num_groups(p.root, p.part, rel_rows, ptr::null_mut(), ptr::null_mut())
            })?;
            let keep = planned_keep(p, &spec);
            if !sift_win_regroup_fits(
                &raw const inp,
                tlist_vars,
                spec.win.n_part,
                rel_rows,
                est_g,
                keep,
                (work_mem as u64) * 1024 / 2,
            ) {
                return Ok(false);
            }
        } else if !atts.is_empty()
            && !c_try(|| {
                sift_agg_rel_sorted_by(
                    (*p.src).reloid,
                    (*p.src).is_table,
                    atts.as_ptr(),
                    atts.len() as i32,
                )
            })?
        {
            return Ok(false);
        }
        if whole
            && !sift_agg_window_whole_fits(
                (&raw const spec).cast(),
                (&raw const inp).cast(),
                rel_rows,
            )
        {
            return Ok(false);
        }
        let mut open = 0.0f64;
        let mut total = 0.0f64;
        c_try(|| {
            sift_agg_source_scan_price(p.root, p.rel, p.src, 0, &raw mut open, &raw mut total)
        })?;
        let whole_c = if whole {
            sift_agg_window_whole_cost((&raw const spec).cast(), rel_rows)
        } else {
            0.0
        };
        total = sift_rs_win_finish_total_cost(
            total,
            rows,
            rel_rows,
            spec.win.n_funcs,
            list_len(p.quals),
            p.part_mode,
            spec.win.n_ord,
            whole_c,
            cpu_tuple_cost,
            cpu_operator_cost,
        );
        let mth = methods_ptr(0);
        let fo = sift_agg_forced(open);
        let ft = sift_agg_forced(total);
        c_try(|| sift_agg_add_path(p.out, mth, fo, ft, rows, pathkeys, priv_, ptr::null_mut()))?;
        Ok(true)
    }
}

unsafe fn common_shape(root: *mut c_void) -> Result<bool, SiftError> {
    let rtf = node_fields(19, root)?;
    let qf = node_fields(20, u64_p(rtf[0]))?;
    let fl = qf[1];
    let en = agg_enabled();
    Ok(en && qf[0] == PG_CMD_SELECT && (fl & (1 | 16 | 32 | 4 | 128 | 256)) == 0)
}

unsafe fn find_wc(wcs: *const c_void, winref: u32) -> Result<*mut c_void, SiftError> {
    let n = list_len(wcs);
    for i in 0..n {
        let wc = list_nth_ptr(wcs, i);
        if (node_fields(11, wc)?[0] as u32) == winref {
            return Ok(wc);
        }
    }
    Ok(ptr::null_mut())
}

unsafe fn collect_funcs(p: &mut WinPlan, wcs: *const c_void) -> Result<bool, SiftError> {
    let of = node_fields(18, p.out)?;
    let rf = node_fields(17, p.rel)?;
    let wf_tag = fast(10, 1, 1, 0) as i32;
    // SAFETY: collects WindowFuncs and rolling frame specs from scan target list.
    unsafe {
        p.scan_tlist = c_try(|| sift_agg_scan_tlist(u64_p(of[1]), rf[0] as u32, wf_tag))?;
        let n = list_len(p.scan_tlist);
        let nwcs = list_len(wcs);
        for i in 0..n {
            let te = list_nth_ptr(p.scan_tlist, i);
            let expr: *mut c_void = u64_p(node_fields(8, te)?[0]);
            if node_tag(expr) == PWT_TAG_WINDOWFUNC {
                let wff = node_fields(9, expr)?;
                let wc = find_wc(wcs, wff[2] as u32)?;
                if wc.is_null() {
                    return Ok(false);
                }
                if nwcs > 1 {
                    let mut fr = CSiftWinFrameSpec::default();
                    if !c_try(|| sift_agg_win_rolling_frame(wc, &raw mut fr))? {
                        return Ok(false);
                    }
                    p.frames = c_try(|| {
                        lappend_int(
                            lappend_int(
                                lappend_int(
                                    lappend_int(p.frames, i32::from(fr.range)),
                                    i32::from(fr.rows_frame),
                                ),
                                fr.frame_start,
                            ),
                            fr.frame_end,
                        )
                    })?;
                }
                p.funcs = c_try(|| lappend(p.funcs, expr))?;
            } else if (node_fields(0, expr)?[1] as i64 as i16) <= 0 {
                return Ok(false);
            }
        }
    }
    Ok(!p.funcs.is_null())
}

unsafe fn vars_any(
    p: &WinPlan,
    clauses: *const c_void,
    vars: &mut *mut c_void,
    mut flags: Option<&mut *mut c_void>,
    exact_coll: bool,
) -> Result<bool, SiftError> {
    let rf = node_fields(17, p.rel)?;
    let relid = rf[0] as u32;
    let n = list_len(clauses);
    // SAFETY: validates partition/order SortGroupClauses of any direction.
    unsafe {
        for i in 0..n {
            let sgc = list_nth_ptr(clauses, i);
            let v = clause_var(p.root, sgc, relid)?;
            if v.is_null() {
                return Ok(false);
            }
            let sf = node_fields(12, sgc)?;
            let sortop = sf[0] as u32;
            let nf = sf[1] != 0;
            let mut desc = false;
            if c_try(|| get_equality_op_for_ordering_op(sortop, &raw mut desc))? == 0 {
                return Ok(false);
            }
            let vf = node_fields(0, v)?;
            let vtype = vf[3] as u32;
            let vcoll = vf[5] as u32;
            if exact_coll {
                if !c_try(|| sift_agg_col_order_ok(vtype, vcoll, true))? {
                    return Ok(false);
                }
            } else if vcoll != 0 && !c_try(|| sift_collation_deterministic(vcoll))? {
                return Ok(false);
            }
            if let Some(fl) = flags.as_deref_mut() {
                let bt = c_try(|| getBaseType(vtype))?;
                let tc = pg_op(
                    4,
                    &[
                        u64::from(bt),
                        (PG_TC_CMP_PROC | PG_TC_EQ_OPR | PG_TC_LT_OPR | PG_TC_GT_OPR) as u64,
                        0,
                        0,
                        0,
                    ],
                )?;
                let cmp_p = tc[0] as u32;
                let eq_o = tc[1] as u32;
                let lt_o = tc[2] as u32;
                let gt_o = tc[3] as u32;
                if cmp_p == 0
                    || eq_o == 0
                    || lt_o == 0
                    || gt_o == 0
                    || sortop != if desc { gt_o } else { lt_o }
                {
                    return Ok(false);
                }
                let bit = i32::from(desc) | (i32::from(nf) << 1);
                *fl = c_try(|| lappend_int(*fl, bit))?;
            }
            *vars = c_try(|| lappend(*vars, v))?;
        }
    }
    Ok(true)
}

unsafe fn window_try(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    src: *const CSiftAggRelSource,
    wcs: *const c_void,
    wc: *const c_void,
    mode: i32,
) -> Result<bool, SiftError> {
    let mut p = WinPlan::new(
        root,
        input_rel,
        output_rel,
        src,
        SWIN_MODE_WINDOW as i32,
        mode,
    );
    let wcf = node_fields(11, wc)?;
    let pclause: *const c_void = u64_p(wcf[1]);
    let oclause: *const c_void = u64_p(wcf[2]);
    // SAFETY: validates frame, clauses, functions, run conditions, and finishes path.
    unsafe {
        if list_len(wcs) == 1
            && !c_try(|| {
                sift_agg_win_frame(wc, &raw mut p.range, &raw mut p.has_frame, &raw mut p.frame)
            })?
        {
            return Ok(false);
        }
        if mode == WIN_EXACT {
            let mut pv = ptr::null_mut();
            let mut ov = ptr::null_mut();
            if !vars_of(&p, pclause, false, &mut pv)?
                || !vars_of(&p, oclause, false, &mut ov)?
                || !int_vars(pv)?
                || !int_vars(ov)?
            {
                return Ok(false);
            }
            p.part = pv;
            p.ord = ov;
        } else {
            if pclause.is_null() && mode == WIN_REGROUP {
                return Ok(false);
            }
            let mut pv = ptr::null_mut();
            let mut ov = ptr::null_mut();
            let mut of = ptr::null_mut();
            if !vars_any(&p, pclause, &mut pv, None, mode == WIN_PARTSORT)?
                || !vars_any(&p, oclause, &mut ov, Some(&mut of), false)?
            {
                return Ok(false);
            }
            p.part = pv;
            p.ord = ov;
            p.ord_flags = of;
        }
        if !collect_funcs(&mut p, wcs)? || !run_condition(&mut p)? {
            return Ok(false);
        }
        let pk = streamed_pathkeys(root, wc, mode)?;
        let rows = f64::from_bits(node_fields(17, input_rel)?[5]);
        window_finish(&mut p, pk, rows)
    }
}

unsafe fn cut_asked(output_rel: *const c_void) -> Result<bool, SiftError> {
    let exprs: *const c_void = u64_p(node_fields(18, output_rel)?[1]);
    let n = list_len(exprs);
    for i in 0..n {
        let e = list_nth_ptr(exprs, i);
        if node_tag(e) == PWT_TAG_WINDOWFUNC && node_fields(9, e)?[6] != 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

unsafe fn try_rel_sources<F>(
    root: *mut c_void,
    input_rel: *mut c_void,
    mut try_mode: F,
) -> Result<(), SiftError>
where
    F: FnMut(*const CSiftAggRelSource, i32) -> Result<bool, SiftError>,
{
    // SAFETY: iterates usable relation sources and tries exact -> regroup modes.
    unsafe {
        let mut nsrc = 0i32;
        let srcs = c_try(|| sift_agg_rel_sources_alloc(root, input_rel, &raw mut nsrc))?;
        for i in 0..(nsrc as usize) {
            let s = srcs.add(i);
            if !c_try(|| sift_agg_source_usable(s))? {
                continue;
            }
            for mode in WIN_EXACT..=WIN_REGROUP {
                if try_mode(s, mode)? {
                    break;
                }
            }
        }
    }
    Ok(())
}

unsafe fn window_path(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
) -> Result<(), SiftError> {
    let rtf = node_fields(19, root)?;
    let qf = node_fields(20, u64_p(rtf[0]))?;
    let wcs: *const c_void = u64_p(qf[5]);
    if (qf[1] & 2) == 0 || (qf[1] & 64) != 0 || wcs.is_null() {
        return Ok(());
    }
    let out_exprs: *const c_void = u64_p(node_fields(18, output_rel)?[1]);
    let mut best_wc: *const c_void = ptr::null();
    // SAFETY: checks window order compatibility and tries modes per source.
    unsafe {
        if !c_try(|| sift_agg_win_compatible_order(wcs, out_exprs, &raw mut best_wc))? {
            if cut_asked(output_rel)? {
                c_try(|| {
                    sift_agg_arm_refused_by(
                        c"window".as_ptr(),
                        AGG_REFUSE_WINDOW_FIRST as u32,
                        c"the sub-select has another window function".as_ptr(),
                    );
                })?;
            }
            return Ok(());
        }
        try_rel_sources(root, input_rel, |s, mode| {
            window_try(root, input_rel, output_rel, s, wcs, best_wc, mode)
        })?;
    }
    Ok(())
}

unsafe fn distinct_try(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    src: *const CSiftAggRelSource,
    keys: *const c_void,
    rest: *const c_void,
    mode: i32,
) -> Result<bool, SiftError> {
    let sorted = mode != WIN_REGROUP;
    let mut p = WinPlan::new(
        root,
        input_rel,
        output_rel,
        src,
        SWIN_MODE_DISTINCT_FIRST as i32,
        mode,
    );
    // SAFETY: builds DISTINCT ON window plan and finishes path.
    unsafe {
        if mode == WIN_EXACT {
            let mut pv = ptr::null_mut();
            let mut ov = ptr::null_mut();
            if !vars_of(&p, keys, false, &mut pv)? {
                return Ok(false);
            }
            if !vars_of(&p, rest, false, &mut ov)? {
                ov = ptr::null_mut();
                p.mode = SWIN_MODE_DISTINCT_LAST as i32;
                if !vars_of(&p, rest, true, &mut ov)? {
                    return Ok(false);
                }
            }
            p.part = pv;
            p.ord = ov;
        } else {
            let mut pv = ptr::null_mut();
            let mut ov = ptr::null_mut();
            let mut of = ptr::null_mut();
            let pok = if sorted {
                vars_of(&p, keys, false, &mut pv)?
            } else {
                vars_any(&p, keys, &mut pv, None, false)?
            };
            if !pok || !vars_any(&p, rest, &mut ov, Some(&mut of), false)? {
                return Ok(false);
            }
            p.part = pv;
            p.ord = ov;
            p.ord_flags = of;
        }
        let of = node_fields(18, output_rel)?;
        let rf = node_fields(17, input_rel)?;
        let inv_tag = fast(10, 0, 1, 0) as i32;
        p.scan_tlist = c_try(|| sift_agg_scan_tlist(u64_p(of[1]), rf[0] as u32, inv_tag))?;
        let n = list_len(p.scan_tlist);
        for i in 0..n {
            let te = list_nth_ptr(p.scan_tlist, i);
            let expr: *mut c_void = u64_p(node_fields(8, te)?[0]);
            if (node_fields(0, expr)?[1] as i64 as i16) <= 0 {
                return Ok(false);
            }
        }
        let rtf = node_fields(19, root)?;
        let pk = if sorted {
            if rtf[5] != 0 {
                u64_p(rtf[5])
            } else {
                u64_p(rtf[7])
            }
        } else {
            ptr::null_mut()
        };
        let rows = c_try(|| {
            estimate_num_groups(
                root,
                p.part,
                f64::from_bits(rf[5]),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })?;
        window_finish(&mut p, pk, rows)
    }
}

unsafe fn distinct_path(
    root: *mut c_void,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
) -> Result<(), SiftError> {
    let rtf = node_fields(19, root)?;
    let qf = node_fields(20, u64_p(rtf[0]))?;
    let dc: *const c_void = u64_p(qf[4]);
    let sc: *const c_void = u64_p(qf[3]);
    let nd = list_len(dc);
    if (qf[1] & 8) == 0 || (qf[1] & 2) != 0 || (!sc.is_null() && list_len(sc) < nd) {
        return Ok(());
    }
    // SAFETY: splits sortClause into distinct keys + trailing order keys and tries modes.
    unsafe {
        let keys = if sc.is_null() {
            dc
        } else {
            c_try(|| list_copy_head(sc, nd))?
        };
        let rest = c_try(|| list_copy_tail(sc, nd))?;
        try_rel_sources(root, input_rel, |s, mode| {
            distinct_try(root, input_rel, output_rel, s, keys, rest, mode)
        })?;
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_window_upper_paths(
    root: *mut c_void,
    stage: c_int,
    input_rel: *mut c_void,
    output_rel: *mut c_void,
    _extra: *mut c_void,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            if (stage != PG_UPPERREL_WINDOW && stage != PG_UPPERREL_DISTINCT)
                || !common_shape(root)?
                || !c_try(|| sift_agg_base_rel_ok(root, input_rel))?
            {
                return Ok(());
            }
            c_try(|| sift_agg_stage_target(root, stage, output_rel))?;
            if stage == PG_UPPERREL_WINDOW {
                window_path(root, input_rel, output_rel)
            } else {
                distinct_path(root, input_rel, output_rel)
            }
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_win_plan_path(
    root: *mut c_void,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    _clauses: *mut c_void,
    _custom_plans: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let priv_: *const c_void = u64_p(node_fields(16, best)?[5]);
            let quals = if list_len(priv_) > PRIV_QUALS {
                list_nth_ptr(priv_, PRIV_QUALS)
            } else {
                ptr::null_mut()
            };
            let oid = list_nth_i32(list_nth_ptr(priv_, 0), 0) as u32;
            let exprs = c_try(|| {
                lappend(
                    lappend(
                        lappend(ptr::null_mut(), list_nth_ptr(priv_, PRIV_BOUND)),
                        list_nth_ptr(priv_, PRIV_FUNCS),
                    ),
                    quals,
                )
            })?;
            let mth = methods_ptr(1);
            *out = c_try(|| sift_agg_plan_scan(root, best, tlist, mth, oid, exprs))?;
            Ok(())
        })
    }
}
