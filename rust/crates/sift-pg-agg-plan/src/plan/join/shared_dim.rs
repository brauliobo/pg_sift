use crate::hooks::sift_r3_host_mcxt_delete;
use crate::plan::consts::{
    INDEX_VAR, INNER_VAR, OID_INT8, OUTER_VAR, SAGG_J_FULL_EQUI, SAGG_J_RANGE_RIGHT,
    SAGG_J_RIGHT_ANTI, SAGG_J_RIGHT_EQUI,
};
use crate::plan::host::join as join_host;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    ExprCbHeader, bms_add, bms_free, bms_is_subset, list_append, list_concat_copy, list_len,
    list_make_ptrs, list_nth, pg_call, pg_call_ret, pg_copy_object, pg_node_tag, pg_node_to_string,
    pg_var_info,
};
use crate::plan::star::exec::sift_star_dim_view;
use core::cell::RefCell;
use core::ffi::c_void;
use core::ffi::{c_char, c_int};
use core::fmt::Write as _;
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::PlanState;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, CSiftAggXDim};
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_base::guard;
use sift_planner::join::shared_dim::{
    SHARED_DIM_MAX_KEYS, SHARED_DIM_MAX_PAY, SharedDimCache, SharedDimOpenResult, SharedDimShape,
    canon_agg_eligible_packed, nestloop_header_ok, nestloop_leaf_ok, nestloop_limit_one_ok,
    rewrite_param_rule, rewrite_var_rule,
};
use std::ffi::CString;
const JOIN_INNER_PG: u32 = 0;
struct SharedDimStore {
    cache: SharedDimCache,
    dims: Vec<(u64, CSiftStarDim)>,
}
impl SharedDimStore {
    const fn new() -> Self {
        Self {
            cache: SharedDimCache::new(),
            dims: Vec::new(),
        }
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
    static SHARED_DIMS: RefCell<SharedDimStore> = const { RefCell::new(SharedDimStore::new()) };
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
pub fn shared_dim_forget(arg: *mut CSiftAggSharedDim) {
    if arg.is_null() {
        return;
    }
    let id = unsafe { (*arg).id };
    if id != 0 {
        SHARED_DIMS.with(|cell| cell.borrow_mut().remove(id));
    }
}
#[repr(C)]
pub(crate) struct RewriteCtx {
    hdr: ExprCbHeader,
    params: *mut c_void,
    tlist: *mut c_void,
    inner: *mut c_void,
    rti: u32,
    mode: u8,
    ok: bool,
}
impl RewriteCtx {
    fn new(
        mode: u8,
        rti: u32,
        params: *mut sift_abi::PgNode,
        tlist: *mut sift_abi::PgNode,
        inner: *mut sift_abi::PgNode,
    ) -> Self {
        Self {
            hdr: ExprCbHeader {
                step: cb_mutate_rewrite_expr,
            },
            params: params.cast(),
            tlist: tlist.cast(),
            inner: inner.cast(),
            rti,
            mode,
            ok: true,
        }
    }
}
fn rewrite_expr(n: u64, c: &mut RewriteCtx) -> Result<u64, SiftError> {
    cb_mutate_rewrite_expr(ptr::from_mut(c).cast(), n)
}
pub(crate) fn cb_mutate_rewrite_expr(ctx: *mut sift_abi::PgNode, n: u64) -> Result<u64, SiftError> {
    let c = unsafe { &mut *ctx.cast::<RewriteCtx>() };
    if n == 0 || !c.ok {
        return Ok(0);
    }
    let tag = pg_node_tag(n as usize as *mut sift_abi::PgNode)?;
    if tag == 1 {
        let va = pg_var_info(n as usize as *mut sift_abi::PgNode)?;
        if c.mode >= 3 {
            let tl = if c.mode == 3 {
                c.tlist
            } else {
                let inner_plan = join_host::structs::tail::plan_state(c.inner.cast())?[1] as usize
                    as *mut sift_abi::PgNode;
                (join_host::structs::tail::plan(inner_plan)?[1] as usize as *mut sift_abi::PgNode)
                    .cast()
            };
            let matched = if c.mode == 3 {
                va.3 == 0 && va.0 == c.rti
            } else {
                va.0 == INNER_VAR
            };
            if !matched {
                return pg_copy_object(n as usize as *mut sift_abi::PgNode);
            }
            let tlen = list_len(tl.cast())? as i32;
            if va.1 < 1 || i32::from(va.1) > tlen {
                c.ok = false;
                return Ok(0);
            }
            let te = list_nth(tl.cast(), (va.1 - 1) as usize)?.cast::<c_void>();
            let res = join_host::structs::target(te.cast())?[0] as usize as *mut sift_abi::PgNode;
            if c.mode == 3 {
                return pg_copy_object(res);
            }
            let (res2, base) = resolve_subquery(c.inner.cast(), res)?;
            if res2.is_null() {
                c.ok = false;
                return Ok(0);
            }
            let base_plan =
                join_host::structs::tail::plan_state(base)?[1] as usize as *mut sift_abi::PgNode;
            let scanrelid = join_host::structs::tail::scan(base_plan)?[1] as u32;
            let mut rn = RewriteCtx::new(
                0,
                scanrelid,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            let out = rewrite_expr(u64_p(res2), &mut rn)?;
            c.ok = rn.ok;
            return Ok(out);
        }
        let (nv, valid) = rewrite_var_rule(sift_planner::join::shared_dim::RewriteVarRuleArgs {
            mode: c.mode,
            varno: va.0,
            rti: c.rti,
            varlevelsup: va.3,
            varattno: va.1,
            outer_var: OUTER_VAR,
            inner_var: INNER_VAR,
            index_var: INDEX_VAR,
        });
        c.ok &= valid;
        return join_host::complex::copy_var_with_varno(
            n as usize as *mut sift_abi::PgNode,
            u64::from(nv),
            u64::from(c.mode == 0),
            u64::from(c.mode != 0),
        )
        .map(|v| u64_p(v[0]));
    }
    if c.mode != 3 && tag == 3 {
        let p35 = join_host::structs::parameter(n, ptr::null_mut())?;
        let pkind = (p35[0] & 0xffff_ffff) as u32;
        let pid = (p35[0] >> 32) as i32;
        let mut pnos = [0i32; 64];
        let np_all = list_len(c.params.cast())?.min(64);
        for (i, slot) in pnos.iter_mut().take(np_all).enumerate() {
            let nlp = list_nth(c.params.cast(), i)?.cast::<c_void>();
            *slot = join_host::structs::tail::nestloop_param(nlp.cast())?.0 as c_int;
        }
        if c.mode == 0 || c.mode == 4 {
            c.ok = false;
            return Ok(0);
        }
        let Some(npid) = rewrite_param_rule(c.mode, pkind == 0, pkind == 1, pid, &pnos[..np_all])
        else {
            c.ok = false;
            return Ok(0);
        };
        return join_host::complex::copy_param_with_id(
            n as usize as *mut sift_abi::PgNode,
            npid as i64 as u64,
        )
        .map(|v| u64_p(v[0]));
    }
    if c.mode != 3
        && (tag == 8 || tag == 9 || (c.mode != 0 && tag == 10) || (c.mode == 2 && tag == 30))
    {
        c.ok = false;
        return Ok(0);
    }
    join_host::mutate(n, ctx.cast(), 0, &[]).map(|v| v[0])
}
fn plain_projection(plan: *mut sift_abi::PgNode) -> Result<bool, SiftError> {
    let tl = join_host::structs::tail::plan(plan)?[1] as usize as *mut sift_abi::PgNode;
    let n = list_len(tl.cast())?;
    for i in 0..n {
        let te = list_nth(tl.cast(), i)?.cast::<c_void>();
        let expr = join_host::structs::target(te.cast())?[0] as usize as *mut sift_abi::PgNode;
        let tag = pg_node_tag(expr)?;
        if tag != 1 && tag != 2 {
            return Ok(false);
        }
    }
    Ok(true)
}
fn resolve_subquery(
    mut ps: *mut sift_abi::PgNode,
    e: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut cur = if !e.is_null() { pg_copy_object(e)? } else { 0 };
    while !ps.is_null() {
        let ps82 = join_host::structs::tail::plan_state(ps)?;
        let is_subq = ((ps82[0] >> 16) & 1) != 0;
        if !is_subq {
            break;
        }
        let sub = join_host::structs::tail::state_children(ps)?[2];
        let plan = ps82[1] as usize as *mut sift_abi::PgNode;
        let p78 = join_host::structs::tail::plan(plan)?;
        let p79 = join_host::structs::tail::plan_children(plan)?;
        let ps_subplan = join_host::structs::tail::state_exprs(ps, 0)?[0];
        if !plain_projection(plan)?
            || p78[2] != 0
            || p79[1] != 0
            || !ps_subplan.is_null()
            || sub.is_null()
        {
            return Ok((
                ptr::null_mut::<sift_abi::PgNode>().cast(),
                ptr::null_mut::<sift_abi::PgNode>().cast(),
            ));
        }
        if cur != 0 {
            let sub_plan =
                join_host::structs::tail::plan_state(sub)?[1] as usize as *mut sift_abi::PgNode;
            let sub_tl =
                join_host::structs::tail::plan(sub_plan)?[1] as usize as *mut sift_abi::PgNode;
            let rti = join_host::structs::tail::scan(plan)?[1] as u32;
            let mut c = RewriteCtx::new(3, rti, ptr::null_mut(), sub_tl, ptr::null_mut());
            cur = rewrite_expr(cur, &mut c)?;
            if !c.ok {
                return Ok((
                    ptr::null_mut::<sift_abi::PgNode>().cast(),
                    ptr::null_mut::<sift_abi::PgNode>().cast(),
                ));
            }
        }
        ps = sub;
    }
    Ok((cur as usize as *mut sift_abi::PgNode, ps))
}
struct CanonCtx {
    params: u64,
    cte_params: u64,
}
fn canon_node(buf: &mut String, n: u64, c: &mut RewriteCtx) -> Result<bool, SiftError> {
    let canon = rewrite_expr(n, c)?;
    if !c.ok || join_host::ext::session_dependent(n as usize as *mut sift_abi::PgNode)? != 0 {
        return Ok(false);
    }
    let s = pg_node_to_string(canon)?;
    buf.push(':');
    buf.push_str(&s);
    Ok(true)
}
fn canon_projection(
    buf: &mut String,
    plan: *mut sift_abi::PgNode,
    c: &mut RewriteCtx,
) -> Result<bool, SiftError> {
    let tl = join_host::structs::tail::plan(plan)?[1] as usize as *mut sift_abi::PgNode;
    if join_host::returns_set(tl)? != 0 {
        return Ok(false);
    }
    let n = list_len(tl.cast())?;
    for i in 0..n {
        let te = list_nth(tl.cast(), i)?.cast::<c_void>();
        let t40 = join_host::structs::target(te.cast())?;
        let _ = write!(buf, ":{}", t40[1] as i64 as i32);
        if !canon_node(buf, t40[0], c)? {
            return Ok(false);
        }
    }
    Ok(true)
}
pub fn cb_walk_unsafe_private(n: u64) -> Result<bool, SiftError> {
    if n == 0 {
        return Ok(false);
    }
    let tag = pg_node_tag(n as usize as *mut sift_abi::PgNode)?;
    if matches!(tag, 36..=43) {
        return Ok(false);
    }
    if tag == 3 {
        let pkind = (join_host::structs::parameter(n, ptr::null_mut())?[0] & 0xffff_ffff) as u32;
        return Ok(pkind != 0);
    }
    if tag == 8 || tag == 9 {
        return Ok(true);
    }
    let mut hdr = ExprCbHeader {
        step: |_, n| cb_walk_unsafe_private(n).map(u64::from),
    };
    Ok(join_host::mutate(n, (&raw mut hdr).cast(), 1, &[])?[0] != 0)
}
fn canon_scan(
    buf: &mut String,
    scan: *mut sift_abi::PgNode,
    estate: u64,
    c: &mut RewriteCtx,
) -> Result<bool, SiftError> {
    let scanrelid = join_host::structs::tail::scan(scan)?[1];
    let relid =
        join_host::structs::tail::executor(estate as usize as *mut sift_abi::PgNode, scanrelid)?[3]
            as u32;
    let _ = write!(buf, ":{relid}");
    let ptag = (join_host::structs::tail::plan(scan)?[0] & 0xffff) as u32;
    if ptag == 2 {
        let ix95 = join_host::structs::tail::index_scan_info(scan)?;
        let ix96 = join_host::structs::tail::index_order_by(scan)?;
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
        let ix95 = join_host::structs::tail::index_only_scan_info(scan)?;
        let ix_ob = join_host::structs::tail::indexonlyscan_indexorderby(scan)?;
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
pub extern "C" fn sift_dimcache_keyed_identity(
    scan: *const PlanState,
    params: *const sift_abi::PgList,
) -> *mut c_char {
    pg_call_ret(ptr::null_mut(), || {
        let ps = scan.cast_mut();
        let prms = params.cast_mut();
        let ps82 = join_host::structs::tail::plan_state(ps.cast())?;
        let p = ps82[1] as usize as *mut sift_abi::PgNode;
        let estate = ps82[2];
        let p78 = join_host::structs::tail::plan(p)?;
        let raw_tag = (p78[0] >> 32) as i32;
        let rti = join_host::structs::tail::scan(p)?[1] as u32;
        let uid = join_host::complex::transaction_info(0)?.1 as u32;
        let mut buf = String::new();
        let _ = write!(buf, "keyed:{uid}:{raw_tag}");
        let np = list_len(prms.cast())?;
        for i in 0..np {
            let nlp = list_nth(prms.cast(), i)?.cast::<c_void>();
            let pval = join_host::structs::tail::nestloop_param(nlp.cast())?.1 as usize
                as *mut sift_abi::PgNode;
            let va = pg_var_info(pval)?;
            let _ = write!(buf, ":{}:{}:{}", va.2, va.4, va.5);
        }
        let mut c = RewriteCtx::new(2, rti, prms.cast(), ptr::null_mut(), ptr::null_mut());
        if !canon_scan(&mut buf, p, estate, &mut c)?
            || !canon_node(&mut buf, p78[2], &mut c)?
            || !canon_projection(&mut buf, p, &mut c)?
        {
            return Ok(ptr::null_mut());
        }
        let Ok(cs) = CString::new(buf) else {
            return Ok(ptr::null_mut());
        };
        let dup = join_host::memory_copy_string(cs.as_ptr().cast_mut().cast())?;
        Ok(dup.cast())
    })
}
fn canon_nest_params(
    buf: &mut String,
    params: *mut sift_abi::PgNode,
    c: &mut RewriteCtx,
) -> Result<bool, SiftError> {
    let n = list_len(params.cast())?;
    let _ = write!(buf, ":{n}");
    for i in 0..n {
        let nlp = list_nth(params.cast(), i)?.cast::<c_void>();
        let pval = join_host::structs::tail::nestloop_param(nlp.cast())?.1;
        if !canon_node(buf, pval, c)? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn plan_canon_str_cx(
    ps: *mut sift_abi::PgNode,
    cx: &mut CanonCtx,
    buf: &mut String,
) -> Result<bool, SiftError> {
    let ps82 = join_host::structs::tail::plan_state(ps)?;
    let p = ps82[1] as usize as *mut sift_abi::PgNode;
    let estate = ps82[2];
    let p78 = join_host::structs::tail::plan(p)?;
    let p79 = join_host::structs::tail::plan_children(p)?;
    let ps_subplan = join_host::structs::tail::state_exprs(ps, 0)?[0];
    let parallel_aware = ((p78[0] >> 16) & 1) != 0;
    if p79[1] != 0 || !ps_subplan.is_null() || parallel_aware {
        return Ok(false);
    }
    let ptag = (p78[0] & 0xffff) as u32;
    let raw_tag = (p78[0] >> 32) as i32;
    let _ = write!(buf, "({raw_tag}");
    let mut c = RewriteCtx::new(
        1,
        0,
        cx.params as usize as *mut sift_abi::PgNode,
        ptr::null_mut(),
        ptr::null_mut(),
    );
    let ok = match ptag {
        6 => {
            let cs81 = join_host::structs::tail::custom_scan(p)?;
            if cs81[1] == 0 {
                return Ok(false);
            }
            let st88 = join_host::structs::tail::aggregate_state(ps)?;
            let sp_ptr = st88[0];
            if sp_ptr.is_null() {
                return Ok(false);
            }
            let cpriv = join_host::structs::tail::scan(p)?[3];
            let cps = st88[2];
            let desc = st88[3];
            let (rows, has_prune, has_pa, has_po, topk, lock_k, par_strat, nparts, ndims) = unsafe {
                let sp = &*sp_ptr.cast::<CSiftAggSpec>();
                let nd = if !sp.ext.is_null() {
                    (*sp.ext).ndims
                } else {
                    0
                };
                (
                    sp.rows,
                    !sp.prune.is_null(),
                    !sp.prune_array.is_null(),
                    !sp.prune_opt.is_null(),
                    i64::from(sp.topk),
                    i64::from(sp.lock_k),
                    sp.par_strategy,
                    sp.nparts,
                    nd,
                )
            };
            let fail = u32::from(rows)
                | (u32::from(has_prune) << 1)
                | (u32::from(has_pa) << 2)
                | (u32::from(has_po) << 3)
                | (u32::from(!st88[1].is_null()) << 4)
                | (u32::from(
                    join_host::ext::aggregate_errors(ptr::null_mut(), sp_ptr, ptr::null_mut())?[1]
                        != 0,
                ) << 5)
                | (u32::from(cb_walk_unsafe_private(cpriv)?) << 6)
                | (u32::from(
                    join_host::ext::session_dependent(cpriv as usize as *mut sift_abi::PgNode)?
                        != 0,
                ) << 7);
            let ncps = list_len(cps.cast())? as i32;
            if !canon_agg_eligible_packed(fail, topk, lock_k, par_strat, nparts, ndims, ncps) {
                return Ok(false);
            }
            let flags = cs81[0] as u32;
            let priv_s = pg_node_to_string(cpriv)?;
            let ext_s = pg_node_to_string(p79[2])?;
            let all_s = pg_node_to_string(p79[3])?;
            let _ = write!(buf, ":{flags}:{priv_s}:{ext_s}:{all_s}");
            let natts = (join_host::structs::tail::attribute(desc, 0)?[3] >> 32) as usize;
            for a in 0..natts {
                let d93 = join_host::structs::tail::attribute(desc, a as u64)?;
                let _ = write!(
                    buf,
                    ":{}:{}:{}",
                    d93[0] as u32, d93[1] as i64 as i32, d93[2] as u32
                );
            }
            for i in 0..(ncps as usize) {
                if !plan_canon_str_cx(list_nth(cps.cast(), i)?.cast(), cx, buf)? {
                    return Ok(false);
                }
            }
            true
        }
        7 | 8 => {
            let j95 = join_host::structs::tail::join_plan_info(p)?;
            let jtype = (j95.0 & 0xffff_ffff) as i32;
            let inner_unique = (j95.0 >> 32) as i32;
            let _ = write!(buf, ":{jtype}:{inner_unique}");
            let kids = join_host::structs::tail::state_children(ps)?;
            if !canon_node(buf, j95.1, &mut c)? || !plan_canon_str_cx(kids[0], cx, buf)? {
                return Ok(false);
            }
            let mut inner = CanonCtx {
                params: cx.params,
                cte_params: cx.cte_params,
            };
            if ptag == 7 {
                let nparams = j95.2;
                inner.params = list_concat_copy(cx.params, nparams)?;
                if !canon_nest_params(buf, nparams as usize as *mut sift_abi::PgNode, &mut c)? {
                    return Ok(false);
                }
            } else {
                let hops = pg_node_to_string(j95.2)?;
                let hcolls = pg_node_to_string(j95.3)?;
                let _ = write!(buf, ":{hops}:{hcolls}");
                let hj96 = join_host::structs::tail::hash_join_keys(p)?;
                if !canon_node(buf, hj96.0, &mut c)? || !canon_node(buf, hj96.1, &mut c)? {
                    return Ok(false);
                }
            }
            let ok = plan_canon_str_cx(kids[1], &mut inner, buf)?;
            cx.cte_params = inner.cte_params;
            ok
        }
        9 => {
            let hkeys = join_host::structs::tail::custom_scan(p)?[3];
            let outer = join_host::structs::tail::state_children(ps)?[0];
            let ok = p78[2] == 0
                && canon_node(buf, hkeys, &mut c)?
                && plan_canon_str_cx(outer, cx, buf)?;
            buf.push(')');
            return Ok(ok);
        }
        10 => {
            c.rti = join_host::structs::tail::scan(p)?[1] as u32;
            let sub = join_host::structs::tail::state_children(ps)?[2];
            plan_canon_str_cx(sub, cx, buf)?
        }
        11 => {
            let cte95 = join_host::structs::tail::cte_scan_info(p)?;
            let prod = join_host::structs::tail::state_children(ps)?[3];
            let prod_plan =
                join_host::structs::tail::plan_state(prod)?[1] as usize as *mut sift_abi::PgNode;
            let prod_ext = join_host::structs::tail::plan_children(prod_plan)?[2];
            let prod_chg = join_host::structs::tail::state_exprs(prod, 1)?[3];
            if prod_ext != 0 || !prod_chg.is_null() {
                return Ok(false);
            }
            let cte_plan_id = cte95.0 as i64 as i32;
            let cte_param = cte95.1 as i64 as i32;
            cx.cte_params = bms_add(cx.cte_params, cte_param)?;
            let _ = write!(buf, ":{cte_plan_id}:{cte_param}");
            c.rti = join_host::structs::tail::scan(p)?[1] as u32;
            true
        }
        12 => {
            c.rti = join_host::structs::tail::scan(p)?[1] as u32;
            let vlists = join_host::structs::tail::custom_scan(p)?[3];
            canon_node(buf, vlists, &mut c)?
        }
        1..=3 => {
            c.rti = join_host::structs::tail::scan(p)?[1] as u32;
            canon_scan(buf, p, estate, &mut c)?
        }
        _ => return Ok(false),
    };
    let ok = ok && canon_node(buf, p78[2], &mut c)? && canon_projection(buf, p, &mut c)?;
    buf.push(')');
    Ok(ok)
}
fn nestloop_open(
    nls: *mut sift_abi::PgNode,
    kexprs: u64,
    pexprs: u64,
) -> Result<Option<(u64, u64, String)>, SiftError> {
    let nl = join_host::structs::tail::plan_state(nls)?[1] as usize as *mut sift_abi::PgNode;
    let kids = join_host::structs::tail::state_children(nls)?;
    let outer = kids[0];
    let mut inner = kids[1];
    let (_, mut leaf) = resolve_subquery(inner, ptr::null_mut())?;
    let nl78 = join_host::structs::tail::plan(nl)?;
    let nl79 = join_host::structs::tail::plan_children(nl)?;
    let nl95 = join_host::structs::tail::join_plan_info(nl)?;
    let nls_subplan = join_host::structs::tail::state_exprs(nls, 0)?[0];
    if !nestloop_header_ok(sift_planner::join::shared_dim::NestloopHeaderOkArgs {
        is_inner_join: (nl95.0 & 0xffff_ffff) as u32 == JOIN_INNER_PG,
        has_qual: nl78[2] != 0,
        has_joinqual: nl95.1 != 0,
        has_initplan: nl79[1] != 0,
        has_subplan: !nls_subplan.is_null(),
        has_leaf: !leaf.is_null(),
        parallel_aware: ((nl78[0] >> 16) & 1) != 0,
        plain_proj: plain_projection(nl)?,
    }) {
        return Ok(None);
    }
    let leaf82 = join_host::structs::tail::plan_state(leaf)?;
    let limited = ((leaf82[0] >> 18) & 1) != 0;
    if limited {
        let lim_plan = leaf82[1] as usize as *mut sift_abi::PgNode;
        let l95 = join_host::structs::tail::limit_info(lim_plan)?;
        let l78 = join_host::structs::tail::plan(lim_plan)?;
        let l79 = join_host::structs::tail::plan_children(lim_plan)?;
        let leaf_subplan = join_host::structs::tail::state_exprs(leaf, 0)?[0];
        let cnt = l95.0 as usize as *mut sift_abi::PgNode;
        let ic = !cnt.is_null() && pg_node_tag(cnt)? == 2;
        let (cnt_isnull, cnt_is_int8, cnt_val) = if ic {
            let c32 = join_host::structs::constant(cnt)?;
            let ty = (c32[0] & 0xffff_ffff) as u32;
            let isnull = (c32[0] >> 32) != 0;
            (
                isnull,
                ty == OID_INT8,
                if !isnull && ty == OID_INT8 {
                    c32[2] as i64
                } else {
                    0
                },
            )
        } else {
            (false, false, 0)
        };
        if !nestloop_limit_one_ok(sift_planner::join::shared_dim::NestloopLimitOneOkArgs {
            leaf_eq_inner: leaf == inner,
            is_limit_count: l95.2 != 0,
            has_offset: l95.1 != 0,
            count_is_const: ic,
            count_is_null: cnt_isnull,
            count_is_int8: cnt_is_int8,
            count_val: cnt_val,
            has_qual: l78[2] != 0,
            has_initplan: l79[1] != 0,
            has_subplan: !leaf_subplan.is_null(),
        }) {
            return Ok(None);
        }
        inner = join_host::structs::tail::state_children(leaf)?[0];
        let (_, l2) = resolve_subquery(inner, ptr::null_mut())?;
        leaf = l2;
    }
    let (leaf_scan_ok, leaf_init, leaf_sub, leaf_par, leaf_plain) = if !leaf.is_null() {
        let lp = join_host::structs::tail::plan_state(leaf)?[1] as usize as *mut sift_abi::PgNode;
        let lp78 = join_host::structs::tail::plan(lp)?;
        let lp79 = join_host::structs::tail::plan_children(lp)?;
        let pt = (lp78[0] & 0xffff) as u32;
        (
            pt == 1 || pt == 2,
            lp79[1] != 0,
            !join_host::structs::tail::state_exprs(leaf, 0)?[0].is_null(),
            ((lp78[0] >> 16) & 1) != 0,
            plain_projection(lp)?,
        )
    } else {
        (false, false, false, false, false)
    };
    if !nestloop_leaf_ok(
        !leaf.is_null(),
        leaf_scan_ok,
        leaf_init,
        leaf_sub,
        leaf_par,
        leaf_plain,
    ) {
        return Ok(None);
    }
    let mut pl = RewriteCtx::new(4, 0, ptr::null_mut(), ptr::null_mut(), inner);
    let key_out = rewrite_expr(kexprs, &mut pl)?;
    let pay_out = rewrite_expr(pexprs, &mut pl)?;
    if !pl.ok {
        return Ok(None);
    }
    let leaf82 = join_host::structs::tail::plan_state(leaf)?;
    let leaf_plan = leaf82[1] as usize as *mut sift_abi::PgNode;
    let leaf_estate = leaf82[2];
    let leaf78 = join_host::structs::tail::plan(leaf_plan)?;
    let leaf_raw_tag = (leaf78[0] >> 32) as i32;
    let leaf_rti = join_host::structs::tail::scan(leaf_plan)?[1] as u32;
    let inner_unique = (nl95.0 >> 32) as i32;
    let ext_param_s = pg_node_to_string(nl79[2])?;
    let mut buf = String::new();
    let _ = write!(
        buf,
        "NL:{}:{leaf_raw_tag}:{inner_unique}:{ext_param_s}",
        i32::from(limited)
    );
    let mut cx = CanonCtx {
        params: 0,
        cte_params: 0,
    };
    let mut c = RewriteCtx::new(
        1,
        leaf_rti,
        nl95.2 as usize as *mut sift_abi::PgNode,
        ptr::null_mut(),
        ptr::null_mut(),
    );
    let mut oslots = RewriteCtx::new(1, 0, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
    let outer_plan =
        join_host::structs::tail::plan_state(outer)?[1] as usize as *mut sift_abi::PgNode;
    let outer_ext = join_host::structs::tail::plan_children(outer_plan)?[2];
    let ok = canon_nest_params(
        &mut buf,
        nl95.2 as usize as *mut sift_abi::PgNode,
        &mut oslots,
    )? && plan_canon_str_cx(outer, &mut cx, &mut buf)?
        && canon_scan(&mut buf, leaf_plan, leaf_estate, &mut c)?
        && canon_node(&mut buf, leaf78[2], &mut c)?
        && bms_is_subset(outer_ext, cx.cte_params)?
        && bms_is_subset(nl79[2], cx.cte_params)?;
    bms_free(cx.cte_params)?;
    if !ok {
        return Ok(None);
    }
    Ok(Some((key_out, pay_out, buf)))
}
fn preserves_dim(mode: u32) -> bool {
    matches!(
        mode,
        SAGG_J_RIGHT_EQUI | SAGG_J_FULL_EQUI | SAGG_J_RANGE_RIGHT | SAGG_J_RIGHT_ANTI
    )
}
pub extern "C" fn sift_agg_shared_dim_open(
    ps_ptr: *const sift_abi::handles::PlanState,
    xd_ptr: *const CSiftAggXDim,
    sh_ptr: *const CSiftStarShape,
    dim_out: *mut CSiftStarDim,
    hit_out: *mut bool,
) -> *mut CSiftAggSharedDim {
    unsafe {
        pg_call_ret(ptr::null_mut(), || {
            guard::write_opt(hit_out, false);
            if ps_ptr.is_null() || xd_ptr.is_null() || sh_ptr.is_null() || dim_out.is_null() {
                return Ok(ptr::null_mut());
            }
            let (xd, sh) = (&*xd_ptr, &*sh_ptr);
            let ps = ps_ptr.cast_mut();
            let ps82 = join_host::structs::tail::plan_state(ps.cast())?;
            let plan = ps82[1] as usize as *mut sift_abi::PgNode;
            let estate = ps82[2];
            let p79 = join_host::structs::tail::plan_children(plan)?;
            let ps_sub = join_host::structs::tail::state_exprs(ps.cast(), 0)?[0];
            if preserves_dim(sh.mode) || p79[1] != 0 || !ps_sub.is_null() {
                return Ok(ptr::null_mut());
            }
            let tl = join_host::structs::tail::plan(plan)?[1] as usize as *mut sift_abi::PgNode;
            let mut lists = [0u64; 2];
            let mut base_ps = ptr::null_mut::<sift_abi::PgNode>();
            let slices: [&[i16]; 2] = [
                &xd.kcol[..xd.nkeys.max(0) as usize],
                &xd.pcol[..xd.npay.max(0) as usize],
            ];
            for (s, cols) in slices.iter().enumerate() {
                for &col in *cols {
                    let te = list_nth(tl.cast(), (col - 1) as usize)?.cast::<c_void>();
                    let expr =
                        join_host::structs::target(te.cast())?[0] as usize as *mut sift_abi::PgNode;
                    let (re, b) = resolve_subquery(ps.cast(), expr)?;
                    if re.is_null() || (!base_ps.is_null() && b != base_ps.cast()) {
                        return Ok(ptr::null_mut());
                    }
                    base_ps = b.cast();
                    lists[s] = list_append(lists[s], u64_p(re))?;
                }
            }
            if base_ps.is_null() {
                let (_, b) = resolve_subquery(ps.cast(), ptr::null_mut())?;
                base_ps = b.cast();
            }
            if base_ps.is_null() {
                return Ok(ptr::null_mut());
            }
            let base82 = join_host::structs::tail::plan_state(base_ps.cast())?;
            let is_nl = ((base82[0] >> 17) & 1) != 0;
            let (relid, sig_opt, qual, key, pay) = if is_nl {
                let Some((k, p, sig)) = nestloop_open(base_ps.cast(), lists[0], lists[1])? else {
                    return Ok(ptr::null_mut());
                };
                (
                    0u32,
                    Some(sig),
                    0u64,
                    k,
                    p as usize as *mut sift_abi::PgNode,
                )
            } else {
                let bplan = base82[1] as usize as *mut sift_abi::PgNode;
                let bptag = (join_host::structs::tail::plan(bplan)?[0] & 0xffff) as u32;
                let bp79 = join_host::structs::tail::plan_children(bplan)?;
                if p79[2] != 0 || bp79[1] != 0 || bptag == 3 {
                    return Ok(ptr::null_mut());
                }
                let (mut conds, mut pred) = (0u64, 0u64);
                if join_host::ext::plan_scan_quals(
                    base_ps.cast(),
                    (&raw mut conds).cast(),
                    (&raw mut pred).cast(),
                )? == 0
                {
                    return Ok(ptr::null_mut());
                }
                let rti = join_host::structs::tail::scan(bplan)?[1] as u32;
                let mut rn =
                    RewriteCtx::new(0, rti, ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
                let q = list_concat_copy(rewrite_expr(conds, &mut rn)?, pred)?;
                let k = rewrite_expr(lists[0], &mut rn)?;
                let p = rewrite_expr(lists[1], &mut rn)?;
                let rid = join_host::structs::tail::executor(
                    estate as usize as *mut sift_abi::PgNode,
                    u64::from(rti),
                )?[3] as u32;
                let triple = list_make_ptrs(&[q, k, p])?;
                if !rn.ok || rid == 0 || join_host::ext::session_dependent(triple)? != 0 {
                    return Ok(ptr::null_mut());
                }
                (rid, None, q, k, p as usize as *mut sift_abi::PgNode)
            };
            let qual_s = pg_node_to_string(qual)?;
            let key_s = pg_node_to_string(key)?;
            let npay = list_len(pay.cast())?.min(SHARED_DIM_MAX_PAY);
            let mut pay_owned: Vec<String> = Vec::with_capacity(npay);
            for i in 0..npay {
                pay_owned.push(pg_node_to_string(u64_p(list_nth(pay.cast(), i)?))?);
            }
            let pay_refs: Vec<&str> = pay_owned.iter().map(String::as_str).collect();
            let shape = shape_from_c(sh);
            let (mut out_id, mut is_hit) = (0u64, false);
            SHARED_DIMS.with(|cell| {
                let mut store = cell.borrow_mut();
                match store.cache.open(
                    estate as usize,
                    relid,
                    sig_opt.as_deref(),
                    &qual_s,
                    &key_s,
                    &pay_refs,
                    shape,
                ) {
                    SharedDimOpenResult::NotShareable => {}
                    SharedDimOpenResult::Hit { id, pay_of } => {
                        if let Some(src_dim) = store.get_dim(id) {
                            sift_star_dim_view(dim_out, src_dim, sh_ptr, pay_of.as_ptr());
                            is_hit = true;
                        }
                    }
                    SharedDimOpenResult::Miss { id } => {
                        out_id = id;
                    }
                }
            });
            guard::write_opt(hit_out, is_hit);
            if out_id == 0 {
                return Ok(ptr::null_mut());
            }
            let qcx =
                join_host::structs::tail::executor(estate as usize as *mut sift_abi::PgNode, 0)?[0]
                    as usize as *mut sift_abi::PgNode;
            let cx = join_host::create_context(
                qcx,
                c"sift agg shared dimension".as_ptr().cast_mut().cast(),
            )?
            .cast::<c_void>();
            let h_ptr = join_host::context_zero(cx.cast(), size_of::<CSiftAggSharedDim>() as u64)?;
            {
                let h = &mut *h_ptr.cast::<CSiftAggSharedDim>();
                h.id = out_id;
                h.cx = u64_p(cx);
            }
            join_host::complex::tail::release_join_on_reset(cx.cast(), h_ptr)?;
            Ok(h_ptr.cast())
        })
    }
}
pub extern "C" fn sift_agg_shared_dim_cx(h: *const CSiftAggSharedDim) -> *mut sift_abi::HostMemCtx {
    if h.is_null() {
        return ptr::null_mut();
    }
    unsafe { ((*h).cx as usize as *mut sift_abi::PgNode).cast() }
}
pub extern "C" fn sift_agg_shared_dim_publish(h: *mut CSiftAggSharedDim, dim: *const CSiftStarDim) {
    pg_call(|| {
        if h.is_null() || dim.is_null() {
            return Ok(());
        }
        let (id, d) = unsafe { ((*h).id, *dim) };
        if id != 0 {
            SHARED_DIMS.with(|cell| {
                let mut store = cell.borrow_mut();
                if store.cache.publish(id, d.bytes) {
                    store.set_dim(id, d);
                }
            });
        }
        Ok(())
    });
}
pub extern "C" fn sift_agg_shared_dim_abort(h: *mut CSiftAggSharedDim) {
    unsafe {
        if h.is_null() {
            return;
        }
        let cx = (*h).cx as usize as *mut sift_abi::HostMemCtx;
        if !cx.is_null() {
            sift_r3_host_mcxt_delete(cx);
        }
    }
}
