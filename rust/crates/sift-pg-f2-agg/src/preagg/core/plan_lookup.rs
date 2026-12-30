use super::abi::{ACCESS_SHARE_LOCK, CSiftAggPgItem, SIFT_AGG_JOINED_DIM};
use super::cost::lookup_ready_inner;
use super::host::{
    copy_predicate, copy_relname, pg_env, pg_list_free, pg_list_len, pg_list_nth, plan_rel_info,
    pp_agg_pgexpr_vars, pp_derived_plan_base_oid, pp_index_close, pp_index_open, pp_lookup_relid,
    rel_info, rel_schema, sift_pg_pp_collect_query_rels, sift_pg_pp_node_view,
    sift_pg_pp_note_stat,
};
use super::pred::{vatt_is_json, vatt_leaf};
use crate::common::call_eb;
use crate::consts::{SAGG_SRC_DIM, SAGG_SRC_ELEM, SVD_PG_EXPR};
use crate::map::kmap::sift_agg_pgexpr_item;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLK_SCALAR};
use sift_abi::{HostRel, PgNode};
use sift_f2_agg::preagg::plan_live::{LookupPlanState, lookup_elem_leaf_covered};
use sift_f2_agg::preagg::source_rank::{analyze_lookup_cubes, find_lookup_raw_leaf};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
pub(super) use sift_pg_agg_exec::shared::plan::scope_route_cache::CSiftAggScopeRoute;
pub use sift_pg_agg_plan::plan::pb::price_bytes::CSiftAggAggPrice;
use sift_pg_base::abi::SAGG_SRC_ATTR;
use sift_pg_f2_scope::preagg::path::sift_preagg_find_group;
use sift_pg_table::col::api::SiftColSchema;
use sift_pg_table::col_am::rel::{am_leaf_plan, sift_rs_col_plan_cache_memo};
use std::collections::HashMap;
use std::sync::Mutex;
const _: () = {
    assert!(size_of::<CSiftAggAggPrice>() == 128);
    assert!(size_of::<CSiftAggScopeRoute>() == 88);
};
#[derive(Clone)]
pub(super) struct PreaggPlanCand {
    pub(super) inval: u64,
    pub(super) cid: u32,
    pub(super) resolved_base_oid: u32,
    pub(super) base_resolved: bool,
    pub(super) is_list_lookup: bool,
    pub(super) has_unnest: bool,
    pub(super) month_only_checked: bool,
    pub(super) is_month_only: bool,
    pub(super) lookup_checked: bool,
    pub(super) lookup_ready: bool,
    pub(super) has_lookup_cube: bool,
    pub(super) has_overall_rollup: bool,
    pub(super) lookup_out_mask: u8,
    pub(super) group_leaf: c_int,
    pub(super) lookup_raw_leaf: [c_int; 2],
    pub(super) lookup_ncols: c_int,
    pub(super) lookup_cube: CSiftPreaggCubeDesc,
    pub(super) lookup_relid: [u32; 2],
    pub(super) indpred: usize,
    pub(super) relname: usize,
}
impl Default for PreaggPlanCand {
    fn default() -> Self {
        Self {
            inval: 0,
            cid: 0,
            resolved_base_oid: 0,
            base_resolved: false,
            is_list_lookup: false,
            has_unnest: false,
            month_only_checked: false,
            is_month_only: false,
            lookup_checked: false,
            lookup_ready: false,
            has_lookup_cube: false,
            has_overall_rollup: false,
            lookup_out_mask: 0,
            group_leaf: -1,
            lookup_raw_leaf: [-1, -1],
            lookup_ncols: 0,
            lookup_cube: sift_pg_base::zero::FromZeros::new_zeroed(),
            lookup_relid: [0, 0],
            indpred: 0,
            relname: 0,
        }
    }
}
struct LookupCacheSlot {
    glob: usize,
    state: LookupPlanState,
    cands: HashMap<(u32, u32, u32), PreaggPlanCand>,
}
struct PlanCaches {
    slots: [Option<LookupCacheSlot>; 4],
    next_slot: usize,
    memo_epoch: u64,
    memo_cands: HashMap<(u32, u32, u32), PreaggPlanCand>,
}
static PLAN_CACHES: Mutex<Option<PlanCaches>> = Mutex::new(None);
fn with_caches<R, F: FnOnce(&mut PlanCaches) -> R>(f: F) -> R {
    let mut g = PLAN_CACHES.lock().unwrap_or_else(|e| e.into_inner());
    let pc = g.get_or_insert_with(|| PlanCaches {
        slots: [None, None, None, None],
        next_slot: 0,
        memo_epoch: 0,
        memo_cands: HashMap::new(),
    });
    f(pc)
}
unsafe extern "C" fn lookup_cache_mark_cov(state: *mut c_void, query: usize, rtable_len: c_int) {
    if let Some(st) = unsafe { state.cast::<LookupPlanState>().as_mut() } {
        st.mark_covered(query, rtable_len);
    }
}
unsafe extern "C" fn lookup_cache_add_rel(state: *mut c_void, level: usize, relid: u32) {
    if let Some(st) = unsafe { state.cast::<LookupPlanState>().as_mut() } {
        st.level_add_relid(level, relid);
    }
}
unsafe extern "C" fn lookup_glob_gone(arg: *mut c_void) {
    let glob = arg as usize;
    with_caches(|pc| {
        for slot in &mut pc.slots {
            if slot.as_ref().is_some_and(|s| s.glob == glob) {
                *slot = None;
            }
        }
    });
}
unsafe fn ensure_glob_slot(glob: usize, cx: *mut sift_abi::HostMemCtx) -> Result<usize, SiftError> {
    let existing = with_caches(|pc| {
        pc.slots
            .iter()
            .position(|s| s.as_ref().is_some_and(|x| x.glob == glob))
    });
    if let Some(idx) = existing {
        return Ok(idx);
    }
    call_eb(|eb| unsafe {
        let _ = sift_pg_agg_exec::compat::execution_kernels::sift_host_mcxt_register_cb(
            cx.cast(),
            lookup_glob_gone,
            (glob as *mut u8).cast(),
            eb,
        );
    })?;
    Ok(with_caches(|pc| {
        let idx = pc.next_slot & 3;
        pc.next_slot = pc.next_slot.wrapping_add(1);
        pc.slots[idx] = Some(LookupCacheSlot {
            glob,
            state: LookupPlanState::new(),
            cands: HashMap::new(),
        });
        idx
    }))
}
unsafe fn lookup_level_ensure(
    slot_idx: usize,
    level: *const c_void,
    parse: *const c_void,
    rtable_len: c_int,
    record_covered: bool,
) -> Result<(), SiftError> {
    unsafe {
        let fresh = with_caches(|pc| {
            pc.slots[slot_idx].as_ref().is_some_and(|s| {
                s.state
                    .level_is_fresh(level as usize, parse as usize, rtable_len)
            })
        });
        if fresh {
            sift_pg_pp_note_stat(2);
            return Ok(());
        }
        let Some(mut tmp) = with_caches(|pc| {
            let s = pc.slots[slot_idx].as_mut()?;
            s.state
                .level_reset(level as usize, parse as usize, rtable_len);
            Some(core::mem::replace(&mut s.state, LookupPlanState::new()))
        }) else {
            return Ok(());
        };
        let res = if !parse.is_null() {
            sift_pg_pp_note_stat(3);
            call_eb(|eb| {
                sift_pg_pp_collect_query_rels(
                    parse,
                    ptr::addr_of_mut!(tmp).cast(),
                    level as usize,
                    record_covered,
                    lookup_cache_mark_cov,
                    lookup_cache_add_rel,
                    &mut *eb,
                )
            })
        } else {
            Ok(())
        };
        with_caches(|pc| {
            if let Some(s) = pc.slots[slot_idx].as_mut() {
                s.state = tmp;
            }
        });
        res
    }
}
pub(super) unsafe fn lookup_rels_match(
    root: *mut sift_abi::HostPlannerInfo,
    relid0: u32,
    relid1: u32,
) -> Result<bool, SiftError> {
    if relid0 == 0 || relid1 == 0 {
        return Ok(false);
    }
    unsafe {
        let mut chain: Vec<(*const c_void, *const c_void, c_int)> = Vec::new();
        let mut cur = root.cast_const();
        let (mut glob, mut glob_cx) = (0usize, ptr::null_mut());
        while !cur.is_null() {
            let ri = plan_rel_info(cur.cast_mut().cast(), ptr::null_mut())?;
            if glob == 0 {
                glob = ri.glob as usize;
                glob_cx = ri.glob_cx;
            }
            chain.push((cur.cast(), ri.parse, ri.rtable_len));
            cur = ri.parent_root.cast();
        }
        let Some(&(top, top_parse, top_rtlen)) = chain.last() else {
            return Ok(false);
        };
        let slot_idx = ensure_glob_slot(glob, glob_cx.cast())?;
        lookup_level_ensure(slot_idx, top, top_parse, top_rtlen, true)?;
        let (mut f0, mut f1) = with_caches(|pc| {
            pc.slots[slot_idx].as_ref().map_or((false, false), |s| {
                (
                    s.state.level_has_relid(top as usize, relid0),
                    s.state.level_has_relid(top as usize, relid1),
                )
            })
        });
        if f0 && f1 {
            return Ok(true);
        }
        for &(level, q, rtlen) in &chain[..chain.len().saturating_sub(1)] {
            if q.is_null() {
                continue;
            }
            let covered = with_caches(|pc| {
                pc.slots[slot_idx]
                    .as_ref()
                    .is_some_and(|s| s.state.is_covered(q as usize, rtlen))
            });
            if covered {
                sift_pg_pp_note_stat(2);
                continue;
            }
            lookup_level_ensure(slot_idx, level, q, rtlen, false)?;
            let (h0, h1) = with_caches(|pc| {
                pc.slots[slot_idx].as_ref().map_or((false, false), |s| {
                    (
                        s.state.level_has_relid(level as usize, relid0),
                        s.state.level_has_relid(level as usize, relid1),
                    )
                })
            });
            f0 |= h0;
            f1 |= h1;
            if f0 && f1 {
                return Ok(true);
            }
        }
        Ok(false)
    }
}
unsafe fn find_lookup_raw(
    schema: *const SiftColSchema,
    group_leaf: c_int,
    name: *const c_char,
) -> c_int {
    unsafe {
        let Some(sc) = schema.as_ref() else {
            return -1;
        };
        if group_leaf < 0 || name.is_null() || group_leaf >= sc.ncols || *name == 0 {
            return -1;
        }
        let gpath_p = (*sc.cols.add(group_leaf as usize)).path;
        if gpath_p.is_null() || *gpath_p == 0 {
            return -1;
        }
        let gpath = CStr::from_ptr(gpath_p).to_str().unwrap_or("");
        let name_s = sift_pg_base::guard::cstr_or_empty(name);
        let nu = sc.ncols as usize;
        let mut col_tuples: Vec<(i32, bool, &str)> = Vec::with_capacity(nu);
        for col in sift_pg_base::guard::opt_slice(sc.cols, nu) {
            let ok = c_int::from(col.parent) == group_leaf
                && col.kind == SIFT_COLK_SCALAR
                && col.lane == 0
                && (col.flags & SIFT_COLD_DERIVED) == 0;
            let pstr = if ok && !col.path.is_null() {
                CStr::from_ptr(col.path).to_str().unwrap_or("")
            } else {
                ""
            };
            col_tuples.push((c_int::from(col.parent), ok, pstr));
        }
        find_lookup_raw_leaf(gpath, name_s, &col_tuples)
    }
}
fn cand_leaf_covered(pc: &PreaggPlanCand, leaf: c_int) -> bool {
    let nd = usize::from(pc.lookup_cube.ndims);
    lookup_elem_leaf_covered(
        leaf,
        pc.lookup_raw_leaf,
        pc.lookup_out_mask,
        pc.has_lookup_cube,
        pc.lookup_cube.enum_leaf,
        &pc.lookup_cube.dim_leaf[..nd],
    )
}
fn cand_leaf_is_key(pc: &PreaggPlanCand, leaf: c_int) -> bool {
    leaf >= 0 && (leaf == pc.lookup_raw_leaf[0] || leaf == pc.lookup_raw_leaf[1])
}
fn lookup_attr_excluded(spec: &CSiftAggSpec, c: &CSiftAggCol) -> bool {
    if c.src != SAGG_SRC_ATTR || c.derive != 0 || c.jleaf != 0 {
        return false;
    }
    unsafe {
        if spec.nkeys > 0 {
            let ent = usize::from(spec.nkeys > 1 && (*spec.key).src == SAGG_SRC_DIM);
            let k = &*spec.key.add(ent);
            if k.src == SAGG_SRC_ATTR && k.derive == 0 && k.jleaf == 0 && k.attno == c.attno {
                return true;
            }
        }
        let Some(x) = spec.ext.as_ref() else {
            return false;
        };
        for d in 0..(x.ndims.max(0) as usize) {
            let xd = &x.dim[d];
            for k in 0..(xd.nkeys.max(0) as usize) {
                if xd.kx[k] == 0 && xd.fsrc[k] == SAGG_SRC_ATTR && xd.fatt[k] == c.attno {
                    return true;
                }
            }
        }
        false
    }
}
unsafe fn lookup_attr_leaf_of(schema: *const SiftColSchema, c: &CSiftAggCol) -> c_int {
    if c.src != SAGG_SRC_ATTR {
        return -1;
    }
    let Some(sc) = (unsafe { schema.as_ref() }) else {
        return -1;
    };
    if vatt_is_json(c.attno) {
        return vatt_leaf(c.attno);
    }
    if c.jleaf > 0 {
        return c.jleaf - 1;
    }
    if c.attno <= 0 {
        return -1;
    }
    unsafe {
        for (i, d) in sift_pg_base::guard::opt_slice(sc.cols, sc.ncols.max(0) as usize)
            .iter()
            .enumerate()
        {
            let has_path = !d.path.is_null() && *d.path != 0;
            if c_int::from(d.attno) == c.attno && !has_path {
                return i as c_int;
            }
        }
        -1
    }
}
unsafe fn lookup_col_match(
    spec: &CSiftAggSpec,
    pc: &PreaggPlanCand,
    schema: *const SiftColSchema,
    c: &CSiftAggCol,
    leaf_fn: fn(&PreaggPlanCand, c_int) -> bool,
    want_all: bool,
    check_attr: bool,
) -> bool {
    unsafe {
        if c.derive > 0 {
            let d = &spec.derive[(c.derive - 1) as usize];
            if d.kind == SVD_PG_EXPR {
                let mut it: Box<CSiftAggPgItem> =
                    Box::new(sift_pg_base::zero::FromZeros::new_zeroed());
                sift_agg_pgexpr_item(
                    ptr::from_ref(spec),
                    ptr::from_ref(d),
                    ptr::from_mut(it.as_mut()),
                );
                for j in 0..(it.nin.max(0) as usize) {
                    if lookup_col_match(spec, pc, schema, &it.col[j], leaf_fn, want_all, check_attr)
                        != want_all
                    {
                        return !want_all;
                    }
                }
                return want_all;
            }
            for j in 0..(d.ncond.max(0) as usize) {
                if lookup_col_match(spec, pc, schema, &d.cond[j], leaf_fn, want_all, check_attr)
                    != want_all
                {
                    return !want_all;
                }
            }
            return lookup_col_match(spec, pc, schema, &d.src, leaf_fn, want_all, check_attr);
        }
        if c.src == SAGG_SRC_ELEM {
            let e = &(*spec.ext).elem;
            let leaf = if c.slot >= 0 && c.slot < e.ncols {
                e.col_leaf[c.slot as usize]
            } else {
                -1
            };
            return leaf_fn(pc, leaf);
        }
        if check_attr && c.src == SAGG_SRC_ATTR {
            if lookup_attr_excluded(spec, c) {
                return want_all;
            }
            return leaf_fn(pc, lookup_attr_leaf_of(schema, c));
        }
        want_all
    }
}
unsafe fn lookup_expr_match(
    spec: &CSiftAggSpec,
    pc: &PreaggPlanCand,
    schema: *const SiftColSchema,
    expr: *const PgNode,
    leaf_fn: fn(&PreaggPlanCand, c_int) -> bool,
    want_all: bool,
    check_attr: bool,
) -> Result<bool, SiftError> {
    unsafe {
        if expr.is_null() {
            return Ok(want_all);
        }
        let mut vars: *mut c_void = ptr::null_mut();
        if !call_eb(|eb| {
            pp_agg_pgexpr_vars(expr.cast_mut().cast(), ptr::addr_of_mut!(vars).cast(), eb)
        })? {
            return Ok(want_all);
        }
        let x = &*spec.ext;
        let nv = pg_list_len(vars.cast());
        let mut res = want_all;
        for i in 0..nv {
            let mut v = sift_pg_base::zero::FromZeros::new_zeroed();
            sift_pg_pp_node_view(pg_list_nth(vars.cast(), i), false, &mut v);
            let ridx = v.subkind - 1;
            if ridx >= 0 && ridx < x.nrcol {
                let rc = &x.rcol[ridx as usize];
                if rc.src == SAGG_SRC_ELEM
                    && lookup_col_match(spec, pc, schema, rc, leaf_fn, want_all, check_attr)
                        != want_all
                {
                    res = !want_all;
                    break;
                }
            }
        }
        pg_list_free(vars.cast());
        Ok(res)
    }
}
pub(super) unsafe fn spec_uses_no_lookup_elem_keys(
    spec: &CSiftAggSpec,
    pc: &PreaggPlanCand,
) -> Result<bool, SiftError> {
    if spec.ext.is_null() {
        return Ok(true);
    }
    unsafe {
        for i in 0..(spec.nkeys.max(0) as usize) {
            let k = &*spec.key.add(i);
            if (k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == SIFT_AGG_JOINED_DIM)
                || lookup_col_match(spec, pc, ptr::null(), k, cand_leaf_is_key, false, false)
            {
                return Ok(false);
            }
        }
        let resid = (*spec.ext).resid;
        for i in 0..pg_list_len(resid.cast()) {
            if lookup_expr_match(
                spec,
                pc,
                ptr::null(),
                pg_list_nth(resid.cast(), i).cast_const().cast(),
                cand_leaf_is_key,
                false,
                false,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub(super) unsafe fn lookup_dims_cover(
    spec: &CSiftAggSpec,
    pc: &PreaggPlanCand,
    schema: *const SiftColSchema,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(x) = spec.ext.as_ref() else {
            return Ok(true);
        };
        let jlen = pg_list_len(x.jexpr.cast());
        for i in 0..(spec.nkeys.max(0) as usize) {
            let k = &*spec.key.add(i);
            if k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == SIFT_AGG_JOINED_DIM {
                if k.slot >= 0
                    && k.slot < jlen
                    && !lookup_expr_match(
                        spec,
                        pc,
                        schema,
                        pg_list_nth(x.jexpr.cast(), k.slot).cast_const().cast(),
                        cand_leaf_covered,
                        true,
                        true,
                    )?
                {
                    return Ok(false);
                }
            } else if !lookup_col_match(spec, pc, schema, k, cand_leaf_covered, true, true) {
                return Ok(false);
            }
        }
        for i in 0..pg_list_len(x.resid.cast()) {
            if !lookup_expr_match(
                spec,
                pc,
                schema,
                pg_list_nth(x.resid.cast(), i).cast_const().cast(),
                cand_leaf_covered,
                true,
                true,
            )? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub(super) unsafe fn load_cand_lookup(
    entry: &mut PreaggPlanCand,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    index: *mut HostRel,
) -> Result<(), SiftError> {
    if entry.lookup_checked {
        return Ok(());
    }
    entry.lookup_checked = true;
    unsafe {
        sift_pg_pp_note_stat(4);
        let Some(def_ptr) = lookup_ready_inner(heap, index, base)? else {
            return Ok(());
        };
        let def = &*def_ptr;
        let Some(decl) = def.lookup_decl.as_ref() else {
            return Ok(());
        };
        let schema = rel_schema(heap, base.cast())?.0;
        entry.lookup_ready = true;
        entry.group_leaf = def.group_leaf;
        entry.lookup_ncols = def.plan.ncols;
        if def.plan.ncubes > 0 {
            entry.has_lookup_cube = true;
            entry.lookup_cube = def.plan.cube[0];
        }
        for i in 0..2 {
            entry.lookup_raw_leaf[i] = find_lookup_raw(schema, def.group_leaf, decl.raw[i]);
            entry.lookup_relid[i] =
                call_eb(|eb| pp_lookup_relid(decl.schema[i], decl.relation[i], eb))?;
        }
        let nc = def.plan.ncubes.max(0) as usize;
        let mut flags = Vec::with_capacity(nc);
        let mut leaves = Vec::with_capacity(nc);
        for k in 0..nc {
            let cd = &def.plan.cube[k];
            flags.push(cd.flags);
            leaves.push(&cd.dim_leaf[..usize::from(cd.ndims)]);
        }
        let (mask, overall) =
            analyze_lookup_cubes(entry.lookup_ncols, entry.lookup_raw_leaf, &flags, &leaves);
        entry.lookup_out_mask = mask;
        entry.has_overall_rollup = overall;
        Ok(())
    }
}
pub(super) unsafe fn plan_cand_get(
    root: *mut sift_abi::HostPlannerInfo,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    ix_oid: u32,
    ix_has_pred: bool,
    elem_unnest: bool,
) -> Result<(PreaggPlanCand, Option<usize>, (u32, u32, u32), bool, u64), SiftError> {
    unsafe {
        let env = pg_env();
        let heap_oid = rel_info(heap, false)?.oid;
        let base_oid = rel_info(base, false)?.oid;
        let key = (heap_oid, base_oid, ix_oid);
        let (mut plan_epoch, mut memo_cx) = (0u64, ptr::null_mut());
        if am_leaf_plan.load(Ordering::Relaxed) != 0 {
            call_eb(|eb| sift_rs_col_plan_cache_memo(&mut plan_epoch, &mut memo_cx, eb))?;
        }
        let (use_memo, slot_opt, cx) = if !memo_cx.is_null() {
            (true, None, memo_cx)
        } else {
            let ri = plan_rel_info(root, ptr::null_mut())?;
            let si = ensure_glob_slot(ri.glob as usize, ri.glob_cx.cast())?;
            (false, Some(si), ri.glob_cx)
        };
        let existing = with_caches(|pc| {
            if use_memo {
                if pc.memo_epoch != plan_epoch {
                    pc.memo_cands.clear();
                    pc.memo_epoch = plan_epoch;
                }
                pc.memo_cands.get(&key).cloned()
            } else if let Some(slot_idx) = slot_opt {
                pc.slots[slot_idx]
                    .as_ref()
                    .and_then(|s| s.cands.get(&key).cloned())
            } else {
                None
            }
        });
        let mut entry = if let Some(e) = existing {
            if e.inval == env.inval && e.cid == env.cid {
                if e.is_list_lookup {
                    sift_pg_pp_note_stat(5);
                }
                if e.base_resolved || (!elem_unnest && !env.arms_noted) {
                    return Ok((e, slot_opt, key, use_memo, plan_epoch));
                }
                e
            } else {
                PreaggPlanCand {
                    inval: env.inval,
                    cid: env.cid,
                    ..PreaggPlanCand::default()
                }
            }
        } else {
            PreaggPlanCand {
                inval: env.inval,
                cid: env.cid,
                ..PreaggPlanCand::default()
            }
        };
        let index = call_eb(|eb| pp_index_open(ix_oid, ACCESS_SHARE_LOCK, eb))?;
        if index.is_null() {
            return Ok((entry, slot_opt, key, use_memo, plan_epoch));
        }
        let inspect = (|| -> Result<(), SiftError> {
            let ri = rel_info(index.cast(), false)?;
            entry.is_list_lookup = ri.has_list_lookup;
            entry.has_unnest = ri.has_unnest;
            if elem_unnest || (!entry.is_list_lookup && !entry.has_unnest) || env.arms_noted {
                let mut rbase = ix_oid;
                call_eb(|eb| pp_derived_plan_base_oid(heap.cast(), &mut rbase, eb))?;
                entry.resolved_base_oid = rbase;
                entry.base_resolved = true;
                if rbase == base_oid {
                    let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
                    let copy_res = (|| -> Result<(), SiftError> {
                        entry.relname = call_eb(|eb| copy_relname(ri.relname, eb))? as usize;
                        if ix_has_pred && !ri.indpred.is_null() {
                            entry.indpred = call_eb(|eb| copy_predicate(ri.indpred, eb))? as usize;
                        }
                        if entry.has_unnest {
                            let sc = rel_schema(heap, base.cast())?.0;
                            entry.group_leaf = sift_preagg_find_group(sc, ri.unnest_opt);
                        }
                        Ok(())
                    })();
                    drop(_old_mcxt);
                    copy_res?;
                }
            }
            Ok(())
        })();
        let _ = call_eb(|eb| pp_index_close(index.cast(), ACCESS_SHARE_LOCK, eb));
        inspect?;
        save_cand(use_memo, plan_epoch, slot_opt, key, &entry);
        Ok((entry, slot_opt, key, use_memo, plan_epoch))
    }
}
pub(super) fn save_cand(
    use_memo: bool,
    plan_epoch: u64,
    slot_opt: Option<usize>,
    key: (u32, u32, u32),
    entry: &PreaggPlanCand,
) {
    with_caches(|pc| {
        if use_memo {
            if pc.memo_epoch == plan_epoch {
                pc.memo_cands.insert(key, entry.clone());
            }
        } else if let Some(s) = slot_opt.and_then(|i| pc.slots[i].as_mut()) {
            s.cands.insert(key, entry.clone());
        }
    });
}
