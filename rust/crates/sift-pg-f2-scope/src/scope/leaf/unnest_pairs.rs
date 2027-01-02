use super::{host_call, host_run, mut_raw, opt_raw, pg_safe_fns, ref_raw, slice_raw};
use crate::f2::scope::unnest::run::abi::{CSiftAggCol, CSiftAggScanSrc, CSiftAggState};
use crate::shared::{CSiftAggExt, CSiftAggSpec, CSiftBatchSel, CSiftVec};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use leaf::primitives as primitive;
use sift_abi::{HostMemCtx, HostSlot, PgExprContext, PgList, PgTupleDesc};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::pg_try_call;
use sift_pg_f2_storage::storage::leaf;
struct SubplanMeta {
    ok: bool,
    simple: bool,
    tag: sift_pg_sys::pg::NodeTag,
    relid: u32,
    indexid: u32,
    dir: sift_pg_sys::pg::ScanDirection,
    tlist: *mut sift_abi::PgNode,
    qual: *mut sift_abi::PgNode,
    idxqual: *mut sift_abi::PgNode,
    idxqual2: *mut sift_abi::PgNode,
    idxord: *mut sift_abi::PgNode,
    idxordops: *mut sift_abi::PgNode,
}
struct ExprMutCtx {
    mode: c_int,
    param: c_int,
    rti: i32,
    ok: bool,
    unsup: bool,
    plans: *mut sift_pg_sys::pg::List,
    ax: *const CSiftAggExt,
    bx: *const CSiftAggExt,
    sc_cb: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, *const CSiftAggCol) -> bool>,
    arg: *mut c_void,
}

#[inline]
fn agg_col_same(a: &CSiftAggCol, b: &CSiftAggCol) -> bool {
    a.attno == b.attno
        && a.typid == b.typid
        && a.jleaf == b.jleaf
        && a.jmember == b.jmember
        && a.jtype == b.jtype
        && a.jsonb_cast == b.jsonb_cast
        && a.jint == b.jint
        && a.src == b.src
        && a.dim == b.dim
        && a.slot == b.slot
        && a.derive == b.derive
}

unsafe extern "C-unwind" fn expr_mut_cb(n: *mut sift_pg_sys::pg::Node, ctx: *mut c_void) -> *mut sift_pg_sys::pg::Node {
    unsafe {
        use sift_pg_sys::pg;
        if n.is_null() {
            return ptr::null_mut();
        }
        let c = &mut *ctx.cast::<ExprMutCtx>();
        let tag = (*n).type_;
        if c.mode == 0 && tag == pg::NodeTag::T_Var {
            let v = pg::copyObjectImpl(n.cast()).cast::<pg::Var>();
            if (*v).varno != pg::INDEX_VAR {
                if c.rti == 0 {
                    c.rti = (*v).varno;
                }
                let special = (*v).varno == pg::INNER_VAR || (*v).varno == pg::OUTER_VAR || (*v).varno == pg::INDEX_VAR;
                c.ok &= (*v).varlevelsup == 0 && (*v).varno == c.rti && (*v).varno > 0 && !special;
                (*v).varno = 1;
            }
            (*v).varnosyn = 0;
            (*v).varattnosyn = 0;
            return v.cast();
        }
        if c.mode == 1 && tag == pg::NodeTag::T_SubPlan {
            let sp = pg::copyObjectImpl(n.cast()).cast::<pg::SubPlan>();
            let nparams = sift_pg_base::pg::ast::list_len((*sp).paramIds.cast());
            if c.param >= 0 || nparams != 1 {
                c.unsup = true;
                return n;
            }
            c.plans = pg::lappend_int(c.plans, (*sp).plan_id);
            c.param = sift_pg_base::pg::ast::list_iter_int((*sp).paramIds.cast()).next().unwrap_or(-1);
            (*sp).testexpr = expr_mut_cb((*sp).testexpr, ctx);
            c.param = -1;
            (*sp).paramIds = pg::lappend_int(ptr::null_mut(), 0);
            (*sp).plan_id = 0;
            (*sp).plan_name = ptr::null_mut();
            return sp.cast();
        }
        if c.mode == 1 && tag == pg::NodeTag::T_Param {
            let p_in = &*n.cast::<pg::Param>();
            if p_in.paramkind == pg::ParamKind::PARAM_EXEC && p_in.paramid == c.param {
                let p = pg::copyObjectImpl(n.cast()).cast::<pg::Param>();
                (*p).paramid = 0;
                return p.cast();
            }
        }
        if (c.mode == 2 || c.mode == 3) && tag == pg::NodeTag::T_Var {
            let v = &*n.cast::<pg::Var>();
            let attno = i32::from(v.varattno);
            if c.mode == 2 && (attno <= 0 || attno > (*c.ax).nrcol) {
                c.ok = false;
                return n;
            }
            let bx = &*c.bx;
            let limit = if c.mode == 2 {
                bx.nrcol
            } else if attno > 0 && attno <= bx.nrcol {
                attno - 1
            } else {
                0
            };
            for i in 0..limit {
                let matched = if c.mode == 2 {
                    let cb = c.sc_cb;
                    cb.is_some_and(|f| {
                        f(c.arg, (*c.ax).rcol.as_ptr().add((attno - 1) as usize), bx.rcol.as_ptr().add(i as usize))
                    })
                } else {
                    agg_col_same(&*bx.rcol.as_ptr().add((attno - 1) as usize), &*bx.rcol.as_ptr().add(i as usize))
                };
                if matched {
                    let o = pg::copyObjectImpl(n.cast()).cast::<pg::Var>();
                    (*o).varattno = (i + 1) as i16;
                    return o.cast();
                }
            }
            if c.mode == 2 {
                c.ok = false;
            }
            return n;
        }
        pg::expression_tree_mutator_impl(n, Some(expr_mut_cb), ctx)
    }
}

