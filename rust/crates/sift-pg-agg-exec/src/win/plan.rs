use crate::abi::misc::sift_agg_forced;
use crate::abi::par::{
    AGG_REFUSE_WINDOW_FIRST, PG_CMD_SELECT, PG_TC_CMP_PROC, PG_TC_EQ_OPR, PG_TC_GT_OPR, PG_TC_LT_OPR,
    PG_UPPERREL_DISTINCT, PG_UPPERREL_WINDOW, PWT_TAG_CONST, PWT_TAG_VAR, PWT_TAG_WINDOWFUNC,
};
use crate::abi::pg_leaves::{
    agg_enabled, c_try, copyObjectImpl, cpu_operator_cost, cpu_tuple_cost, estimate_num_groups, fast_window_tag,
    get_equality_op_for_ordering_op, get_opname, getBaseType, lappend, list_copy_head, list_copy_tail, list_iter_ptr,
    list_len, list_nth_i32, list_nth_ptr, makeConst, mcxt_cur, node_fields, node_tag, pwt_pg_entry, pwt_type,
    sift_agg_arm_refused_by, sift_collation_deterministic, u64_p, window_path_methods, window_plan_methods,
};
use crate::abi::win_topn::{CSiftAggSplitQuals, CSiftWinFrameSpec};
use crate::consts::INT8OID;
use crate::guard::run_ffi;
use crate::host::{
    sift_agg_add_path, sift_agg_base_rel_ok, sift_agg_plan_scan, sift_agg_rel_sorted_by, sift_agg_rel_sources_alloc,
    sift_agg_scan_tlist, sift_agg_source_scan_price, sift_agg_source_usable, sift_agg_split_quals,
    sift_agg_stage_target, sift_agg_win_compatible_order, sift_agg_win_frame, sift_agg_win_rolling_frame,
};
use crate::pg::externs::work_mem;
use crate::shared::ile_keys_src::CSiftAggRelSource;
use crate::unnest::leaf::CSiftAggWindowSpec;
use crate::vexpr::host::col_order_ok;
use crate::win::partsort::sift_win_ps_type_ok;
use crate::win::plan_exports::sift_agg_winx_order_free;
use crate::win::plan_node::*;
use crate::win::plan_vars::{clause_var, count_node, int_vars, streamed_pathkeys, vars_of};
use crate::win::regroup_run::sift_win_regroup_fits;
use crate::win::stream_abi::{CSiftWinFrame, SWIN_MODE_DISTINCT_FIRST, SWIN_MODE_DISTINCT_LAST, SWIN_MODE_WINDOW};
use crate::win::whole::{sift_agg_window_whole_cost, sift_agg_window_whole_fits};
use crate::win::winx_glue::sift_agg_winx_filters;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::build::PgListBuf;
use sift_pg_base::pg::planner::live;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_base::zero::FromZeros;
/* ---- Planner ---- */
#[derive(Debug)]
pub struct WinPlan<'a> {
    root: PgRef<'a, HostPlannerInfo>,
    rel: PgRef<'a, HostRelOptInfo>,
    out: PgRef<'a, HostRelOptInfo>,
    src: &'a CSiftAggRelSource,
    part: PgListRef<'a, c_void>,
    ord: PgListRef<'a, c_void>,
    funcs: PgListRef<'a, c_void>,
    scan_tlist: PgListRef<'a, c_void>,
    quals: PgListRef<'a, c_void>,
    bound: PgListRef<'a, c_void>,
    frames: Vec<i32>,
    mode: i32,
    topk_func: i32,
    range: i32,
    has_frame: bool,
    frame: CSiftWinFrame,
    part_mode: i32,
    ord_flags: Vec<i32>,
}
impl<'a> WinPlan<'a> {
    fn new(
        root: PgRef<'a, HostPlannerInfo>,
        rel: PgRef<'a, HostRelOptInfo>,
        out: PgRef<'a, HostRelOptInfo>,
        src: &'a CSiftAggRelSource,
        mode: i32,
        part_mode: i32,
    ) -> Self {
        Self {
            root,
            rel,
            out,
            src,
            mode,
            part_mode,
            topk_func: -1,
            range: 0,
            has_frame: false,
            frame: CSiftWinFrame::default(),
            part: PgListRef::NIL,
            ord: PgListRef::NIL,
            funcs: PgListRef::NIL,
            scan_tlist: PgListRef::NIL,
            quals: PgListRef::NIL,
            bound: PgListRef::NIL,
            frames: Vec::new(),
            ord_flags: Vec::new(),
        }
    }
    pub(super) fn root(&self) -> PgRef<'a, HostPlannerInfo> {
        self.root
    }
    pub(super) fn rel(&self) -> PgRef<'a, HostRelOptInfo> {
        self.rel
    }
}
fn run_condition(p: &mut WinPlan<'_>) -> Result<bool, SiftError> {
    p.topk_func = -1;
    p.bound = PgListRef::NIL;
    unsafe {
        for (i, wf) in p.funcs.iter().enumerate() {
            let Some(wf) = wf else { continue };
            let i = i as i32;
            let wff = node_fields::window(live(wf.as_ptr())?);
            let rcs: *mut u8 = u64_p(wff[6]);
            for rc in list_iter_ptr::<u8>(rcs.cast()) {
                let rcf = node_fields::condition(live(rc)?);
                let opno = rcf[0] as u32;
                let left = rcf[1] != 0;
                let Some(arg) = PgRef::from_raw(u64_p::<c_void>(rcf[2])) else {
                    return Ok(false);
                };
                let name_p = c_try(|| get_opname(opno))?;
                let name = sift_pg_base::guard::cstr_or_empty(name_p);
                let upper = !name_p.is_null() && name == if left { "<=" } else { ">=" };
                let strict = !name_p.is_null() && name == if left { "<" } else { ">" };
                let mut k = 0i64;
                if (p.topk_func >= 0 && p.topk_func != i)
                    || !(upper || strict)
                    || !count_node(arg, &mut k)?
                    || (node_tag(PgRef::from_raw(arg.as_ptr().cast())) == PWT_TAG_CONST && k < 1 + i64::from(strict))
                {
                    return Ok(false);
                }
                p.topk_func = i;
                let copied = c_try(|| copyObjectImpl(arg.as_ptr().cast()))?;
                let sconst =
                    c_try(|| makeConst(INT8OID, -1, 0, size_of::<i64>() as i32, u64::from(strict), false, true))?;
                let next = c_try(|| lappend(lappend(p.bound.as_ptr().cast(), copied.cast()), sconst.cast()))?;
                p.bound = PgListRef::from_raw(next.cast());
            }
        }
    }
    Ok(true)
}
fn private_of<'a>(p: &WinPlan<'a>) -> Result<PgListRef<'a, c_void>, SiftError> {
    unsafe {
        let rf = node_fields::relation(live(p.rel.as_ptr())?);
        let fbits = sift_agg_exec::unnest::leaf::win_encode_frame_bits(
            p.has_frame,
            p.frame.mode,
            p.frame.start_kind,
            p.frame.end_kind,
            p.frame.exclude,
        );
        let cx = McxtRef::from_raw(mcxt_cur());
        let mut ints = PgListBuf::<i32>::new_in(cx);
        ints.extend(&[
            p.src.reloid as i32,
            rf[0] as i32,
            p.mode,
            p.topk_func,
            p.range,
            p.part_mode,
            i32::from(p.src.is_table),
            fbits,
        ])?;
        ints.extend(&p.ord_flags)?;
        let frames = PgListBuf::<i32>::list_in(cx, &p.frames)?;
        let flist = if p.has_frame {
            let c0 =
                c_try(|| makeConst(INT8OID, -1, 0, size_of::<i64>() as i32, p.frame.start_off as u64, false, true))?;
            let c1 = c_try(|| makeConst(INT8OID, -1, 0, size_of::<i64>() as i32, p.frame.end_off as u64, false, true))?;
            c_try(|| lappend(lappend(ptr::null_mut(), c0.cast()), c1.cast()))?
        } else {
            ptr::null_mut()
        };
        let mut priv_: *mut PgList = ptr::null_mut();
        for item in [
            ints.into_list().as_ptr().cast(),
            p.scan_tlist.as_ptr().cast(),
            p.part.as_ptr().cast(),
            p.ord.as_ptr().cast(),
            p.funcs.as_ptr().cast(),
            p.bound.as_ptr().cast(),
            flist.cast(),
            p.quals.as_ptr().cast(),
            frames.as_ptr().cast(),
        ] {
            priv_ = c_try(|| lappend(priv_, item))?;
        }
        Ok(PgListRef::from_raw(priv_.cast()))
    }
}
fn vars_of_tlist<'a>(tlist: PgListRef<'a, c_void>) -> Result<PgListRef<'a, c_void>, SiftError> {
    unsafe {
        let mut vars: *mut PgList = ptr::null_mut();
        for te in tlist.iter().flatten() {
            let e: *mut u8 = u64_p(node_fields::target(live(te.as_ptr())?)[0]);
            if node_tag(PgRef::from_raw(e.cast())) == PWT_TAG_VAR {
                vars = c_try(|| lappend(vars, e.cast()))?;
            }
        }
        Ok(PgListRef::from_raw(vars.cast()))
    }
}
fn planned_keep(p: &WinPlan<'_>, spec: &CSiftAggWindowSpec) -> u64 {
    for cnode in p.bound.iter().step_by(2).flatten() {
        if node_tag(unsafe { PgRef::from_raw(cnode.as_ptr().cast()) }) != PWT_TAG_CONST {
            return 0;
        }
    }
    window_keep(spec)
}
fn window_finish<'a>(p: &mut WinPlan<'a>, pathkeys: PgListRef<'a, c_void>, rows: f64) -> Result<bool, SiftError> {
    unsafe {
        let rf = node_fields::relation(live(p.rel.as_ptr())?);
        let relid = rf[0] as u32;
        let rel_rows = f64::from_bits(rf[5]);
        let bri: *mut u8 = u64_p(rf[7]);
        for ri in list_iter_ptr::<u8>(bri.cast()) {
            let rif = node_fields::restrict(live(ri)?);
            if rif[0] != 0 {
                return Ok(false);
            }
            let next = c_try(|| lappend(p.quals.as_ptr().cast(), u64_p(rif[1])))?;
            p.quals = PgListRef::from_raw(next.cast());
        }
        let priv_ = private_of(p)?;
        let mut inp = p.src.input;
        let mut spec: CSiftAggWindowSpec = FromZeros::new_zeroed();
        if !build_window_spec(priv_, &mut *(&raw mut inp).cast(), None, &mut spec)? {
            return Ok(false);
        }
        let order_free = if !spec.winx.is_null() {
            sift_agg_winx_order_free(&(*spec.winx).spec)
        } else {
            crate::abi::bridges::sift_rs_win_order_free(&spec.win)
        };
        if spec.win.n_ord == 0 && (spec.win.n_part == 0 || !order_free) {
            return Ok(false);
        }
        let mut probe: CSiftAggSplitQuals = FromZeros::new_zeroed();
        let cur_cx = McxtRef::from_raw(mcxt_cur());
        if !c_try(|| {
            sift_agg_split_quals(
                PgRef::from_raw(cur_cx.as_ptr().cast()),
                PgRef::from_raw(p.root.as_ptr().cast()),
                PgListRef::from_raw(p.quals.as_ptr().cast()),
                relid,
                None,
                PgRef::from_raw((&raw mut inp).cast()),
                PgRef::from_raw((&raw mut probe).cast()),
            )
        })? {
            return Ok(false);
        }
        if !spec.winx.is_null() {
            let nf = (*spec.winx).spec.nfilters.max(0) as usize;
            let fbuf = cur_cx.alloc_zeroed_slice(nf)?;
            if !sift_agg_winx_filters(cur_cx, p.funcs, relid, None, &mut *(&raw mut inp).cast(), fbuf)? {
                return Ok(false);
            }
        }
        let whole = p.part_mode == WIN_PARTSORT && spec.win.n_part == 0;
        if p.part_mode == WIN_PARTSORT {
            for c in 0..(inp.ncols as usize) {
                if !sift_win_ps_type_ok(inp.col[c].r#type as u32) {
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
                estimate_num_groups(
                    p.root.as_ptr().cast(),
                    p.part.as_ptr().cast(),
                    rel_rows,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            })?;
            let keep = planned_keep(p, &spec);
            if !sift_win_regroup_fits(
                &*(&raw const inp).cast(),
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
            && !c_try(|| sift_agg_rel_sorted_by(p.src.reloid, p.src.is_table, atts.as_ptr(), atts.len() as i32))?
        {
            return Ok(false);
        }
        if whole && !sift_agg_window_whole_fits(&spec, &*(&raw const inp).cast(), rel_rows) {
            return Ok(false);
        }
        let (mut open, mut total) = (0.0f64, 0.0f64);
        c_try(|| {
            sift_agg_source_scan_price(p.root.as_ptr(), p.rel.as_ptr().cast(), p.src, 0, &raw mut open, &raw mut total)
        })?;
        let whole_c = if whole { sift_agg_window_whole_cost(&spec, rel_rows) } else { 0.0 };
        total = sift_agg_exec::unnest::leaf::win_finish_total_cost(
            total,
            rows,
            rel_rows,
            spec.win.n_funcs,
            p.quals.len() as c_int,
            p.part_mode,
            spec.win.n_ord,
            whole_c,
            cpu_tuple_cost,
            cpu_operator_cost,
        );
        let mth = window_path_methods();
        let fo = sift_agg_forced(open);
        let ft = sift_agg_forced(total);
        c_try(|| {
            sift_agg_add_path(
                p.out.as_ptr().cast(),
                mth.cast(),
                fo,
                ft,
                rows,
                pathkeys.as_ptr().cast(),
                priv_.as_ptr().cast(),
                ptr::null_mut(),
            )
        })?;
        Ok(true)
    }
}
fn common_shape(root: PgRef<'_, HostPlannerInfo>) -> Result<bool, SiftError> {
    let qf = unsafe {
        let rtf = node_fields::root(live(root.as_ptr())?);
        node_fields::query_properties(live(u64_p::<u8>(rtf[0]))?)
    };
    let fl = qf[1];
    let en = agg_enabled();
    Ok(en && qf[0] == PG_CMD_SELECT && (fl & (1 | 16 | 32 | 4 | 128 | 256)) == 0)
}
fn find_wc<'a>(wcs: PgListRef<'a, c_void>, winref: u32) -> Result<Option<PgRef<'a, c_void>>, SiftError> {
    for wc in wcs.iter().flatten() {
        if (node_fields::clause(unsafe { live(wc.as_ptr())? })[0] as u32) == winref {
            return Ok(Some(wc));
        }
    }
    Ok(None)
}
fn collect_funcs<'a>(p: &mut WinPlan<'a>, wcs: PgListRef<'a, c_void>) -> Result<bool, SiftError> {
    let wf_tag = fast_window_tag(1) as i32;
    unsafe {
        let of = node_fields::rel_target(live(p.out.as_ptr())?);
        let rf = node_fields::relation(live(p.rel.as_ptr())?);
        let stl = c_try(|| sift_agg_scan_tlist(u64_p(of[1]), rf[0] as u32, wf_tag))?;
        p.scan_tlist = PgListRef::from_raw(stl.cast());
        let nwcs = wcs.len();
        for te in p.scan_tlist.iter().flatten() {
            let expr: *mut u8 = u64_p(node_fields::target(live(te.as_ptr())?)[0]);
            if node_tag(PgRef::from_raw(expr.cast())) == PWT_TAG_WINDOWFUNC {
                let wff = node_fields::window(live(expr)?);
                let Some(wc) = find_wc(wcs, wff[2] as u32)? else {
                    return Ok(false);
                };
                if nwcs > 1 {
                    let mut fr = CSiftWinFrameSpec::default();
                    if !c_try(|| {
                        sift_agg_win_rolling_frame(
                            PgRef::from_raw(wc.as_ptr().cast()),
                            PgRef::from_raw((&raw mut fr).cast()),
                        )
                    })? {
                        return Ok(false);
                    }
                    p.frames.extend([i32::from(fr.range), i32::from(fr.rows_frame), fr.frame_start, fr.frame_end]);
                }
                let next = c_try(|| lappend(p.funcs.as_ptr().cast(), expr.cast()))?;
                p.funcs = PgListRef::from_raw(next.cast());
            } else if (node_fields::var(live(expr)?)[1] as i64 as i16) <= 0 {
                return Ok(false);
            }
        }
    }
    Ok(!p.funcs.is_empty())
}
fn vars_any<'a>(
    p: &WinPlan<'a>,
    clauses: PgListRef<'a, c_void>,
    vars: &mut PgListRef<'a, c_void>,
    mut flags: Option<&mut Vec<i32>>,
    exact_coll: bool,
) -> Result<bool, SiftError> {
    unsafe {
        let rf = node_fields::relation(live(p.rel.as_ptr())?);
        let relid = rf[0] as u32;
        for sgc in clauses.iter().flatten() {
            let Some(v) = clause_var(p.root, sgc, relid)? else {
                return Ok(false);
            };
            let sf = node_fields::sort(live(sgc.as_ptr())?);
            let sortop = sf[0] as u32;
            let nf = sf[1] != 0;
            let mut desc = false;
            if c_try(|| get_equality_op_for_ordering_op(sortop, &raw mut desc))? == 0 {
                return Ok(false);
            }
            let vf = node_fields::var(live(v.as_ptr())?);
            let vtype = vf[3] as u32;
            let vcoll = vf[5] as u32;
            if exact_coll {
                if !col_order_ok(vtype, vcoll, true)? {
                    return Ok(false);
                }
            } else if vcoll != 0 && !c_try(|| sift_collation_deterministic(vcoll))? {
                return Ok(false);
            }
            if let Some(fl) = flags.as_deref_mut() {
                let bt = c_try(|| getBaseType(vtype))?;
                let tc = pwt_type(bt, PG_TC_CMP_PROC | PG_TC_EQ_OPR | PG_TC_LT_OPR | PG_TC_GT_OPR, None, None, false)?;
                let cmp_p = tc[0] as u32;
                let eq_o = tc[1] as u32;
                let lt_o = tc[2] as u32;
                let gt_o = tc[3] as u32;
                if cmp_p == 0 || eq_o == 0 || lt_o == 0 || gt_o == 0 || sortop != if desc { gt_o } else { lt_o } {
                    return Ok(false);
                }
                let bit = i32::from(desc) | (i32::from(nf) << 1);
                fl.push(bit);
            }
            let next = c_try(|| lappend(vars.as_ptr().cast(), v.as_ptr()))?;
            *vars = PgListRef::from_raw(next.cast());
        }
    }
    Ok(true)
}
fn window_try<'a>(
    root: PgRef<'a, HostPlannerInfo>,
    input_rel: PgRef<'a, HostRelOptInfo>,
    output_rel: PgRef<'a, HostRelOptInfo>,
    src: &'a CSiftAggRelSource,
    wcs: PgListRef<'a, c_void>,
    wc: PgRef<'a, c_void>,
    mode: i32,
) -> Result<bool, SiftError> {
    let mut p = WinPlan::new(root, input_rel, output_rel, src, SWIN_MODE_WINDOW as i32, mode);
    unsafe {
        let wcf = node_fields::clause(live(wc.as_ptr())?);
        let pclause: PgListRef<'a, c_void> = PgListRef::from_raw(u64_p(wcf[1]));
        let oclause: PgListRef<'a, c_void> = PgListRef::from_raw(u64_p(wcf[2]));
        if wcs.len() == 1 {
            let Some(frame) = sift_agg_win_frame(live(wc.as_ptr())?) else { return Ok(false) };
            (p.range, p.has_frame, p.frame) = frame;
        }
        if mode == WIN_EXACT {
            let (mut pv, mut ov) = (PgListRef::NIL, PgListRef::NIL);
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
            if pclause.is_empty() && mode == WIN_REGROUP {
                return Ok(false);
            }
            let (mut pv, mut ov, mut of) = (PgListRef::NIL, PgListRef::NIL, Vec::new());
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
        let rows = f64::from_bits(node_fields::relation(live(input_rel.as_ptr())?)[5]);
        window_finish(&mut p, pk, rows)
    }
}
fn cut_asked(output_rel: PgRef<'_, HostRelOptInfo>) -> Result<bool, SiftError> {
    unsafe {
        let exprs: PgListRef<'_, c_void> =
            PgListRef::from_raw(u64_p(node_fields::rel_target(live(output_rel.as_ptr())?)[1]));
        for e in exprs.iter().flatten() {
            if node_tag(PgRef::from_raw(e.as_ptr().cast())) == PWT_TAG_WINDOWFUNC
                && node_fields::window(live(e.as_ptr())?)[6] != 0
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
fn try_rel_sources<'a, F>(
    root: PgRef<'a, HostPlannerInfo>,
    input_rel: PgRef<'a, HostRelOptInfo>,
    mut try_mode: F,
) -> Result<(), SiftError>
where
    F: FnMut(&'a CSiftAggRelSource, i32) -> Result<bool, SiftError>,
{
    unsafe {
        for s in sift_agg_rel_sources_alloc((
            sift_pg_base::pg::planner::live(root.as_ptr())?,
            sift_pg_base::pg::planner::live(input_rel.as_ptr())?,
        ))? {
            if !sift_agg_source_usable(s)? {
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
fn window_path<'a>(
    root: PgRef<'a, HostPlannerInfo>,
    input_rel: PgRef<'a, HostRelOptInfo>,
    output_rel: PgRef<'a, HostRelOptInfo>,
) -> Result<(), SiftError> {
    unsafe {
        let rtf = node_fields::root(live(root.as_ptr())?);
        let qf = node_fields::query_properties(live(u64_p::<u8>(rtf[0]))?);
        let wcs: PgListRef<'a, c_void> = PgListRef::from_raw(u64_p(qf[5]));
        if (qf[1] & 2) == 0 || (qf[1] & 64) != 0 || wcs.is_empty() {
            return Ok(());
        }
        let out_exprs: *const u8 = u64_p(node_fields::rel_target(live(output_rel.as_ptr())?)[1]);
        let best =
            sift_agg_win_compatible_order(PgListRef::from_raw(wcs.as_ptr()), PgListRef::from_raw(out_exprs.cast()))?;
        let Some(best_ref) = best.and_then(|i| wcs.get(i)) else {
            if cut_asked(output_rel)? {
                sift_agg_arm_refused_by(
                    "window",
                    AGG_REFUSE_WINDOW_FIRST as u32,
                    Some("the sub-select has another window function"),
                )?;
            }
            return Ok(());
        };
        try_rel_sources(root, input_rel, |s, mode| window_try(root, input_rel, output_rel, s, wcs, best_ref, mode))?;
    }
    Ok(())
}
fn distinct_try<'a>(
    root: PgRef<'a, HostPlannerInfo>,
    input_rel: PgRef<'a, HostRelOptInfo>,
    output_rel: PgRef<'a, HostRelOptInfo>,
    src: &'a CSiftAggRelSource,
    keys: PgListRef<'a, c_void>,
    rest: PgListRef<'a, c_void>,
    mode: i32,
) -> Result<bool, SiftError> {
    let sorted = mode != WIN_REGROUP;
    let mut p = WinPlan::new(root, input_rel, output_rel, src, SWIN_MODE_DISTINCT_FIRST as i32, mode);
    unsafe {
        if mode == WIN_EXACT {
            let (mut pv, mut ov) = (PgListRef::NIL, PgListRef::NIL);
            if !vars_of(&p, keys, false, &mut pv)? {
                return Ok(false);
            }
            if !vars_of(&p, rest, false, &mut ov)? {
                ov = PgListRef::NIL;
                p.mode = SWIN_MODE_DISTINCT_LAST as i32;
                if !vars_of(&p, rest, true, &mut ov)? {
                    return Ok(false);
                }
            }
            p.part = pv;
            p.ord = ov;
        } else {
            let (mut pv, mut ov, mut of) = (PgListRef::NIL, PgListRef::NIL, Vec::new());
            let pok =
                if sorted { vars_of(&p, keys, false, &mut pv)? } else { vars_any(&p, keys, &mut pv, None, false)? };
            if !pok || !vars_any(&p, rest, &mut ov, Some(&mut of), false)? {
                return Ok(false);
            }
            p.part = pv;
            p.ord = ov;
            p.ord_flags = of;
        }
        let of = node_fields::rel_target(live(output_rel.as_ptr())?);
        let rf = node_fields::relation(live(input_rel.as_ptr())?);
        let inv_tag = fast_window_tag(0) as i32;
        let stl = c_try(|| sift_agg_scan_tlist(u64_p(of[1]), rf[0] as u32, inv_tag))?;
        p.scan_tlist = PgListRef::from_raw(stl.cast());
        for te in p.scan_tlist.iter().flatten() {
            let expr: *mut u8 = u64_p(node_fields::target(live(te.as_ptr())?)[0]);
            if (node_fields::var(live(expr)?)[1] as i64 as i16) <= 0 {
                return Ok(false);
            }
        }
        let rtf = node_fields::root(live(root.as_ptr())?);
        let pk = if sorted {
            PgListRef::from_raw(if rtf[5] != 0 { u64_p(rtf[5]) } else { u64_p(rtf[7]) })
        } else {
            PgListRef::NIL
        };
        let rows = c_try(|| {
            estimate_num_groups(
                root.as_ptr().cast(),
                p.part.as_ptr().cast(),
                f64::from_bits(rf[5]),
                ptr::null_mut(),
                ptr::null_mut(),
            )
        })?;
        window_finish(&mut p, pk, rows)
    }
}
fn distinct_path<'a>(
    root: PgRef<'a, HostPlannerInfo>,
    input_rel: PgRef<'a, HostRelOptInfo>,
    output_rel: PgRef<'a, HostRelOptInfo>,
) -> Result<(), SiftError> {
    unsafe {
        let rtf = node_fields::root(live(root.as_ptr())?);
        let qf = node_fields::query_properties(live(u64_p::<u8>(rtf[0]))?);
        let dc: *const u8 = u64_p(qf[4]);
        let sc: *const u8 = u64_p(qf[3]);
        let nd = list_len(dc.cast::<sift_abi::PgList>().as_ref());
        if (qf[1] & 8) == 0
            || (qf[1] & 2) != 0
            || (!sc.is_null() && list_len(sc.cast::<sift_abi::PgList>().as_ref()) < nd)
        {
            return Ok(());
        }
        let keys_p = if sc.is_null() { dc } else { c_try(|| list_copy_head(sc.cast(), nd))?.cast() };
        let rest_p = c_try(|| list_copy_tail(sc.cast(), nd))?;
        let keys: PgListRef<'a, c_void> = PgListRef::from_raw(keys_p.cast());
        let rest: PgListRef<'a, c_void> = PgListRef::from_raw(rest_p.cast());
        try_rel_sources(root, input_rel, |s, mode| distinct_try(root, input_rel, output_rel, s, keys, rest, mode))?;
    }
    Ok(())
}
pub extern "C" fn sift_agg_window_upper_paths(
    root: Option<PgRef<'_, HostPlannerInfo>>,
    stage: c_int,
    input_rel: Option<PgRef<'_, HostRelOptInfo>>,
    output_rel: Option<PgRef<'_, HostRelOptInfo>>,
    _extra: Option<PgRef<'_, c_void>>,
) {
    unsafe {
        pwt_pg_entry(|| {
            let (Some(root_ref), Some(in_ref), Some(out_ref)) = (root, input_rel, output_rel) else {
                return Ok(());
            };
            if (stage != PG_UPPERREL_WINDOW && stage != PG_UPPERREL_DISTINCT)
                || !common_shape(root_ref)?
                || !c_try(|| sift_agg_base_rel_ok(root_ref.as_ptr(), in_ref.as_ptr()))?
            {
                return Ok(());
            }
            if let (Some(r), Some(o)) =
                (PgRef::from_raw(root_ref.as_ptr().cast()), PgRef::from_raw(out_ref.as_ptr().cast()))
            {
                c_try(|| sift_agg_stage_target(r, stage as u32, o))?;
            }
            if stage == PG_UPPERREL_WINDOW {
                window_path(root_ref, in_ref, out_ref)
            } else {
                distinct_path(root_ref, in_ref, out_ref)
            }
        });
    }
}
pub extern "C" fn sift_rs_pwt_win_plan_path(
    root: Option<PgRef<'_, HostPlannerInfo>>,
    _rel: Option<PgRef<'_, c_void>>,
    best: Option<PgRef<'_, c_void>>,
    tlist: Option<PgRef<'_, c_void>>,
    _clauses: Option<PgRef<'_, c_void>>,
    _custom_plans: Option<PgRef<'_, c_void>>,
    out: Option<&mut *mut c_void>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    unsafe {
        run_ffi(err.as_ptr(), || {
            let out = out.ok_or_else(|| SiftError::invariant("missing win plan out"))?;
            let priv_: *const PgList = u64_p(node_fields::path_data(live(best.as_ptr().cast_const())?)[5]);
            let quals = if list_len(priv_.as_ref()) > WIN_PRIV_QUALS as c_int {
                list_nth_ptr(priv_.as_ref(), WIN_PRIV_QUALS as c_int)
            } else {
                ptr::null_mut()
            };
            let oid = list_nth_i32(list_nth_ptr(priv_.as_ref(), 0).cast::<PgList>().as_ref(), 0) as u32;
            let exprs = c_try(|| {
                lappend(
                    lappend(
                        lappend(ptr::null_mut(), list_nth_ptr(priv_.as_ref(), PRIV_BOUND as c_int).cast()),
                        list_nth_ptr(priv_.as_ref(), PRIV_FUNCS as c_int).cast(),
                    ),
                    quals.cast(),
                )
            })?;
            let mth = window_plan_methods();
            *out = c_try(|| {
                sift_agg_plan_scan(root.as_ptr(), best.as_ptr(), tlist.as_ptr().cast(), mth.cast(), oid, exprs)
            })?;
            Ok(())
        })
    }
}
