use crate::hooks::sift_r3_host_mcxt_delete;
use crate::pg::planner_node;
use crate::plan::consts::{
    INDEX_VAR, INNER_VAR, OID_INT8, OUTER_VAR, SAGG_J_FULL_EQUI, SAGG_J_RANGE_RIGHT, SAGG_J_RIGHT_ANTI,
    SAGG_J_RIGHT_EQUI,
};
use crate::plan::host::client;
use crate::plan::host::join as join_host;
use crate::plan::join::pg::{
    ExprMutate, bms_add, bms_free, bms_is_subset, list_append, list_concat_copy, pg_call_ret, pg_node_to_string,
    pg_var_info, u64_p,
};
use crate::plan::star::exec::sift_star_dim_view;
use core::ffi::{c_char, c_int, c_void};
use core::fmt::Write as _;
use core::mem::size_of;
use core::ptr;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, CSiftAggXDim};
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_base::backend_cell::StateCell;
use sift_pg_base::pg::McxtOps as _;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg::{self as sys, PlanState};
use sift_planner::join::shared_dim::{
    SHARED_DIM_MAX_KEYS, SHARED_DIM_MAX_PAY, SharedDimCache, SharedDimOpenResult, SharedDimShape,
    canon_agg_eligible_packed, nestloop_header_ok, nestloop_leaf_ok, nestloop_limit_one_ok, rewrite_param_rule,
    rewrite_var_rule,
};
use std::ffi::CString;
const JOIN_INNER_PG: u32 = 0;
struct SharedDimStore {
    cache: SharedDimCache,
    dims: Vec<(u64, CSiftStarDim)>,
}
impl SharedDimStore {
    const fn new() -> Self {
        Self { cache: SharedDimCache::new(), dims: Vec::new() }
    }
    fn get_dim(&self, id: u64) -> Option<&CSiftStarDim> {
        self.dims.iter().find(|(k, _)| *k == id).map(|(_, d)| d)
    }
    fn set_dim(&mut self, id: u64, dim: CSiftStarDim) {
        if let Some((_, slot)) = self.dims.iter_mut().find(|(k, _)| *k == id) {
            *slot = dim;
        } else {
            self.dims.push((id, dim));
        }
    }
    fn remove(&mut self, id: u64) {
        self.cache.remove(id);
        if let Some(pos) = self.dims.iter().position(|(k, _)| *k == id) {
            self.dims.swap_remove(pos);
        }
    }
}
sift_pg_base::pg_backend_local! {
    static SHARED_DIMS: StateCell<SharedDimStore> = const { StateCell::new(SharedDimStore::new()) };
}
fn shape_from_c(sh: &CSiftStarShape) -> SharedDimShape {
    let mut kcls = [0u32; SHARED_DIM_MAX_KEYS];
    kcls.copy_from_slice(&sh.kcls[..SHARED_DIM_MAX_KEYS]);
    let mut pcls = [0u32; SHARED_DIM_MAX_PAY];
    pcls.copy_from_slice(&sh.pcls[..SHARED_DIM_MAX_PAY]);
    let mut pwidth = [0u8; SHARED_DIM_MAX_PAY];
    pwidth.copy_from_slice(&sh.pwidth[..SHARED_DIM_MAX_PAY]);
    SharedDimShape {
        mode: sh.mode,
        nkeys: sh.nkeys,
        null_safe: sh.null_safe,
        date_to_ts_mask: sh.date_to_ts_mask,
        dim_date_to_ts_mask: sh.dim_date_to_ts_mask,
        kcls,
        npay: sh.npay,
        pcls,
        pwidth,
        on: sh.on,
        budget: sh.budget,
    }
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftAggSharedDim {
    id: u64,
    cx: u64,
}
unsafe extern "C" fn shared_dim_forget(arg: *mut core::ffi::c_void) {
    let id = unsafe { (*arg.cast::<CSiftAggSharedDim>()).id };
    if id != 0 {
        SHARED_DIMS.with_data(|store| store.remove(id));
    }
}
#[repr(C)]
pub(crate) struct RewriteCtx {
    params: *mut PgNode,
    tlist: *mut PgNode,
    inner: *mut PgNode,
    rti: u32,
    mode: u8,
    ok: bool,
}
impl RewriteCtx {
    fn new(
        mode: u8,
        rti: u32,
        params: Option<PgListRef<'_, sys::Node>>,
        tlist: Option<PgListRef<'_, sys::Node>>,
        inner: Option<PgRef<'_, sys::Node>>,
    ) -> Self {
        Self {
            params: params.map_or(ptr::null_mut(), |p| p.as_ptr().cast()),
            tlist: tlist.map_or(ptr::null_mut(), |t| t.as_ptr().cast()),
            inner: inner.map_or(ptr::null_mut(), |p| p.as_ptr().cast()),
            rti,
            mode,
            ok: true,
        }
    }
    fn empty(mode: u8, rti: u32) -> Self {
        Self::new(mode, rti, None, None, None)
    }
}
impl ExprMutate for RewriteCtx {
    fn step(&mut self, n: u64) -> Result<u64, SiftError> {
        let c = self;
        if n == 0 || !c.ok {
            return Ok(0);
        }
        let tag = join_host::jpg_node_tag(crate::pg::node_ptr(n))? as u32;
        if tag == 1 {
            let va = pg_var_info(crate::pg::planner_node(&crate::pg::node_ptr(n)))?;
            if c.mode >= 3 {
                let tl = if c.mode == 3 {
                    c.tlist
                } else {
                    let inner_plan = join_host::structs::tail::plan_state(planner_node(&c.inner.cast()))?.1;
                    join_host::structs::tail::plan(planner_node(&inner_plan))?.1.cast()
                };
                let matched = if c.mode == 3 { va.3 == 0 && va.0 == c.rti } else { va.0 == INNER_VAR };
                if !matched {
                    return crate::plan::bridge::pg::copy_object(unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(n))
                    });
                }
                let tlen = client::list_length(tl.cast()) as i32;
                if va.1 < 1 || i32::from(va.1) > tlen {
                    c.ok = false;
                    return Ok(0);
                }
                let te = client::list_node(tl.cast(), (va.1 - 1) as usize as i64).cast::<PgNode>();
                let res = join_host::structs::target_fields(planner_node(&te)).0;
                if c.mode == 3 {
                    return crate::plan::bridge::pg::copy_object(unsafe {
                        sift_pg_base::pg::borrow::PgRef::from_raw(res)
                    });
                }
                let (inner_r, res_r) = unsafe { (PgRef::from_raw(c.inner.cast()), PgRef::from_raw(res.cast())) };
                let (res2, base) = resolve_subquery(inner_r, res_r)?;
                if res2.is_none() {
                    c.ok = false;
                    return Ok(0);
                }
                let base_plan = join_host::structs::tail::plan_state(base.and_then(PgRef::cast))?.1;
                let scanrelid = join_host::structs::tail::scan(planner_node(&base_plan))?.1 as u32;
                let mut rn = RewriteCtx::empty(0, scanrelid);
                let out = rewrite_expr(u64_p(res2.as_ptr()), &mut rn)?;
                c.ok = rn.ok;
                return Ok(out);
            }
            let (nv, valid) = rewrite_var_rule(c.mode, va.0, c.rti, va.3, va.1, OUTER_VAR, INNER_VAR, INDEX_VAR);
            c.ok &= valid;
            return join_host::complex::copy_var_with_varno(
                crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&crate::pg::node_ptr(n))),
                u64::from(nv),
                u64::from(c.mode == 0),
                u64::from(c.mode != 0),
            )
            .map(|v| u64_p(v[0]));
        }
        if c.mode != 3 && tag == 3 {
            let p35 = join_host::structs::parameter(n, None)?;
            let pkind = (p35[0] & 0xffff_ffff) as u32;
            let pid = (p35[0] >> 32) as i32;
            let mut pnos = [0i32; 64];
            let p_iter = client::list_ptrs(c.params.cast());
            let np_all = p_iter.len().min(64);
            for (slot, nlp) in pnos[..np_all].iter_mut().zip(p_iter) {
                *slot = join_host::structs::tail::nestloop_param(planner_node(&nlp))?.0 as c_int;
            }
            if c.mode == 0 || c.mode == 4 {
                c.ok = false;
                return Ok(0);
            }
            let Some(npid) = rewrite_param_rule(c.mode, pkind == 0, pkind == 1, pid, &pnos[..np_all]) else {
                c.ok = false;
                return Ok(0);
            };
            return join_host::complex::copy_param_with_id(
                crate::pg::opt_abi(crate::pg::planner_node::<sift_pg_sys::pg::Node>(&crate::pg::node_ptr(n))),
                npid as i64 as u64,
            )
            .map(|v| u64_p(v[0]));
        }
        if c.mode != 3 && (tag == 8 || tag == 9 || (c.mode != 0 && tag == 10) || (c.mode == 2 && tag == 30)) {
            c.ok = false;
            return Ok(0);
        }
        join_host::mutate_expr(n, c)
    }
}
fn plain_projection(plan: PgRef<'_, sys::Node>) -> Result<bool, SiftError> {
    let tl = join_host::structs::tail::plan(planner_node(&plan.as_ptr().cast()))?.1;
    for te in unsafe { PgListRef::<sys::Node>::from_raw(tl.cast()) }.iter().flatten() {
        let expr = join_host::structs::target_fields(planner_node(&te.as_ptr().cast())).0;
        let tag = join_host::jpg_node_tag(expr)? as u32;
        if tag != 1 && tag != 2 {
            return Ok(false);
        }
    }
    Ok(true)
}
fn resolve_subquery<'pg>(
    mut ps_r: Option<PgRef<'pg, sys::Node>>,
    e_r: Option<PgRef<'pg, sys::Node>>,
) -> Result<(crate::pg::NodeOpt<'pg>, Option<PgRef<'pg, sys::Node>>), SiftError> {
    let mut cur = match e_r {
        Some(e) => crate::plan::bridge::pg::copy_object(crate::pg::opt_abi(Some(e)))?,
        None => 0,
    };
    while let Some(pr) = ps_r {
        let ps: *mut PgNode = pr.as_ptr().cast();
        let ps82 = join_host::structs::tail::plan_state(planner_node(&ps))?;
        let is_subq = ((ps82.0 >> 16) & 1) != 0;
        if !is_subq {
            break;
        }
        let sub = join_host::structs::tail::state_children(planner_node(&ps))?[2];
        let plan = ps82.1;
        let p78 = join_host::structs::tail::plan(planner_node(&plan))?;
        let p79 = join_host::structs::tail::plan_children(planner_node(&plan))?;
        let ps_subplan = join_host::structs::tail::state_exprs(planner_node(&ps), 0)?[0];
        let (plan_r, sub_r, sub_tl_l) = unsafe {
            let sub_tl = if !sub.is_null() && cur != 0 {
                let sub_plan =
                    join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(sub.cast()))?.1;
                Some(PgListRef::from_raw(
                    join_host::structs::tail::plan(sift_pg_base::pg::borrow::PgRef::from_raw(sub_plan.cast()))?
                        .1
                        .cast(),
                ))
            } else {
                None
            };
            (PgRef::from_raw(plan.cast()), PgRef::from_raw(sub.cast()), sub_tl)
        };
        let Some(plan_r) = plan_r else {
            return Ok((None, None));
        };
        if !plain_projection(plan_r)?
            || !p78.2.is_null()
            || !p79[1].is_null()
            || !ps_subplan.is_null()
            || sub_r.is_none()
        {
            return Ok((None, None));
        }
        if cur != 0 {
            let rti = join_host::structs::tail::scan(planner_node(&plan))?.1 as u32;
            let mut c = RewriteCtx::new(3, rti, None, sub_tl_l, None);
            cur = rewrite_expr(cur, &mut c)?;
            if !c.ok {
                return Ok((None, None));
            }
        }
        ps_r = sub_r;
    }
    Ok((unsafe { PgRef::from_raw(crate::pg::node_ptr(cur)) }, ps_r))
}
struct CanonCtx {
    params: u64,
    cte_params: u64,
}
fn canon_node(buf: &mut String, n: u64, c: &mut RewriteCtx) -> Result<bool, SiftError> {
    let canon = rewrite_expr(n, c)?;
    if !c.ok || crate::ile::util::packed_expr_matches(crate::pg::planner_node(&crate::pg::node_ptr(n)), false)? {
        return Ok(false);
    }
    let s = pg_node_to_string(canon)?;
    buf.push(':');
    buf.push_str(&s);
    Ok(true)
}
fn canon_projection(buf: &mut String, plan: PgRef<'_, sys::Node>, c: &mut RewriteCtx) -> Result<bool, SiftError> {
    let tl = join_host::structs::tail::plan(planner_node(&plan.as_ptr().cast()))?.1;
    if join_host::returns_set(tl)? != 0 {
        return Ok(false);
    }
    for te in unsafe { PgListRef::<sys::Node>::from_raw(tl.cast()) }.iter().flatten() {
        let t40 = join_host::structs::target_fields(planner_node(&te.as_ptr().cast()));
        let _ = write!(buf, ":{}", t40.1 as i64 as i32);
        if !canon_node(buf, u64_p(t40.0), c)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn cb_walk_unsafe_private(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let tag = join_host::jpg_node_tag(crate::pg::node_ptr(n))? as u32;
    if matches!(tag, 36..=43) {
        return Ok(false);
    }
    if tag == 3 {
        let pkind = (join_host::structs::parameter(n, None)?[0] & 0xffff_ffff) as u32;
        return Ok(pkind != 0);
    }
    if tag == 8 || tag == 9 {
        return Ok(true);
    }
    struct PrivateWalk;
    impl crate::plan::join::pg::ExprWalk for PrivateWalk {
        fn step(&mut self, n: u64) -> Result<bool, SiftError> {
            cb_walk_unsafe_private(n)
        }
    }
    let mut hdr = PrivateWalk;
    Ok(join_host::walk_expr(n, &mut hdr)? != 0)
}
fn canon_scan(
    buf: &mut String,
    scan_r: PgRef<'_, sys::Node>,
    estate_r: PgRef<'_, sys::Node>,
    c: &mut RewriteCtx,
) -> Result<bool, SiftError> {
    let (scan, estate): (*mut PgNode, *mut PgNode) = (scan_r.as_ptr().cast(), estate_r.as_ptr().cast());
    let scanrelid = join_host::structs::tail::scan(planner_node(&scan))?.1;
    let relid = join_host::structs::tail::executor(planner_node(&estate), scanrelid)?.3 as u32;
    let _ = write!(buf, ":{relid}");
    let ptag = (join_host::structs::tail::plan(planner_node(&scan))?.0 & 0xffff) as u32;
    if ptag == 2 {
        let ix95 = join_host::structs::tail::index_scan_info(planner_node(&scan))?;
        let ix96 = join_host::structs::tail::index_order_by(planner_node(&scan))?;
        let indexid = (ix95.0 & 0xffff_ffff) as u32;
        let dir = (ix95.0 >> 32) as i32;
        let ob_ops = pg_node_to_string(ix95.1)?;
        let _ = write!(buf, ":{indexid}:{dir}:{ob_ops}");
        return Ok(canon_node(buf, ix95.2, c)?
            && canon_node(buf, ix95.3, c)?
            && canon_node(buf, ix96.0, c)?
            && canon_node(buf, ix96.1, c)?);
    }
    if ptag == 3 {
        let ix95 = join_host::structs::tail::index_only_scan_info(planner_node(&scan))?;
        let ix_ob = join_host::structs::tail::indexonlyscan_indexorderby(planner_node(&scan))?;
        let indexid = (ix95.0 & 0xffff_ffff) as u32;
        let dir = (ix95.0 >> 32) as i32;
        let _ = write!(buf, ":{indexid}:{dir}");
        return Ok(canon_node(buf, ix95.1, c)?
            && canon_node(buf, ix95.2, c)?
            && canon_node(buf, ix_ob, c)?
            && canon_node(buf, ix95.3, c)?);
    }
    Ok(true)
}
pub unsafe extern "C" fn sift_dimcache_keyed_identity(
    scan: *const PlanState,
    params: *const sift_abi::PgList,
) -> *mut c_char {
    pg_call_ret(ptr::null_mut(), || {
        let ps = scan.cast_mut();
        let prms = params.cast_mut();
        let ps82 = join_host::structs::tail::plan_state(planner_node(&ps.cast()))?;
        let p = ps82.1;
        let estate = ps82.2;
        let p78 = join_host::structs::tail::plan(planner_node(&p))?;
        let raw_tag = (p78.0 >> 32) as i32;
        let rti = join_host::structs::tail::scan(planner_node(&p))?.1 as u32;
        let uid = join_host::complex::transaction_info(0)?.1 as u32;
        let mut buf = String::new();
        let _ = write!(buf, "keyed:{uid}:{raw_tag}");
        let (p_r, estate_r, prms_list) = unsafe {
            (PgRef::from_raw(p.cast()), PgRef::from_raw(estate.cast()), PgListRef::<sys::Node>::from_raw(prms.cast()))
        };
        let (Some(p_r), Some(estate_r)) = (p_r, estate_r) else {
            return Ok(ptr::null_mut());
        };
        for nlp in prms_list.iter().flatten() {
            let pval =
                crate::pg::node_ptr(join_host::structs::tail::nestloop_param(planner_node(&nlp.as_ptr().cast()))?.1);
            let va = pg_var_info(crate::pg::planner_node(&pval))?;
            let _ = write!(buf, ":{}:{}:{}", va.2, va.4, va.5);
        }
        let mut c = RewriteCtx::new(2, rti, Some(prms_list), None, None);
        if !canon_scan(&mut buf, p_r, estate_r, &mut c)?
            || !canon_node(&mut buf, u64_p(p78.2), &mut c)?
            || !canon_projection(&mut buf, p_r, &mut c)?
        {
            return Ok(ptr::null_mut());
        }
        let Ok(cs) = CString::new(buf) else {
            return Ok(ptr::null_mut());
        };
        let dup = crate::plan::host::inlines::copy_string(cs.as_ptr() as *mut PgNode)?;
        Ok(dup.cast())
    })
}
fn canon_nest_params(
    buf: &mut String,
    params: PgListRef<'_, sift_pg_sys::pg::Node>,
    c: &mut RewriteCtx,
) -> Result<bool, SiftError> {
    let _ = write!(buf, ":{}", params.len());
    for nlp in params.iter().flatten() {
        let pval = join_host::structs::tail::nestloop_param(planner_node(&nlp.as_ptr().cast()))?.1;
        if !canon_node(buf, pval, c)? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn plan_canon_str_cx(ps_r: PgRef<'_, sys::Node>, cx: &mut CanonCtx, buf: &mut String) -> Result<bool, SiftError> {
    let ps: *mut PgNode = ps_r.as_ptr().cast();
    unsafe {
        let ps82 = join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(ps.cast()))?;
        let p = ps82.1;
        let estate = ps82.2;
        let (Some(p_r), Some(estate_r), params_l) = (
            PgRef::from_raw(p.cast()),
            PgRef::from_raw(estate.cast()),
            PgListRef::from_raw(crate::pg::node_ptr(cx.params).cast()),
        ) else {
            return Ok(false);
        };
        let p78 = join_host::structs::tail::plan(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?;
        let p79 = join_host::structs::tail::plan_children(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?;
        let ps_subplan =
            join_host::structs::tail::state_exprs(sift_pg_base::pg::borrow::PgRef::from_raw(ps.cast()), 0)?[0];
        let parallel_aware = ((p78.0 >> 16) & 1) != 0;
        if !p79[1].is_null() || !ps_subplan.is_null() || parallel_aware {
            return Ok(false);
        }
        let ptag = (p78.0 & 0xffff) as u32;
        let raw_tag = (p78.0 >> 32) as i32;
        let _ = write!(buf, "({raw_tag}");
        let mut c = RewriteCtx::new(1, 0, Some(params_l), None, None);
        let ok = match ptag {
            6 => {
                let cs81 = join_host::structs::tail::custom_scan(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?;
                if cs81.1 == 0 {
                    return Ok(false);
                }
                let st88 = join_host::structs::tail::aggregate_state(PgRef::from_raw(ps))?;
                let sp_ptr = st88[0];
                if sp_ptr.is_null() {
                    return Ok(false);
                }
                let cpriv = join_host::structs::tail::scan(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?.3;
                let cps = st88[2];
                let desc = st88[3];
                let (rows, has_prune, has_pa, has_po, topk, lock_k, par_strat, nparts, ndims) = {
                    let sp = &*sp_ptr.cast::<CSiftAggSpec>();
                    let nd = if !sp.ext.is_null() { (*sp.ext).ndims } else { 0 };
                    (
                        sp.rows,
                        !sp.prune.is_null(),
                        !sp.prune_array.is_null(),
                        !sp.prune_opt.is_null(),
                        i64::from(sp.topk),
                        i64::from(sp.lock_k),
                        sp.par_strategy,
                        sp.parts.count(),
                        nd,
                    )
                };
                let fail = u32::from(rows)
                    | (u32::from(has_prune) << 1)
                    | (u32::from(has_pa) << 2)
                    | (u32::from(has_po) << 3)
                    | (u32::from(!st88[1].is_null()) << 4)
                    | (u32::from(crate::plan::fuse::api::group_order_may_raise(&*sp_ptr.cast())?) << 5)
                    | (u32::from(cb_walk_unsafe_private(u64_p(cpriv))?) << 6)
                    | (u32::from(crate::ile::util::packed_expr_matches(crate::pg::planner_node(&cpriv), false)?) << 7);
                let ncps = client::list_length(cps.cast()) as i32;
                if !canon_agg_eligible_packed(fail, topk, lock_k, par_strat, nparts, ndims, ncps) {
                    return Ok(false);
                }
                let flags = cs81.0 as u32;
                let priv_s = pg_node_to_string(u64_p(cpriv))?;
                let ext_s = pg_node_to_string(u64_p(p79[2]))?;
                let all_s = pg_node_to_string(u64_p(p79[3]))?;
                let _ = write!(buf, ":{flags}:{priv_s}:{ext_s}:{all_s}");
                let natts =
                    (join_host::structs::tail::attribute(sift_pg_base::pg::borrow::PgRef::from_raw(desc.cast()), 0)?[3]
                        >> 32) as usize;
                for a in 0..natts {
                    let d93 = join_host::structs::tail::attribute(
                        sift_pg_base::pg::borrow::PgRef::from_raw(desc.cast()),
                        a as u64,
                    )?;
                    let _ = write!(buf, ":{}:{}:{}", d93[0] as u32, d93[1] as i64 as i32, d93[2] as u32);
                }
                for cp in PgListRef::<sys::Node>::from_raw(cps.cast()).iter().flatten().take(ncps.max(0) as usize) {
                    if !plan_canon_str_cx(cp, cx, buf)? {
                        return Ok(false);
                    }
                }
                true
            }
            7 | 8 => {
                let j95 = join_host::structs::tail::join_plan_info(PgRef::from_raw(p))?;
                let jtype = (j95.0 & 0xffff_ffff) as i32;
                let inner_unique = (j95.0 >> 32) as i32;
                let _ = write!(buf, ":{jtype}:{inner_unique}");
                let kids =
                    join_host::structs::tail::state_children(sift_pg_base::pg::borrow::PgRef::from_raw(ps.cast()))?;
                let (Some(k0), Some(k1)) = (PgRef::from_raw(kids[0].cast()), PgRef::from_raw(kids[1].cast())) else {
                    return Ok(false);
                };
                if !canon_node(buf, j95.1, &mut c)? || !plan_canon_str_cx(k0, cx, buf)? {
                    return Ok(false);
                }
                let mut inner = CanonCtx { params: cx.params, cte_params: cx.cte_params };
                if ptag == 7 {
                    let nparams = j95.2;
                    inner.params = list_concat_copy(cx.params, nparams)?;
                    let np_list = PgListRef::from_raw(crate::pg::node_ptr(nparams).cast());
                    if !canon_nest_params(buf, np_list, &mut c)? {
                        return Ok(false);
                    }
                } else {
                    let hops = pg_node_to_string(j95.2)?;
                    let hcolls = pg_node_to_string(j95.3)?;
                    let _ = write!(buf, ":{hops}:{hcolls}");
                    let hj96 = join_host::structs::tail::hash_join_keys(PgRef::from_raw(p))?;
                    if !canon_node(buf, hj96.0, &mut c)? || !canon_node(buf, hj96.1, &mut c)? {
                        return Ok(false);
                    }
                }
                let ok = plan_canon_str_cx(k1, &mut inner, buf)?;
                cx.cte_params = inner.cte_params;
                ok
            }
            9 => {
                let hkeys =
                    join_host::structs::tail::custom_scan(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?.3;
                let outer =
                    join_host::structs::tail::state_children(sift_pg_base::pg::borrow::PgRef::from_raw(ps.cast()))?[0];
                let ok = p78.2.is_null()
                    && canon_node(buf, u64_p(hkeys), &mut c)?
                    && PgRef::from_raw(outer.cast()).map_or(Ok(false), |or| plan_canon_str_cx(or, cx, buf))?;
                buf.push(')');
                return Ok(ok);
            }
            10 => {
                c.rti = join_host::structs::tail::scan(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?.1 as u32;
                let sub =
                    join_host::structs::tail::state_children(sift_pg_base::pg::borrow::PgRef::from_raw(ps.cast()))?[2];
                PgRef::from_raw(sub.cast()).map_or(Ok(false), |sr| plan_canon_str_cx(sr, cx, buf))?
            }
            11 => {
                let cte95 = join_host::structs::tail::cte_scan_info(PgRef::from_raw(p))?;
                let prod =
                    join_host::structs::tail::state_children(sift_pg_base::pg::borrow::PgRef::from_raw(ps.cast()))?[3];
                let prod_plan =
                    join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(prod.cast()))?.1;
                let prod_ext = join_host::structs::tail::plan_children(sift_pg_base::pg::borrow::PgRef::from_raw(
                    prod_plan.cast(),
                ))?[2];
                let prod_chg =
                    join_host::structs::tail::state_exprs(sift_pg_base::pg::borrow::PgRef::from_raw(prod.cast()), 1)?
                        [3];
                if !prod_ext.is_null() || !prod_chg.is_null() {
                    return Ok(false);
                }
                let cte_plan_id = cte95.0 as i64 as i32;
                let cte_param = cte95.1 as i64 as i32;
                cx.cte_params = bms_add(cx.cte_params, cte_param)?;
                let _ = write!(buf, ":{cte_plan_id}:{cte_param}");
                c.rti = join_host::structs::tail::scan(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?.1 as u32;
                true
            }
            12 => {
                c.rti = join_host::structs::tail::scan(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?.1 as u32;
                let vlists =
                    join_host::structs::tail::custom_scan(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?.3;
                canon_node(buf, u64_p(vlists), &mut c)?
            }
            1..=3 => {
                c.rti = join_host::structs::tail::scan(sift_pg_base::pg::borrow::PgRef::from_raw(p.cast()))?.1 as u32;
                canon_scan(buf, p_r, estate_r, &mut c)?
            }
            _ => return Ok(false),
        };
        let ok = ok && canon_node(buf, u64_p(p78.2), &mut c)? && canon_projection(buf, p_r, &mut c)?;
        buf.push(')');
        Ok(ok)
    }
}
fn nestloop_open(
    nls_r: PgRef<'_, sys::Node>,
    kexprs: u64,
    pexprs: u64,
) -> Result<Option<(u64, u64, String)>, SiftError> {
    let nls: *mut PgNode = nls_r.as_ptr().cast();
    unsafe {
        let nl = join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(nls.cast()))?.1;
        let kids = join_host::structs::tail::state_children(sift_pg_base::pg::borrow::PgRef::from_raw(nls.cast()))?;
        let outer = kids[0];
        let mut inner = kids[1];
        let (nl_r, inner_r) = (PgRef::from_raw(nl.cast()), PgRef::from_raw(inner.cast()));
        let mut leaf = resolve_subquery(inner_r, None)?.1.as_ptr().cast::<PgNode>();
        let nl78 = join_host::structs::tail::plan(sift_pg_base::pg::borrow::PgRef::from_raw(nl.cast()))?;
        let nl79 = join_host::structs::tail::plan_children(sift_pg_base::pg::borrow::PgRef::from_raw(nl.cast()))?;
        let nl95 = join_host::structs::tail::join_plan_info(PgRef::from_raw(nl))?;
        let nls_subplan =
            join_host::structs::tail::state_exprs(sift_pg_base::pg::borrow::PgRef::from_raw(nls.cast()), 0)?[0];
        let Some(nl_r) = nl_r else {
            return Ok(None);
        };
        if !nestloop_header_ok(
            (nl95.0 & 0xffff_ffff) as u32 == JOIN_INNER_PG,
            !nl78.2.is_null(),
            nl95.1 != 0,
            !nl79[1].is_null(),
            !nls_subplan.is_null(),
            !leaf.is_null(),
            ((nl78.0 >> 16) & 1) != 0,
            plain_projection(nl_r)?,
        ) {
            return Ok(None);
        }
        let leaf82 = join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(leaf.cast()))?;
        let limited = ((leaf82.0 >> 18) & 1) != 0;
        if limited {
            let lim_plan = leaf82.1;
            let l95 = join_host::structs::tail::limit_info(PgRef::from_raw(lim_plan))?;
            let l78 = join_host::structs::tail::plan(sift_pg_base::pg::borrow::PgRef::from_raw(lim_plan.cast()))?;
            let l79 =
                join_host::structs::tail::plan_children(sift_pg_base::pg::borrow::PgRef::from_raw(lim_plan.cast()))?;
            let leaf_subplan =
                join_host::structs::tail::state_exprs(sift_pg_base::pg::borrow::PgRef::from_raw(leaf.cast()), 0)?[0];
            let cnt = crate::pg::node_ptr(l95.0);
            let ic = !cnt.is_null() && (join_host::jpg_node_tag(cnt)? as u32) == 2;
            let (cnt_isnull, cnt_is_int8, cnt_val) = if ic {
                let c32 = join_host::structs::constant(sift_pg_base::pg::borrow::PgRef::from_raw(cnt.cast()))?;
                let ty = (c32[0] & 0xffff_ffff) as u32;
                let isnull = (c32[0] >> 32) != 0;
                (isnull, ty == OID_INT8, if !isnull && ty == OID_INT8 { c32[2] as i64 } else { 0 })
            } else {
                (false, false, 0)
            };
            if !nestloop_limit_one_ok(
                leaf == inner,
                l95.2 != 0,
                l95.1 != 0,
                ic,
                cnt_isnull,
                cnt_is_int8,
                cnt_val,
                !l78.2.is_null(),
                !l79[1].is_null(),
                !leaf_subplan.is_null(),
            ) {
                return Ok(None);
            }
            inner =
                join_host::structs::tail::state_children(sift_pg_base::pg::borrow::PgRef::from_raw(leaf.cast()))?[0];
            let (_, l2) = resolve_subquery(PgRef::from_raw(inner.cast()), None)?;
            leaf = l2.as_ptr().cast();
        }
        let (leaf_scan_ok, leaf_init, leaf_sub, leaf_par, leaf_plain) = if !leaf.is_null() {
            let lp = join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(leaf.cast()))?.1;
            let lp78 = join_host::structs::tail::plan(sift_pg_base::pg::borrow::PgRef::from_raw(lp.cast()))?;
            let lp79 = join_host::structs::tail::plan_children(sift_pg_base::pg::borrow::PgRef::from_raw(lp.cast()))?;
            let pt = (lp78.0 & 0xffff) as u32;
            (
                pt == 1 || pt == 2,
                !lp79[1].is_null(),
                !join_host::structs::tail::state_exprs(sift_pg_base::pg::borrow::PgRef::from_raw(leaf.cast()), 0)?[0]
                    .is_null(),
                ((lp78.0 >> 16) & 1) != 0,
                PgRef::from_raw(lp.cast()).map_or(Ok(false), plain_projection)?,
            )
        } else {
            (false, false, false, false, false)
        };
        if !nestloop_leaf_ok(!leaf.is_null(), leaf_scan_ok, leaf_init, leaf_sub, leaf_par, leaf_plain) {
            return Ok(None);
        }
        let mut pl = RewriteCtx::new(4, 0, None, None, PgRef::from_raw(inner.cast()));
        let key_out = rewrite_expr(kexprs, &mut pl)?;
        let pay_out = rewrite_expr(pexprs, &mut pl)?;
        if !pl.ok {
            return Ok(None);
        }
        let leaf82 = join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(leaf.cast()))?;
        let leaf_plan = leaf82.1;
        let leaf_estate = leaf82.2;
        let leaf78 = join_host::structs::tail::plan(sift_pg_base::pg::borrow::PgRef::from_raw(leaf_plan.cast()))?;
        let leaf_raw_tag = (leaf78.0 >> 32) as i32;
        let leaf_rti =
            join_host::structs::tail::scan(sift_pg_base::pg::borrow::PgRef::from_raw(leaf_plan.cast()))?.1 as u32;
        let inner_unique = (nl95.0 >> 32) as i32;
        let ext_param_s = pg_node_to_string(u64_p(nl79[2]))?;
        let mut buf = String::new();
        let _ = write!(buf, "NL:{}:{leaf_raw_tag}:{inner_unique}:{ext_param_s}", i32::from(limited));
        let mut cx = CanonCtx { params: 0, cte_params: 0 };
        let (np_list, outer_r, leaf_plan_r, leaf_estate_r) = (
            PgListRef::from_raw(crate::pg::node_ptr(nl95.2).cast()),
            PgRef::from_raw(outer.cast()),
            PgRef::from_raw(leaf_plan.cast()),
            PgRef::from_raw(leaf_estate.cast()),
        );
        let (Some(outer_r), Some(leaf_plan_r), Some(leaf_estate_r)) = (outer_r, leaf_plan_r, leaf_estate_r) else {
            return Ok(None);
        };
        let mut c = RewriteCtx::new(1, leaf_rti, Some(np_list), None, None);
        let mut oslots = RewriteCtx::empty(1, 0);
        let outer_plan =
            join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(outer.cast()))?.1;
        let outer_ext =
            join_host::structs::tail::plan_children(sift_pg_base::pg::borrow::PgRef::from_raw(outer_plan.cast()))?[2];
        let ok = canon_nest_params(&mut buf, np_list, &mut oslots)?
            && plan_canon_str_cx(outer_r, &mut cx, &mut buf)?
            && canon_scan(&mut buf, leaf_plan_r, leaf_estate_r, &mut c)?
            && canon_node(&mut buf, u64_p(leaf78.2), &mut c)?
            && bms_is_subset(u64_p(outer_ext), cx.cte_params)?
            && bms_is_subset(u64_p(nl79[2]), cx.cte_params)?;
        bms_free(cx.cte_params)?;
        if !ok {
            return Ok(None);
        }
        Ok(Some((key_out, pay_out, buf)))
    }
}
pub fn sift_agg_shared_dim_open<'pg>(
    ps_r: PgRef<'pg, sift_pg_sys::pg::PlanState>,
    xd: &CSiftAggXDim,
    sh: &CSiftStarShape,
    dim_out: &mut CSiftStarDim,
    hit_out: &mut bool,
) -> Result<Option<PgRef<'pg, CSiftAggSharedDim>>, SiftError> {
    unsafe {
        *hit_out = false;
        let ps = ps_r.as_ptr();
        let ps82 = join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(ps.cast()))?;
        let plan = ps82.1;
        let estate = ps82.2;
        let p79 = join_host::structs::tail::plan_children(sift_pg_base::pg::borrow::PgRef::from_raw(plan.cast()))?;
        let ps_sub = join_host::structs::tail::state_exprs(sift_pg_base::pg::borrow::PgRef::from_raw(ps.cast()), 0)?[0];
        if preserves_dim(sh.mode) || !p79[1].is_null() || !ps_sub.is_null() {
            return Ok(None);
        }
        let tl = join_host::structs::tail::plan(sift_pg_base::pg::borrow::PgRef::from_raw(plan.cast()))?.1;
        let mut lists = [0u64; 2];
        let mut base_ps = ptr::null_mut::<PgNode>();
        let slices: [&[i16]; 2] = [&xd.kcol[..xd.nkeys.max(0) as usize], &xd.pcol[..xd.npay.max(0) as usize]];
        let ps_n = PgRef::from_raw(ps.cast());
        for (s, cols) in slices.iter().enumerate() {
            for &col in *cols {
                let te = client::list_node(tl.cast(), (col - 1) as usize as i64).cast::<PgNode>();
                let expr = join_host::structs::target_fields(sift_pg_base::pg::borrow::PgRef::from_raw(te.cast())).0;
                let (re, b) = resolve_subquery(ps_n, PgRef::from_raw(expr.cast()))?;
                if re.is_none() || (!base_ps.is_null() && b.as_ptr() != base_ps.cast()) {
                    return Ok(None);
                }
                base_ps = b.as_ptr().cast();
                lists[s] = list_append(lists[s], u64_p(re.as_ptr()))?;
            }
        }
        if base_ps.is_null() {
            let (_, b) = resolve_subquery(ps_n, None)?;
            base_ps = b.as_ptr().cast();
        }
        if base_ps.is_null() {
            return Ok(None);
        }
        let base82 = join_host::structs::tail::plan_state(sift_pg_base::pg::borrow::PgRef::from_raw(base_ps.cast()))?;
        let is_nl = ((base82.0 >> 17) & 1) != 0;
        let (relid, sig_opt, qual, key, pay) = if is_nl {
            let Some(base_r) = PgRef::from_raw(base_ps.cast()) else {
                return Ok(None);
            };
            let Some((k, p, sig)) = nestloop_open(base_r, lists[0], lists[1])? else {
                return Ok(None);
            };
            (0u32, Some(sig), 0u64, k, crate::pg::node_ptr(p))
        } else {
            let bplan = base82.1;
            let bptag = (join_host::structs::tail::plan(sift_pg_base::pg::borrow::PgRef::from_raw(bplan.cast()))?.0
                & 0xffff) as u32;
            let bp79 =
                join_host::structs::tail::plan_children(sift_pg_base::pg::borrow::PgRef::from_raw(bplan.cast()))?;
            if !p79[2].is_null() || !bp79[1].is_null() || bptag == 3 {
                return Ok(None);
            }
            let (mut conds, mut pred) = (0u64, 0u64);
            if !sift_pg_base::pg::pg_try_call(|| {
                crate::ile::keys_src::sift_agg_plan_scan_quals(
                    base_ps.cast(),
                    (&raw mut conds).cast(),
                    (&raw mut pred).cast(),
                )
            })? {
                return Ok(None);
            }
            let rti = join_host::structs::tail::scan(sift_pg_base::pg::borrow::PgRef::from_raw(bplan.cast()))?.1 as u32;
            let mut rn = RewriteCtx::empty(0, rti);
            let q = list_concat_copy(rewrite_expr(conds, &mut rn)?, pred)?;
            let k = rewrite_expr(lists[0], &mut rn)?;
            let p = rewrite_expr(lists[1], &mut rn)?;
            let rid = join_host::structs::tail::executor(
                sift_pg_base::pg::borrow::PgRef::from_raw(estate.cast()),
                u64::from(rti),
            )?
            .3 as u32;
            let triple = join_host::complex::make_list(&[q, k, p])?[0];
            if !rn.ok || rid == 0 || crate::ile::util::packed_expr_matches(crate::pg::planner_node(&triple), false)? {
                return Ok(None);
            }
            (rid, None, q, k, crate::pg::node_ptr(p))
        };
        let qual_s = pg_node_to_string(qual)?;
        let key_s = pg_node_to_string(key)?;
        let p_iter = sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(pay.cast());
        let mut pay_owned: Vec<String> = Vec::with_capacity(p_iter.len().min(SHARED_DIM_MAX_PAY));
        for item in p_iter.take(SHARED_DIM_MAX_PAY) {
            pay_owned.push(pg_node_to_string(u64_p(item))?);
        }
        let pay_refs: Vec<&str> = pay_owned.iter().map(String::as_str).collect();
        let shape = shape_from_c(sh);
        let (mut out_id, mut is_hit) = (0u64, false);
        SHARED_DIMS.with_data(|store| {
            match store.cache.open(estate as usize, relid, sig_opt.as_deref(), &qual_s, &key_s, &pay_refs, shape) {
                SharedDimOpenResult::NotShareable => {}
                SharedDimOpenResult::Hit { id, pay_of } => {
                    if let Some(src_dim) = store.get_dim(id) {
                        sift_star_dim_view(dim_out, src_dim, sh, pay_of.as_ptr());
                        is_hit = true;
                    }
                }
                SharedDimOpenResult::Miss { id } => {
                    out_id = id;
                }
            }
        });
        *hit_out = is_hit;
        if out_id == 0 {
            return Ok(None);
        }
        let qcx = join_host::structs::tail::executor(sift_pg_base::pg::borrow::PgRef::from_raw(estate.cast()), 0)?.0;
        let cx =
            crate::plan::host::pg::create_context(qcx, c"sift agg shared dimension".as_ptr().cast())?.cast::<c_void>();
        let h_ptr = join_host::context_zero(cx.cast(), size_of::<CSiftAggSharedDim>() as u64)?;
        {
            let h = &mut *h_ptr.cast::<CSiftAggSharedDim>();
            h.id = out_id;
            h.cx = u64_p(cx);
        }
        sift_pg_base::pg::McxtRef::from_raw(cx.cast()).on_reset(shared_dim_forget, h_ptr.cast())?;
        Ok({ PgRef::from_raw(h_ptr.cast()) })
    }
}
pub fn sift_agg_shared_dim_cx(h: &CSiftAggSharedDim) -> sift_pg_base::pg::McxtRef<'_> {
    use sift_pg_base::pg::McxtOps;
    unsafe { sift_pg_base::pg::McxtRef::from_raw(crate::pg::u64_ptr(h.cx)) }
}
pub fn sift_agg_shared_dim_publish(h: &CSiftAggSharedDim, dim: &CSiftStarDim) {
    let (id, d) = (h.id, *dim);
    if id != 0 {
        SHARED_DIMS.with_data(|store| {
            if store.cache.publish(id, d.bytes) {
                store.set_dim(id, d);
            }
        });
    }
}
pub fn sift_agg_shared_dim_abort(h: &CSiftAggSharedDim) {
    unsafe {
        let cx = crate::pg::u64_ptr::<sift_abi::HostMemCtx>(h.cx);
        if !cx.is_null() {
            sift_r3_host_mcxt_delete(cx);
        }
    }
}
fn rewrite_expr(n: u64, c: &mut RewriteCtx) -> Result<u64, SiftError> {
    c.step(n)
}
fn preserves_dim(mode: u32) -> bool {
    matches!(mode, SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI)
}