fn run_expr_mut(
    node: *mut c_void,
    mode: c_int,
    ax: *const CSiftAggExt,
    bx: *const CSiftAggExt,
    sc_cb: Option<unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, *const CSiftAggCol) -> bool>,
    arg: *mut c_void,
) -> (*mut c_void, *mut c_void, bool, bool) {
    let mut ctx =
        ExprMutCtx { mode, param: -1, rti: 0, ok: true, unsup: false, plans: ptr::null_mut(), ax, bx, sc_cb, arg };
    let out = unsafe { expr_mut_cb(node.cast(), (&raw mut ctx).cast()) };
    (out.cast(), ctx.plans.cast(), ctx.ok, ctx.unsup)
}

pg_safe_fns! {
fn subplan_meta(ast: &CSiftAggState, subplan_id: c_int) -> SubplanMeta {
    let css = ptr::from_ref(ast).cast::<sift_pg_sys::pg::CustomScanState>();
    let stmt = (*(*css).ss.ps.state).es_plannedstmt;
    let subplans = (*stmt).subplans;
    let n = sift_pg_base::pg::ast::list_len(subplans.cast()) as i32;
    let plan = if subplan_id >= 1 && subplan_id <= n {
        sift_pg_base::pg::ast::list_iter_ptr::<sift_pg_sys::pg::Plan>(subplans.cast())
            .nth((subplan_id - 1) as usize)
            .unwrap_or(ptr::null_mut())
    } else {
        ptr::null_mut()
    };
    if plan.is_null() {
        return SubplanMeta {
            ok: false,
            simple: false,
            tag: sift_pg_sys::pg::NodeTag::T_Invalid,
            relid: 0,
            indexid: 0,
            dir: sift_pg_sys::pg::ScanDirection(0),
            tlist: ptr::null_mut(),
            qual: ptr::null_mut(),
            idxqual: ptr::null_mut(),
            idxqual2: ptr::null_mut(),
            idxord: ptr::null_mut(),
            idxordops: ptr::null_mut(),
        };
    }
    let p = &*plan;
    let tag = p.type_;
    let simple = p.initPlan.is_null() && sift_pg_base::pg::ast::bms_is_empty(p.extParam) && !p.parallel_aware;
    let mut relid = 0u32;
    if matches!(
        tag,
        sift_pg_sys::pg::NodeTag::T_SeqScan
            | sift_pg_sys::pg::NodeTag::T_IndexScan
            | sift_pg_sys::pg::NodeTag::T_IndexOnlyScan
    ) {
        let scanrelid = (*plan.cast::<sift_pg_sys::pg::Scan>()).scanrelid as usize;
        let rte = sift_pg_base::pg::ast::list_iter_ptr::<sift_pg_sys::pg::RangeTblEntry>((*stmt).rtable.cast())
            .nth(scanrelid - 1)
            .unwrap_or(ptr::null_mut());
        if !rte.is_null() {
            relid = (*rte).relid;
        }
    }
    let (mut idxqual, mut idxqual2, mut idxord, mut idxordops) =
        (ptr::null_mut(), ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    let (mut indexid, mut dir) = (0u32, sift_pg_sys::pg::ScanDirection(0));
    if tag == sift_pg_sys::pg::NodeTag::T_IndexScan {
        let sc = &*plan.cast::<sift_pg_sys::pg::IndexScan>();
        idxqual = sc.indexqual.cast();
        idxqual2 = sc.indexqualorig.cast();
        idxord = sc.indexorderby.cast();
        idxordops = sc.indexorderbyops.cast();
        indexid = sc.indexid;
        dir = sc.indexorderdir;
    } else if tag == sift_pg_sys::pg::NodeTag::T_IndexOnlyScan {
        let sc = &*plan.cast::<sift_pg_sys::pg::IndexOnlyScan>();
        idxqual = sc.indexqual.cast();
        idxqual2 = sc.recheckqual.cast();
        idxord = sc.indexorderby.cast();
        indexid = sc.indexid;
        dir = sc.indexorderdir;
    }
    SubplanMeta {
        ok: true,
        simple,
        tag,
        relid,
        indexid,
        dir,
        tlist: p.targetlist.cast(),
        qual: p.qual.cast(),
        idxqual,
        idxqual2,
        idxord,
        idxordops,
    }
}
pub(crate) fn t_pg_date_in_range(base: &u8, lo: i64, hi: i64) -> bool {
    { leaf::primitives::AggDateInRange::new(ref_raw(base), lo, hi).query() }.flag0
}
pub(crate) fn t_pg_coll_deterministic(collid: u32) -> bool {
    { primitive::DeterministicCollation::new(collid).query().result }
}
pub(crate) fn t_pg_node_pred(a0: Option<&c_void>, b0: Option<&c_void>, kind: c_int) -> bool {
    let node = a0.map_or(ptr::null_mut(), |p| ref_raw(p));
    let b_p = b0.map_or(ptr::null_mut(), |p| ref_raw(p));
    {
        match kind {
            0 => primitive::NodesEqual::new(node, b_p).query().result,
            1 => primitive::QuietNode::new(node.cast()).query().result,
            2 => primitive::RaisingNode::new(node.cast()).query().result,
            3 => primitive::HasExecParam::new(node.cast()).query().result,
            4 => primitive::StandaloneNode::new(node.cast()).query().result,
            5 => primitive::CellExprAllowed::new(node.cast()).query().result,
            6 => primitive::ContainsSubplans::new(node.cast()).query().result,
            7 => primitive::ContainsVolatile::new(node.cast()).query().result,
            8 => primitive::DeterministicCollation::new(node as usize as u32).query().result,
            _ => primitive::ContainsVariable::new(node.cast()).query().result,
        }
    }
}
pub(crate) fn t_pg_same_scan_exprs(a0: Option<&c_void>, b0: Option<&c_void>) -> bool {
    let (xa, _, xok, _) = run_expr_mut(opt_raw(a0), 0, ptr::null(), ptr::null(), None, ptr::null_mut());
    let (ya, _, yok, _) = run_expr_mut(opt_raw(b0), 0, ptr::null(), ptr::null(), None, ptr::null_mut());
    xok && yok && t_pg_node_pred(xa.cast::<c_void>().as_ref(), ya.cast::<c_void>().as_ref(), 0)
}
fn t_same_lexpr(a: Option<&c_void>, b: Option<&c_void>) -> bool {
    t_pg_node_pred(a, None, 1)
        && (t_pg_node_pred(a, b, 0)
            || (t_pg_node_pred(a, None, 4) && t_pg_node_pred(b, None, 4) && t_pg_same_scan_exprs(a, b)))
}
fn t_same_lookup(ast: &CSiftAggState, a_id: c_int, b_id: c_int) -> bool {
    let la = subplan_meta(ast, a_id);
    let ra = subplan_meta(ast, b_id);
    if !la.ok || !ra.ok || la.tag != ra.tag || !la.simple || !ra.simple || la.relid == 0 || la.relid != ra.relid {
        return false;
    }
    if !(t_same_lexpr(la.tlist.cast::<c_void>().as_ref(), ra.tlist.cast::<c_void>().as_ref())
        && t_same_lexpr(la.qual.cast::<c_void>().as_ref(), ra.qual.cast::<c_void>().as_ref()))
    {
        return false;
    }
    if la.indexid != 0 || ra.indexid != 0 {
        if la.indexid != ra.indexid || la.dir != ra.dir {
            return false;
        }
        if !(t_same_lexpr(la.idxqual.cast::<c_void>().as_ref(), ra.idxqual.cast::<c_void>().as_ref())
            && t_same_lexpr(la.idxqual2.cast::<c_void>().as_ref(), ra.idxqual2.cast::<c_void>().as_ref())
            && t_same_lexpr(la.idxord.cast::<c_void>().as_ref(), ra.idxord.cast::<c_void>().as_ref()))
        {
            return false;
        }
        if !la.idxordops.is_null() || !ra.idxordops.is_null() {
            return t_pg_node_pred(la.idxordops.cast::<c_void>().as_ref(), ra.idxordops.cast::<c_void>().as_ref(), 0);
        }
    }
    true
}
pub(crate) fn t_pg_same_expr(ast: &CSiftAggState, a0: Option<&c_void>, b0: Option<&c_void>) -> bool {
    let (xa, xp, _, xunsup) = run_expr_mut(opt_raw(a0), 1, ptr::null(), ptr::null(), None, ptr::null_mut());
    let (ya, yp, _, yunsup) = run_expr_mut(opt_raw(b0), 1, ptr::null(), ptr::null(), None, ptr::null_mut());
    if xunsup || yunsup || !t_pg_node_pred(xa.cast::<c_void>().as_ref(), ya.cast::<c_void>().as_ref(), 0) {
        return false;
    }
    let ix = sift_pg_base::pg::ast::list_iter_int(xp.cast());
    let iy = sift_pg_base::pg::ast::list_iter_int(yp.cast());
    if ix.len() != iy.len() {
        return false;
    }
    for (pa, pb) in ix.zip(iy) {
        if !t_same_lookup(ast, pa, pb) {
            return false;
        }
    }
    true
}
pub(crate) fn t_pg_same_resid<T>(
    ast: &CSiftAggState,
    bx: &CSiftAggExt,
    l: Option<&PgList>,
    r: Option<&PgList>,
    sc_cb: unsafe extern "C" fn(*mut c_void, *const CSiftAggCol, *const CSiftAggCol) -> bool,
    arg: &mut T,
) -> bool {
    let l_p: *mut c_void = opt_raw(l);
    let r_p: *mut c_void = opt_raw(r);
    let bx_p: *const CSiftAggExt = bx;
    let ax = (*ast.spec).ext;
    let (ma, _, mok, _) = run_expr_mut(l_p, 2, ax, bx_p, Some(sc_cb), mut_raw(arg));
    if !mok {
        return false;
    }
    let (cra, _, _, _) = run_expr_mut(r_p, 3, ptr::null(), bx_p, None, ptr::null_mut());
    let m_ref = ma.cast::<c_void>().as_ref();
    let cr_ref = cra.cast::<c_void>().as_ref();
    if !(t_pg_node_pred(m_ref, None, 6) || t_pg_node_pred(cr_ref, None, 6)) {
        return t_pg_node_pred(m_ref, cr_ref, 0);
    }
    t_pg_node_pred(m_ref, None, 5) && t_pg_node_pred(cr_ref, None, 5) && t_pg_same_expr(ast, m_ref, cr_ref)
}
pub(crate) fn t_pg_arm_unwrap(
    node: &sift_abi::PgNode,
    ast_out: &mut *mut CSiftAggState,
    sub_tl_out: &mut *mut c_void,
    node_tl_out: &mut *mut c_void,
    is_unnest_out: &mut bool,
) -> bool {
    *sub_tl_out = ptr::null_mut();
    let mut n = node.as_ptr().cast::<sift_pg_sys::pg::PlanState>();
    let mut sub_tl: *mut c_void = ptr::null_mut();
    if (*n).type_ == sift_pg_sys::pg::NodeTag::T_SubqueryScanState {
        if !(*n).qual.is_null() {
            return false;
        }
        sub_tl = (*(*n).plan).targetlist.cast();
        n = (*n.cast::<sift_pg_sys::pg::SubqueryScanState>()).subplan;
    }
    if (*n).type_ != sift_pg_sys::pg::NodeTag::T_CustomScanState
        || !(*n).qual.is_null()
        || !(*n).chgParam.is_null()
    {
        return false;
    }
    let cname = (*(*n.cast::<sift_pg_sys::pg::CustomScanState>()).methods).CustomName;
    if sift_pg_base::cstr::cstr_bytes(cname) != b"Sift Aggregate" {
        return false;
    }
    let tail = sift_pg_agg_exec::abi::state::agg_state_tail(n.cast());
    *ast_out = n.cast();
    *sub_tl_out = sub_tl;
    *node_tl_out = (*(*n).plan).targetlist.cast();
    *is_unnest_out = tail.nsources == 1
        && !(*tail.sources).ops.is_null()
        && !(*(*tail.sources).ops).jsonb.is_null()
        && !(*(*(*tail.sources).ops).jsonb).unnest_two_level.is_null();
    true
}
pub(crate) fn t_pg_tle_expr(tl: *const c_void, att: c_int) -> *const c_void {
    { leaf::primitives::GetTleByResno { index0: att, flag0: true, arg0: tl as *mut _ }.query() }.arg0.cast()
}
pub(crate) fn t_pg_unique_id(
    sr: &CSiftAggScanSrc,
    attno: c_int,
    typid: u32,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    let att = if !sr.index.is_null() {
        leaf::primitives::RdIndex::new(attno, sr.index.cast()).query().index1
    } else {
        attno
    };
    if att <= 0 {
        *ok_out = false;
        return Ok(());
    }
    let rm = host_call!(leaf::primitives::RelationGetDescr::new(sr.heap.cast()))?;
    let tc = host_call!(leaf::primitives::LookupTypeCache::new(5, typid))?;
    *ok_out = pg_try_call(|| sift_pg_agg_plan::ile::unique_key::sift_agg_unique_column(rm.oid0, att as i16, tc.oid0))?;
    Ok(())
}
pub(crate) fn t_pg_node_natts(ps: &sift_pg_sys::pg::PlanState, td_out: Option<&mut *mut c_void>) -> c_int {
    let a = { leaf::custom_scan::ExecGetResultType::new(ref_raw(ps)).query() };
    if let Some(td) = td_out {
        *td = a.arg0.cast();
    }
    a.index1
}
pub(crate) fn t_pg_ast_meta(
    ast: &CSiftAggState,
    qcx_out: Option<&mut *mut c_void>,
    started_out: Option<&mut bool>,
    in_keys_max_out: Option<&mut c_int>,
) -> *mut sift_abi::HostSnap {
    let css = ptr::from_ref(ast).cast::<sift_pg_sys::pg::CustomScanState>();
    let estate = (*css).ss.ps.state;
    let tail = sift_pg_agg_exec::abi::state::agg_state_tail(css.cast_mut().cast());
    if let Some(qcx) = qcx_out {
        *qcx = (*estate).es_query_cxt.cast();
    }
    if let Some(started) = started_out {
        *started = tail.arm.started;
    }
    if let Some(max_out) = in_keys_max_out
        && ast.nsources > 0
    {
        *max_out = (*(*(*tail.sources).ops).zone).in_keys_max as c_int;
    }
    (*estate).es_snapshot.cast()
}
pub(crate) fn t_pg_detoast_str(d: usize, ptr_out: &mut *const c_char, len_out: &mut u32) -> Result<(), SiftError> {
    let a = { host_call!(leaf::primitives::PgDetoastDatumPacked::new(3, d as u64)) }?;
    *ptr_out = a.arg0.cast();
    *len_out = a.oid0;
    Ok(())
}
pub(crate) fn t_pg_fold_direct_inputs(inputs: Option<&PgList>, nout: c_int) -> Result<*mut PgList, SiftError> {
    Ok(pg_try_call(|| sift_pg_agg_exec::two::direct::sift_two_fold_direct_inputs(opt_raw(inputs), nout))?.cast())
}
pub(crate) fn t_pg_fold_new(
    spec: &CSiftAggSpec,
    inputs: Option<&PgList>,
    fcx: &PgExprContext,
    pcx: Option<&HostMemCtx>,
    desc: Option<&PgTupleDesc>,
) -> Result<*mut c_void, SiftError> {
    Ok(pg_try_call(|| {
        sift_pg_agg_exec::two::direct::sift_two_fold_new(
            Some(&*ptr::from_ref(spec).cast()),
            opt_raw::<PgList, PgList>(inputs).as_mut(),
            fcx.as_ptr().as_mut(),
            opt_raw::<HostMemCtx, HostMemCtx>(pcx).as_mut(),
            opt_raw::<PgTupleDesc, PgTupleDesc>(desc).as_mut(),
        )
    })?
    .cast())
}
pub(crate) fn new_probe(desc: &PgTupleDesc) -> Result<*mut HostSlot, SiftError> {
            let slot = host_call!(leaf::custom_scan::MakeSingleTupleTableSlot::new(desc.as_ptr()))?;
        Ok(host_call!(leaf::custom_scan::ExecStoreAllNullTuple::new(slot.arg0.cast()))?.arg0)

}
pub(crate) fn t_pg_spine_rescan(spine: &mut c_void) -> Result<(), SiftError> {
    { host_run!(leaf::custom_scan::ExecReScan::new(mut_raw(spine))) }
}
pub(crate) fn t_pg_genkeys_new(
    cx: &HostMemCtx,
    spec: &CSiftAggSpec,
) -> Result<*mut sift_abi::handles::SiftAggGenKeys, SiftError> {
    Ok(pg_try_call(|| {
        sift_pg_agg_plan::plan::group::genkeys::sift_agg_genkeys_new(
            Some(cx),
            PgRef::from_raw(ref_raw(spec)),
            true,
        )
    })?
    .map_or(ptr::null_mut(), |p| p.as_ptr().cast()))
}
pub(crate) fn t_pg_genkeys_intern(
    codes: &mut sift_abi::handles::SiftAggGenKeys,
    k: c_int,
    d: usize,
) -> Result<i64, SiftError> {
    pg_try_call(|| {
        sift_pg_agg_plan::plan::group::genkeys::sift_agg_genkeys_intern(
            PgRef::from_raw(codes.as_ptr().cast()),
            k,
            d,
        )
    })
}
pub(crate) fn t_pg_genkeys_slice_apply(
    codes: &mut c_void,
    rem: u64,
    bs: &CSiftBatchSel,
    keys: &[*mut CSiftVec],
    keys_out: &mut *const *mut CSiftVec,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    let mut it = sift_pg_agg_plan::plan::node::datum::CSiftBatchIter {
        bs: ptr::from_ref(bs).cast(),
        i: 0,
        word: 0,
        bits: if bs.has_sel || bs.all_active { 0 } else { bs.mask[0] },
    };
    let mut bd: CSiftBatchSel = sift_pg_base::zero::FromZeros::new_zeroed();
    let (ok, applied) = pg_try_call(|| {
        let g = PgRef::from_raw(mut_raw(codes));
        let bs_r = PgRef::from_raw(ref_raw(bs));
        let keys_r = PgRef::from_raw(slice_raw(keys));
        let ok = sift_pg_agg_plan::plan::group::genkeys::sift_agg_genkeys_slice(
            g,
            bs_r,
            keys_r,
            rem,
            PgRef::from_raw(&raw mut it),
            PgRef::from_raw((&raw mut bd).cast()),
        ) && bd.n_active == bs.n_active;
        let applied = if ok {
            sift_pg_agg_plan::plan::group::genkeys::sift_agg_genkeys_apply(g, bs_r, keys_r, true)
                .map_or(ptr::null(), |p| p.as_ptr().cast_const().cast())
        } else {
            ptr::null()
        };
        (ok, applied)
    })?;
    *ok_out = ok;
    if ok {
        *keys_out = applied;
    }
    Ok(())
}
pub(crate) fn t_pg_star_open_route(ast: &mut CSiftAggState, prefer_lazy: bool) -> Result<bool, SiftError> {
    pg_try_call(|| {
        let css = ptr::from_mut(ast).cast::<sift_pg_sys::pg::CustomScanState>();
        let estate = (*css).ss.ps.state;
        let tail = sift_pg_agg_exec::abi::state::agg_state_tail(css.cast());
        let ok = sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_open(
            tail.star.cast(),
            if prefer_lazy { 1u32 << 31 } else { 0u32 },
            tail.nsources as u32,
        ) == sift_pg_agg_exec::consts::SSO_SCAN as u32
            && sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_one_pass(tail.star.cast());
        if ok {
            sift_pg_agg_plan::plan::scope::route_plan::sift_agg_scope_route_bind_star(
                tail.spec.cast(),
                tail.sources.cast(),
                tail.nsources,
                tail.star.cast(),
                (*estate).es_snapshot.cast(),
                (*estate).es_query_cxt.cast(),
            );
        }
        ok
    })
}
}
