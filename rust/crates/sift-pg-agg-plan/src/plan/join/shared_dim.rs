//! Live Rust implementation of `src/host_pg/agg_plan_join_shared_dim.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_planner::join_shared_dim`.

use crate::plan::host::join as join_host;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::fmt::Write as _;
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_host::SiftError;
use sift_planner::join::shared_dim::SHARED_DIM_MAX_KEYS;
use sift_planner::join::shared_dim::SHARED_DIM_MAX_PAY;
use sift_planner::join::shared_dim::SharedDimCache;
use sift_planner::join::shared_dim::SharedDimOpenResult;
use sift_planner::join::shared_dim::SharedDimShape;
use sift_planner::join::shared_dim::canon_agg_eligible_packed;
use sift_planner::join::shared_dim::nestloop_header_ok;
use sift_planner::join::shared_dim::nestloop_leaf_ok;
use sift_planner::join::shared_dim::nestloop_limit_one_ok;
use sift_planner::join::shared_dim::rewrite_param_rule;
use sift_planner::join::shared_dim::rewrite_var_rule;

use crate::hooks::sift_r3_host_mcxt_delete;
use crate::plan::consts::{INDEX_VAR, INNER_VAR, OID_INT8, OUTER_VAR};
use crate::plan::consts::{
    SAGG_J_FULL_EQUI, SAGG_J_RANGE_RIGHT, SAGG_J_RIGHT_ANTI, SAGG_J_RIGHT_EQUI,
};
use crate::plan::join::pg::ExprCbHeader;
use crate::plan::join::pg::bms_add;
use crate::plan::join::pg::bms_free;
use crate::plan::join::pg::bms_is_subset;
use crate::plan::join::pg::list_append;
use crate::plan::join::pg::list_concat_copy;
use crate::plan::join::pg::list_len;
use crate::plan::join::pg::list_make_ptrs;
use crate::plan::join::pg::list_nth;
use crate::plan::join::pg::p_u64;
use crate::plan::join::pg::pc_u64;
use crate::plan::join::pg::pg_call;
use crate::plan::join::pg::pg_call_ret;
use crate::plan::join::pg::pg_copy_object;
use crate::plan::join::pg::pg_node_tag;
use crate::plan::join::pg::pg_node_to_string;
use crate::plan::join::pg::pg_var_info;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::u64_pm;
use crate::plan::star::exec::sift_star_dim_view;
use sift_pg_agg_abi::agg::{CSiftAggSpec, CSiftAggXDim};
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};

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

thread_local! {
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

pub fn shared_dim_forget(arg: *mut c_void) {
    if arg.is_null() {
        return;
    }
    // SAFETY: `arg` points to a `CSiftAggSharedDim` allocated in `cx`.
    let id = unsafe { (*arg.cast::<CSiftAggSharedDim>()).id };
    if id != 0 {
        SHARED_DIMS.with(|cell| cell.borrow_mut().remove(id));
    }
}

#[repr(C)]
struct RewriteCtx {
    hdr: ExprCbHeader,
    params: u64,
    tlist: u64,
    inner: u64,
    rti: u32,
    mode: u8,
    ok: bool,
}

impl RewriteCtx {
    fn new(mode: u8, rti: u32, params: u64, tlist: u64, inner: u64) -> Self {
        Self {
            hdr: ExprCbHeader { kind: 10 },
            params,
            tlist,
            inner,
            rti,
            mode,
            ok: true,
        }
    }
}

fn rewrite_expr(n: u64, c: &mut RewriteCtx) -> Result<u64, SiftError> {
    cb_mutate_rewrite_expr(core::ptr::from_mut(c).cast(), n)
}

pub fn cb_mutate_rewrite_expr(ctx: *mut c_void, n: u64) -> Result<u64, SiftError> {
    // SAFETY: `ctx` points to a stack-local `RewriteCtx`.
    let c = unsafe { &mut *ctx.cast::<RewriteCtx>() };
    if n == 0 || !c.ok {
        return Ok(0);
    }
    let tag = pg_node_tag(n)?;
    if tag == 1 {
        let va = pg_var_info(n)?;
        if c.mode >= 3 {
            let tl = if c.mode == 3 {
                c.tlist
            } else {
                let inner_plan = join_host::structs::tail::plan_state(c.inner)?[1];
                join_host::structs::tail::plan(inner_plan)?[1]
            };
            let matched = if c.mode == 3 {
                va.3 == 0 && va.0 == c.rti
            } else {
                va.0 == INNER_VAR
            };
            if !matched {
                return pg_copy_object(n);
            }
            let tlen = list_len(tl)? as i32;
            if va.1 < 1 || i32::from(va.1) > tlen {
                c.ok = false;
                return Ok(0);
            }
            let te = list_nth(tl, (va.1 - 1) as usize)?;
            let res = join_host::structs::target(te)?[0];
            if c.mode == 3 {
                return pg_copy_object(res);
            }
            let (res2, base) = resolve_subquery(c.inner, res)?;
            if res2 == 0 {
                c.ok = false;
                return Ok(0);
            }
            let base_plan = join_host::structs::tail::plan_state(base)?[1];
            let scanrelid = join_host::structs::tail::scan(base_plan)?[1] as u32;
            let mut rn = RewriteCtx::new(0, scanrelid, 0, 0, 0);
            let out = rewrite_expr(res2, &mut rn)?;
            c.ok = rn.ok;
            return Ok(out);
        }
        let (nv, valid) = rewrite_var_rule(
            c.mode, va.0, c.rti, va.3, va.1, OUTER_VAR, INNER_VAR, INDEX_VAR,
        );
        c.ok &= valid;
        return join_host::complex::ast(
            n,
            u64::from(nv),
            4,
            &[u64::from(c.mode == 0), u64::from(c.mode != 0)],
        )
        .map(|v| v[0]);
    }
    if c.mode != 3 && tag == 3 {
        let p35 = join_host::structs::parameter(n, 0)?;
        let pkind = (p35[0] & 0xffff_ffff) as u32;
        let pid = (p35[0] >> 32) as i32;
        let mut pnos = [0i32; 64];
        let np_all = list_len(c.params)?.min(64);
        for (i, slot) in pnos.iter_mut().take(np_all).enumerate() {
            let nlp = list_nth(c.params, i)?;
            *slot = join_host::structs::tail::index_order(nlp, 3)?[0] as c_int;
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
        return join_host::complex::ast(n, npid as i64 as u64, 7, &[]).map(|v| v[0]);
    }
    if c.mode != 3
        && (tag == 8 || tag == 9 || (c.mode != 0 && tag == 10) || (c.mode == 2 && tag == 30))
    {
        c.ok = false;
        return Ok(0);
    }
    join_host::mutate(n, u64_pm(ctx), 0, &[]).map(|v| v[0])
}

fn plain_projection(plan: u64) -> Result<bool, SiftError> {
    let tl = join_host::structs::tail::plan(plan)?[1];
    let n = list_len(tl)?;
    for i in 0..n {
        let te = list_nth(tl, i)?;
        let expr = join_host::structs::target(te)?[0];
        let tag = pg_node_tag(expr)?;
        if tag != 1 && tag != 2 {
            return Ok(false);
        }
    }
    Ok(true)
}

fn resolve_subquery(mut ps: u64, e: u64) -> Result<(u64, u64), SiftError> {
    let mut cur = if e != 0 { pg_copy_object(e)? } else { 0 };
    while ps != 0 {
        let ps82 = join_host::structs::tail::plan_state(ps)?;
        let is_subq = ((ps82[0] >> 16) & 1) != 0;
        if !is_subq {
            break;
        }
        let sub = join_host::structs::tail::state_children(ps)?[2];
        let plan = ps82[1];
        let p78 = join_host::structs::tail::plan(plan)?;
        let p79 = join_host::structs::tail::plan_children(plan)?;
        let ps_subplan = join_host::structs::tail::state_exprs(ps, 0)?[0];
        if !plain_projection(plan)? || p78[2] != 0 || p79[1] != 0 || ps_subplan != 0 || sub == 0 {
            return Ok((0, 0));
        }
        if cur != 0 {
            let sub_plan = join_host::structs::tail::plan_state(sub)?[1];
            let sub_tl = join_host::structs::tail::plan(sub_plan)?[1];
            let rti = join_host::structs::tail::scan(plan)?[1] as u32;
            let mut c = RewriteCtx::new(3, rti, 0, sub_tl, 0);
            cur = rewrite_expr(cur, &mut c)?;
            if !c.ok {
                return Ok((0, 0));
            }
        }
        ps = sub;
    }
    Ok((cur, ps))
}

struct CanonCtx {
    params: u64,
    cte_params: u64,
}

fn canon_node(buf: &mut String, n: u64, c: &mut RewriteCtx) -> Result<bool, SiftError> {
    let canon = rewrite_expr(n, c)?;
    if !c.ok || join_host::ext::plain_var(n, 0, 3)?[0] != 0 {
        return Ok(false);
    }
    let s = pg_node_to_string(canon)?;
    buf.push(':');
    buf.push_str(&s);
    Ok(true)
}

fn canon_projection(buf: &mut String, plan: u64, c: &mut RewriteCtx) -> Result<bool, SiftError> {
    let tl = join_host::structs::tail::plan(plan)?[1];
    if join_host::expression_flags(tl, 0)?[0] != 0 {
        return Ok(false);
    }
    let n = list_len(tl)?;
    for i in 0..n {
        let te = list_nth(tl, i)?;
        let t40 = join_host::structs::target(te)?;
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
    let tag = pg_node_tag(n)?;
    if matches!(tag, 36..=43) {
        return Ok(false);
    }
    if tag == 3 {
        let pkind = (join_host::structs::parameter(n, 0)?[0] & 0xffff_ffff) as u32;
        return Ok(pkind != 0);
    }
    if tag == 8 || tag == 9 {
        return Ok(true);
    }
    let mut hdr = ExprCbHeader { kind: 5 };
    Ok(join_host::mutate(n, u64_pm(&raw mut hdr), 1, &[])?[0] != 0)
}

fn canon_scan(
    buf: &mut String,
    scan: u64,
    estate: u64,
    c: &mut RewriteCtx,
) -> Result<bool, SiftError> {
    let scanrelid = join_host::structs::tail::scan(scan)?[1];
    let relid = join_host::structs::tail::executor(estate, scanrelid)?[3] as u32;
    let _ = write!(buf, ":{relid}");
    let ptag = (join_host::structs::tail::plan(scan)?[0] & 0xffff) as u32;
    if ptag == 2 {
        let ix95 = join_host::structs::tail::index_scan(scan, 0)?;
        let ix96 = join_host::structs::tail::index_order(scan, 0)?;
        let indexid = (ix95[0] & 0xffff_ffff) as u32;
        let dir = (ix95[0] >> 32) as i32;
        let ob_ops = pg_node_to_string(ix95[1])?;
        let _ = write!(buf, ":{indexid}:{dir}:{ob_ops}");
        return Ok(canon_node(buf, ix95[2], c)?
            && canon_node(buf, ix95[3], c)?
            && canon_node(buf, ix96[0], c)?
            && canon_node(buf, ix96[1], c)?);
    }
    if ptag == 3 {
        let ix95 = join_host::structs::tail::index_scan(scan, 1)?;
        let ix_ob = join_host::structs::tail::index_order(scan, 1)?[0];
        let indexid = (ix95[0] & 0xffff_ffff) as u32;
        let dir = (ix95[0] >> 32) as i32;
        let _ = write!(buf, ":{indexid}:{dir}");
        return Ok(canon_node(buf, ix95[1], c)?
            && canon_node(buf, ix95[2], c)?
            && canon_node(buf, ix_ob, c)?
            && canon_node(buf, ix95[3], c)?);
    }
    Ok(true)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_dimcache_keyed_identity(
    scan: *const c_void,
    params: *const c_void,
) -> *mut c_char {
    pg_call_ret(ptr::null_mut(), || {
        let ps = u64_p(scan);
        let prms = u64_p(params);
        let ps82 = join_host::structs::tail::plan_state(ps)?;
        let p = ps82[1];
        let estate = ps82[2];
        let p78 = join_host::structs::tail::plan(p)?;
        let raw_tag = (p78[0] >> 32) as i32;
        let rti = join_host::structs::tail::scan(p)?[1] as u32;
        let uid = join_host::complex::type_info(0, 0, 8, &[])?[1] as u32;
        let mut buf = String::new();
        let _ = write!(buf, "keyed:{uid}:{raw_tag}");
        let np = list_len(prms)?;
        for i in 0..np {
            let nlp = list_nth(prms, i)?;
            let pval = join_host::structs::tail::index_order(nlp, 3)?[1];
            let va = pg_var_info(pval)?;
            let _ = write!(buf, ":{}:{}:{}", va.2, va.4, va.5);
        }
        let mut c = RewriteCtx::new(2, rti, prms, 0, 0);
        if !canon_scan(&mut buf, p, estate, &mut c)?
            || !canon_node(&mut buf, p78[2], &mut c)?
            || !canon_projection(&mut buf, p, &mut c)?
        {
            return Ok(ptr::null_mut());
        }
        let Ok(cs) = CString::new(buf) else {
            return Ok(ptr::null_mut());
        };
        let dup = join_host::memory(u64_p(cs.as_ptr()), 0, 7, &[])?[0];
        Ok(p_u64::<c_char>(dup))
    })
}

fn canon_nest_params(buf: &mut String, params: u64, c: &mut RewriteCtx) -> Result<bool, SiftError> {
    let n = list_len(params)?;
    let _ = write!(buf, ":{n}");
    for i in 0..n {
        let nlp = list_nth(params, i)?;
        let pval = join_host::structs::tail::index_order(nlp, 3)?[1];
        if !canon_node(buf, pval, c)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn plan_canon_str_cx(ps: u64, cx: &mut CanonCtx, buf: &mut String) -> Result<bool, SiftError> {
    let ps82 = join_host::structs::tail::plan_state(ps)?;
    let p = ps82[1];
    let estate = ps82[2];
    let p78 = join_host::structs::tail::plan(p)?;
    let p79 = join_host::structs::tail::plan_children(p)?;
    let ps_subplan = join_host::structs::tail::state_exprs(ps, 0)?[0];
    let parallel_aware = ((p78[0] >> 16) & 1) != 0;
    if p79[1] != 0 || ps_subplan != 0 || parallel_aware {
        return Ok(false);
    }
    let ptag = (p78[0] & 0xffff) as u32;
    let raw_tag = (p78[0] >> 32) as i32;
    let _ = write!(buf, "({raw_tag}");
    let mut c = RewriteCtx::new(1, 0, cx.params, 0, 0);
    let ok = match ptag {
        6 => {
            let cs81 = join_host::structs::tail::custom_scan(p)?;
            if cs81[1] == 0 {
                return Ok(false);
            }
            let st88 = join_host::structs::tail::aggregate_state(ps)?;
            let sp_ptr = st88[0];
            if sp_ptr == 0 {
                return Ok(false);
            }
            let cpriv = join_host::structs::tail::scan(p)?[3];
            let cps = st88[2];
            let desc = st88[3];
            // SAFETY: `sp_ptr` is a valid `CSiftAggSpec*` from `SiftAggState`.
            let (rows, has_prune, has_pa, has_po, topk, lock_k, par_strat, nparts, ndims) = unsafe {
                let sp = &*pc_u64::<CSiftAggSpec>(sp_ptr);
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
                | (u32::from(st88[1] != 0) << 4)
                | (u32::from(join_host::ext::aggregate_errors(0, sp_ptr, 0)?[1] != 0) << 5)
                | (u32::from(cb_walk_unsafe_private(cpriv)?) << 6)
                | (u32::from(join_host::ext::plain_var(cpriv, 0, 3)?[0] != 0) << 7);
            let ncps = list_len(cps)? as i32;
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
                if !plan_canon_str_cx(list_nth(cps, i)?, cx, buf)? {
                    return Ok(false);
                }
            }
            true
        }
        7 | 8 => {
            let j95 = join_host::structs::tail::index_scan(p, 2)?;
            let jtype = (j95[0] & 0xffff_ffff) as i32;
            let inner_unique = (j95[0] >> 32) as i32;
            let _ = write!(buf, ":{jtype}:{inner_unique}");
            let kids = join_host::structs::tail::state_children(ps)?;
            if !canon_node(buf, j95[1], &mut c)? || !plan_canon_str_cx(kids[0], cx, buf)? {
                return Ok(false);
            }
            let mut inner = CanonCtx {
                params: cx.params,
                cte_params: cx.cte_params,
            };
            if ptag == 7 {
                let nparams = j95[2];
                inner.params = list_concat_copy(cx.params, nparams)?;
                if !canon_nest_params(buf, nparams, &mut c)? {
                    return Ok(false);
                }
            } else {
                let hops = pg_node_to_string(j95[2])?;
                let hcolls = pg_node_to_string(j95[3])?;
                let _ = write!(buf, ":{hops}:{hcolls}");
                let hj96 = join_host::structs::tail::index_order(p, 2)?;
                if !canon_node(buf, hj96[0], &mut c)? || !canon_node(buf, hj96[1], &mut c)? {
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
            let cte95 = join_host::structs::tail::index_scan(p, 3)?;
            let prod = join_host::structs::tail::state_children(ps)?[3];
            let prod_plan = join_host::structs::tail::plan_state(prod)?[1];
            let prod_ext = join_host::structs::tail::plan_children(prod_plan)?[2];
            let prod_chg = join_host::structs::tail::state_exprs(prod, 1)?[3];
            if prod_ext != 0 || prod_chg != 0 {
                return Ok(false);
            }
            let cte_plan_id = cte95[0] as i64 as i32;
            let cte_param = cte95[1] as i64 as i32;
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
    nls: u64,
    kexprs: u64,
    pexprs: u64,
) -> Result<Option<(u64, u64, String)>, SiftError> {
    let nl = join_host::structs::tail::plan_state(nls)?[1];
    let kids = join_host::structs::tail::state_children(nls)?;
    let outer = kids[0];
    let mut inner = kids[1];
    let (_, mut leaf) = resolve_subquery(inner, 0)?;

    let nl78 = join_host::structs::tail::plan(nl)?;
    let nl79 = join_host::structs::tail::plan_children(nl)?;
    let nl95 = join_host::structs::tail::index_scan(nl, 2)?;
    let nls_subplan = join_host::structs::tail::state_exprs(nls, 0)?[0];
    if !nestloop_header_ok(
        (nl95[0] & 0xffff_ffff) as u32 == JOIN_INNER_PG,
        nl78[2] != 0,
        nl95[1] != 0,
        nl79[1] != 0,
        nls_subplan != 0,
        leaf != 0,
        ((nl78[0] >> 16) & 1) != 0,
        plain_projection(nl)?,
    ) {
        return Ok(None);
    }

    let leaf82 = join_host::structs::tail::plan_state(leaf)?;
    let limited = ((leaf82[0] >> 18) & 1) != 0;
    if limited {
        let lim_plan = leaf82[1];
        let l95 = join_host::structs::tail::index_scan(lim_plan, 4)?;
        let l78 = join_host::structs::tail::plan(lim_plan)?;
        let l79 = join_host::structs::tail::plan_children(lim_plan)?;
        let leaf_subplan = join_host::structs::tail::state_exprs(leaf, 0)?[0];
        let cnt = l95[0];
        let ic = cnt != 0 && pg_node_tag(cnt)? == 2;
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
        if !nestloop_limit_one_ok(
            leaf == inner,
            l95[2] != 0,
            l95[1] != 0,
            ic,
            cnt_isnull,
            cnt_is_int8,
            cnt_val,
            l78[2] != 0,
            l79[1] != 0,
            leaf_subplan != 0,
        ) {
            return Ok(None);
        }
        inner = join_host::structs::tail::state_children(leaf)?[0];
        let (_, l2) = resolve_subquery(inner, 0)?;
        leaf = l2;
    }

    let (leaf_scan_ok, leaf_init, leaf_sub, leaf_par, leaf_plain) = if leaf != 0 {
        let lp = join_host::structs::tail::plan_state(leaf)?[1];
        let lp78 = join_host::structs::tail::plan(lp)?;
        let lp79 = join_host::structs::tail::plan_children(lp)?;
        let pt = (lp78[0] & 0xffff) as u32;
        (
            pt == 1 || pt == 2,
            lp79[1] != 0,
            join_host::structs::tail::state_exprs(leaf, 0)?[0] != 0,
            ((lp78[0] >> 16) & 1) != 0,
            plain_projection(lp)?,
        )
    } else {
        (false, false, false, false, false)
    };
    if !nestloop_leaf_ok(
        leaf != 0,
        leaf_scan_ok,
        leaf_init,
        leaf_sub,
        leaf_par,
        leaf_plain,
    ) {
        return Ok(None);
    }

    let mut pl = RewriteCtx::new(4, 0, 0, 0, inner);
    let key_out = rewrite_expr(kexprs, &mut pl)?;
    let pay_out = rewrite_expr(pexprs, &mut pl)?;
    if !pl.ok {
        return Ok(None);
    }

    let leaf82 = join_host::structs::tail::plan_state(leaf)?;
    let leaf_plan = leaf82[1];
    let leaf_estate = leaf82[2];
    let leaf78 = join_host::structs::tail::plan(leaf_plan)?;
    let leaf_raw_tag = (leaf78[0] >> 32) as i32;
    let leaf_rti = join_host::structs::tail::scan(leaf_plan)?[1] as u32;
    let inner_unique = (nl95[0] >> 32) as i32;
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
    let mut c = RewriteCtx::new(1, leaf_rti, nl95[2], 0, 0);
    let mut oslots = RewriteCtx::new(1, 0, 0, 0, 0);
    let outer_plan = join_host::structs::tail::plan_state(outer)?[1];
    let outer_ext = join_host::structs::tail::plan_children(outer_plan)?[2];
    let ok = canon_nest_params(&mut buf, nl95[2], &mut oslots)?
        && plan_canon_str_cx(outer, &mut cx, &mut buf)?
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
    ps_ptr: *const c_void,
    xd_ptr: *const CSiftAggXDim,
    sh_ptr: *const CSiftStarShape,
    dim_out: *mut CSiftStarDim,
    hit_out: *mut bool,
) -> *mut CSiftAggSharedDim {
    pg_call_ret(ptr::null_mut(), || {
        // SAFETY: caller guarantees `hit_out` is writable when non-null.
        unsafe { sift_pg_base::guard::write_opt(hit_out, false) };
        if ps_ptr.is_null() || xd_ptr.is_null() || sh_ptr.is_null() || dim_out.is_null() {
            return Ok(ptr::null_mut());
        }
        // SAFETY: caller guarantees valid `xd_ptr` and `sh_ptr`.
        let (xd, sh) = unsafe { (&*xd_ptr, &*sh_ptr) };
        let ps = u64_p(ps_ptr);
        let ps82 = join_host::structs::tail::plan_state(ps)?;
        let plan = ps82[1];
        let estate = ps82[2];
        let p79 = join_host::structs::tail::plan_children(plan)?;
        let ps_sub = join_host::structs::tail::state_exprs(ps, 0)?[0];
        if preserves_dim(sh.mode) || p79[1] != 0 || ps_sub != 0 {
            return Ok(ptr::null_mut());
        }

        let tl = join_host::structs::tail::plan(plan)?[1];
        let mut lists = [0u64; 2];
        let mut base_ps = 0u64;
        let slices: [&[i16]; 2] = [
            &xd.kcol[..xd.nkeys.max(0) as usize],
            &xd.pcol[..xd.npay.max(0) as usize],
        ];
        for (s, cols) in slices.iter().enumerate() {
            for &col in *cols {
                let te = list_nth(tl, (col - 1) as usize)?;
                let expr = join_host::structs::target(te)?[0];
                let (re, b) = resolve_subquery(ps, expr)?;
                if re == 0 || (base_ps != 0 && b != base_ps) {
                    return Ok(ptr::null_mut());
                }
                base_ps = b;
                lists[s] = list_append(lists[s], re)?;
            }
        }
        if base_ps == 0 {
            let (_, b) = resolve_subquery(ps, 0)?;
            base_ps = b;
        }
        if base_ps == 0 {
            return Ok(ptr::null_mut());
        }

        let base82 = join_host::structs::tail::plan_state(base_ps)?;
        let is_nl = ((base82[0] >> 17) & 1) != 0;
        let (relid, sig_opt, qual, key, pay) = if is_nl {
            let Some((k, p, sig)) = nestloop_open(base_ps, lists[0], lists[1])? else {
                return Ok(ptr::null_mut());
            };
            (0u32, Some(sig), 0u64, k, p)
        } else {
            let bplan = base82[1];
            let bptag = (join_host::structs::tail::plan(bplan)?[0] & 0xffff) as u32;
            let bp79 = join_host::structs::tail::plan_children(bplan)?;
            if p79[2] != 0 || bp79[1] != 0 || bptag == 3 {
                return Ok(ptr::null_mut());
            }
            let mut conds = 0u64;
            let mut pred = 0u64;
            if join_host::ext::series(base_ps, u64_pm(&raw mut conds), 2, &[u64_pm(&raw mut pred)])?
                [0]
                == 0
            {
                return Ok(ptr::null_mut());
            }
            let rti = join_host::structs::tail::scan(bplan)?[1] as u32;
            let mut rn = RewriteCtx::new(0, rti, 0, 0, 0);
            let q = list_concat_copy(rewrite_expr(conds, &mut rn)?, pred)?;
            let k = rewrite_expr(lists[0], &mut rn)?;
            let p = rewrite_expr(lists[1], &mut rn)?;
            let rid = join_host::structs::tail::executor(estate, u64::from(rti))?[3] as u32;
            let triple = list_make_ptrs(&[q, k, p])?;
            if !rn.ok || rid == 0 || join_host::ext::plain_var(triple, 0, 3)?[0] != 0 {
                return Ok(ptr::null_mut());
            }
            (rid, None, q, k, p)
        };

        let qual_s = pg_node_to_string(qual)?;
        let key_s = pg_node_to_string(key)?;
        let npay = list_len(pay)?.min(SHARED_DIM_MAX_PAY);
        let mut pay_owned: Vec<String> = Vec::with_capacity(npay);
        for i in 0..npay {
            pay_owned.push(pg_node_to_string(list_nth(pay, i)?)?);
        }
        let pay_refs: Vec<&str> = pay_owned.iter().map(String::as_str).collect();
        let shape = shape_from_c(sh);
        let mut out_id = 0u64;
        let mut is_hit = false;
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
                        // SAFETY: `dim_out`, `src_dim`, `sh_ptr`, and `pay_of` are valid.
                        unsafe {
                            sift_star_dim_view(dim_out, src_dim, sh_ptr, pay_of.as_ptr());
                        }
                        is_hit = true;
                    }
                }
                SharedDimOpenResult::Miss { id } => {
                    out_id = id;
                }
            }
        });
        // SAFETY: caller guarantees `hit_out` is writable when non-null.
        unsafe { sift_pg_base::guard::write_opt(hit_out, is_hit) };
        if out_id == 0 {
            return Ok(ptr::null_mut());
        }
        let qcx = join_host::structs::tail::executor(estate, 0)?[0];
        let cx = join_host::memory(qcx, u64_p(c"sift agg shared dimension".as_ptr()), 3, &[0])?[0];
        let h_ptr = join_host::memory(cx, size_of::<CSiftAggSharedDim>() as u64, 5, &[])?[0];
        // SAFETY: `h_ptr` is newly zero-allocated `CSiftAggSharedDim` in `cx`.
        unsafe {
            let h = &mut *p_u64::<CSiftAggSharedDim>(h_ptr);
            h.id = out_id;
            h.cx = cx;
        }
        join_host::complex::tail::execute(cx, h_ptr, 8, &[1])?[0];
        Ok(p_u64::<CSiftAggSharedDim>(h_ptr))
    })
}

pub extern "C" fn sift_agg_shared_dim_cx(h: *const CSiftAggSharedDim) -> *mut c_void {
    if h.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `h` is a valid `CSiftAggSharedDim*`.
    p_u64(unsafe { (*h).cx })
}

pub extern "C" fn sift_agg_shared_dim_publish(h: *mut CSiftAggSharedDim, dim: *const CSiftStarDim) {
    pg_call(|| {
        if h.is_null() || dim.is_null() {
            return Ok(());
        }
        // SAFETY: `h` and `dim` are valid.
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
    if h.is_null() {
        return;
    }
    // SAFETY: `h` is a valid `CSiftAggSharedDim*` whose `cx` is a live `MemoryContext`.
    let cx = unsafe { (*h).cx };
    if cx != 0 {
        // SAFETY: deleting `cx` triggers `shared_dim_forget` callback cleanly.
        unsafe { sift_r3_host_mcxt_delete(p_u64(cx)) };
    }
}
