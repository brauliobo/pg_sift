//! Complete Rust cutover of `src/col/f2/agg/preagg_plan.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::collections::HashMap;
use std::sync::Mutex;

use sift_abi::SiftErrBuf;
use sift_f2_agg::preagg::plan_live::{LookupPlanState, lookup_elem_leaf_covered};
use sift_f2_agg::preagg::source_rank::{analyze_lookup_cubes, find_lookup_raw_leaf};

use super::abi::{ACCESS_SHARE_LOCK, CSiftAggPgItem, CSiftPreaggIndexSpec, SIFT_AGG_JOINED_DIM};
use super::cost::lookup_ready_inner;
use super::host::{
    has_err, pg_env, pg_list_free, pg_list_len, pg_list_nth, pg_mcxt_switch, pg_plan_rel_info,
    pg_rel_info, sift_pg_pp_call_c, sift_pg_pp_collect_query_rels, sift_pg_pp_derived_op,
    sift_pg_pp_list_bms, sift_pg_pp_node_view, sift_pg_pp_note_stat, sift_pg_pp_rel_op,
    sift_pg_pp_rel_schema,
};
use super::pred::{vatt_is_json, vatt_leaf};
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2c_preagg_derived_ffi::preagg_path::sift_preagg_find_group;
use crate::f2e_f2agg_ffi::map_kmap_ffi::sift_agg_pgexpr_item;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftPreaggCubeDesc;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_tbl2_ffi::col_am_rel::sift_rs_col_plan_memo;
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLK_SCALAR};

use crate::abi::SAGG_SRC_ATTR;
use crate::f2::agg::consts::SAGG_SRC_DIM;
use crate::f2::agg::consts::SAGG_SRC_ELEM;
use crate::f2::agg::consts::SVD_PG_EXPR;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftAggAggPrice {
    pub _pad0: [u8; 88],
    pub rows_in_units: f64,
    pub _pad1: [u8; 32],
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CSiftAggScopeRoute {
    pub(super) _pad0: [u8; 32],
    pub(super) share: f64,
    pub(super) _pad1: [u8; 48],
}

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
            lookup_checked: false,
            lookup_ready: false,
            has_lookup_cube: false,
            has_overall_rollup: false,
            lookup_out_mask: 0,
            group_leaf: -1,
            lookup_raw_leaf: [-1, -1],
            lookup_ncols: 0,
            // SAFETY: POD zeroed cube desc.
            lookup_cube: unsafe { core::mem::zeroed() },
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
    if state.is_null() {
        return;
    }
    // SAFETY: `state` points to a valid `LookupPlanState`.
    unsafe { (*state.cast::<LookupPlanState>()).mark_covered(query, rtable_len) };
}

unsafe extern "C" fn lookup_cache_add_rel(state: *mut c_void, level: usize, relid: u32) {
    if state.is_null() {
        return;
    }
    // SAFETY: `state` points to a valid `LookupPlanState`.
    unsafe { (*state.cast::<LookupPlanState>()).level_add_relid(level, relid) };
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

unsafe fn ensure_glob_slot(glob: usize, cx: *mut c_void, err: *mut SiftErrBuf) -> usize {
    let existing = with_caches(|pc| {
        pc.slots
            .iter()
            .position(|s| s.as_ref().is_some_and(|x| x.glob == glob))
    });
    if let Some(idx) = existing {
        return idx;
    }
    // SAFETY: registers PG MemoryContextCallback to drop slot when PlannerGlobal context resets.
    let _ = unsafe {
        crate::r3_aex_ffi::sift_host_mcxt_register_cb(
            cx.cast(),
            lookup_glob_gone,
            glob as *mut c_void,
            err,
        )
    };
    with_caches(|pc| {
        let idx = pc.next_slot & 3;
        pc.next_slot = pc.next_slot.wrapping_add(1);
        pc.slots[idx] = Some(LookupCacheSlot {
            glob,
            state: LookupPlanState::new(),
            cands: HashMap::new(),
        });
        idx
    })
}

unsafe fn lookup_level_ensure(
    slot_idx: usize,
    level: *const c_void,
    parse: *const c_void,
    rtable_len: c_int,
    record_covered: bool,
    err: *mut SiftErrBuf,
) {
    let fresh = with_caches(|pc| {
        pc.slots[slot_idx].as_ref().is_some_and(|s| {
            s.state
                .level_is_fresh(level as usize, parse as usize, rtable_len)
        })
    });
    if fresh {
        // SAFETY: test stat counter.
        unsafe { sift_pg_pp_note_stat(2) };
        return;
    }
    let mut tmp = with_caches(|pc| {
        let s = pc.slots[slot_idx].as_mut().unwrap();
        s.state
            .level_reset(level as usize, parse as usize, rtable_len);
        core::mem::replace(&mut s.state, LookupPlanState::new())
    });
    if !parse.is_null() {
        // SAFETY: guarded PG query tree walker.
        unsafe {
            sift_pg_pp_note_stat(3);
            sift_pg_pp_collect_query_rels(
                parse,
                ptr::addr_of_mut!(tmp).cast(),
                level as usize,
                record_covered,
                lookup_cache_mark_cov,
                lookup_cache_add_rel,
                err,
            );
        }
    }
    with_caches(|pc| {
        if let Some(s) = pc.slots[slot_idx].as_mut() {
            s.state = tmp;
        }
    });
}

pub(super) unsafe fn lookup_rels_match(
    root: *mut c_void,
    relid0: u32,
    relid1: u32,
    err: *mut SiftErrBuf,
) -> bool {
    if relid0 == 0 || relid1 == 0 {
        return false;
    }
    // SAFETY: guarded PG PlannerInfo walk.
    unsafe {
        let mut chain: Vec<(*const c_void, *const c_void, c_int)> = Vec::new();
        let mut cur = root.cast_const();
        let mut glob = 0usize;
        let mut glob_cx = ptr::null_mut();
        while !cur.is_null() {
            let ri = pg_plan_rel_info(cur.cast_mut(), ptr::null_mut(), err);
            if has_err(err) {
                return false;
            }
            if glob == 0 {
                glob = ri.glob as usize;
                glob_cx = ri.glob_cx;
            }
            chain.push((cur, ri.parse, ri.rtable_len));
            cur = ri.parent_root;
        }
        let Some(&(top, top_parse, top_rtlen)) = chain.last() else {
            return false;
        };
        let slot_idx = ensure_glob_slot(glob, glob_cx, err);
        if has_err(err) {
            return false;
        }
        lookup_level_ensure(slot_idx, top, top_parse, top_rtlen, true, err);
        if has_err(err) {
            return false;
        }
        let (mut f0, mut f1) = with_caches(|pc| {
            let s = pc.slots[slot_idx].as_ref().unwrap();
            (
                s.state.level_has_relid(top as usize, relid0),
                s.state.level_has_relid(top as usize, relid1),
            )
        });
        if f0 && f1 {
            return true;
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
            lookup_level_ensure(slot_idx, level, q, rtlen, false, err);
            if has_err(err) {
                return false;
            }
            let (h0, h1) = with_caches(|pc| {
                let s = pc.slots[slot_idx].as_ref().unwrap();
                (
                    s.state.level_has_relid(level as usize, relid0),
                    s.state.level_has_relid(level as usize, relid1),
                )
            });
            f0 |= h0;
            f1 |= h1;
            if f0 && f1 {
                return true;
            }
        }
        false
    }
}

unsafe fn find_lookup_raw(
    schema: *const SiftColSchema,
    group_leaf: c_int,
    name: *const c_char,
) -> c_int {
    if schema.is_null() || group_leaf < 0 || name.is_null() {
        return -1;
    }
    // SAFETY: `schema` and `name` are valid.
    unsafe {
        let ncols = (*schema).ncols;
        if group_leaf >= ncols || *name == 0 {
            return -1;
        }
        let cols = (*schema).cols.cast::<SiftColDef>();
        let gpath_p = (*cols.add(group_leaf as usize)).path;
        if gpath_p.is_null() || *gpath_p == 0 {
            return -1;
        }
        let gpath = CStr::from_ptr(gpath_p).to_str().unwrap_or("");
        let name_s = CStr::from_ptr(name).to_str().unwrap_or("");
        let nu = ncols as usize;
        let mut col_tuples: Vec<(i32, bool, &str)> = Vec::with_capacity(nu);
        for i in 0..nu {
            let col = &*cols.add(i);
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

unsafe fn lookup_attr_excluded(spec: &CSiftAggSpec, c: &CSiftAggCol) -> bool {
    if c.src != SAGG_SRC_ATTR || c.derive != 0 || c.jleaf != 0 {
        return false;
    }
    // SAFETY: `spec.key` covers `spec.nkeys`; `spec.ext` is null-checked.
    unsafe {
        if spec.nkeys > 0 {
            let ent = if spec.nkeys > 1 && (*spec.key).src == SAGG_SRC_DIM {
                1usize
            } else {
                0usize
            };
            let k = &*spec.key.add(ent);
            if k.src == SAGG_SRC_ATTR && k.derive == 0 && k.jleaf == 0 && k.attno == c.attno {
                return true;
            }
        }
        if spec.ext.is_null() {
            return false;
        }
        let x = &*spec.ext;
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
    if schema.is_null() || c.src != SAGG_SRC_ATTR {
        return -1;
    }
    if vatt_is_json(c.attno) || c.jleaf > 0 {
        if vatt_is_json(c.attno) {
            return vatt_leaf(c.attno);
        }
        return c.jleaf - 1;
    }
    // SAFETY: `schema` is valid.
    unsafe {
        if c.attno <= 0 {
            return -1;
        }
        let ncols = (*schema).ncols.max(0) as usize;
        let cols = (*schema).cols.cast::<SiftColDef>();
        for i in 0..ncols {
            let d = &*cols.add(i);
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
    // SAFETY: `spec.derive` and `spec.ext` are valid per contract.
    unsafe {
        if c.derive > 0 {
            let d = &spec.derive[(c.derive - 1) as usize];
            if d.kind == SVD_PG_EXPR {
                let mut it: Box<CSiftAggPgItem> = Box::new(core::mem::zeroed());
                sift_agg_pgexpr_item(
                    ptr::from_ref(spec).cast(),
                    ptr::from_ref(d).cast(),
                    ptr::from_mut(it.as_mut()).cast(),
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
    expr: *const c_void,
    leaf_fn: fn(&PreaggPlanCand, c_int) -> bool,
    want_all: bool,
    check_attr: bool,
    err: *mut SiftErrBuf,
) -> bool {
    if expr.is_null() {
        return want_all;
    }
    let mut vars: *mut c_void = ptr::null_mut();
    // SAFETY: guarded `sift_agg_pgexpr_vars`.
    let ok = unsafe {
        sift_pg_pp_call_c(
            26,
            expr.cast_mut(),
            ptr::addr_of_mut!(vars).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            0,
            err,
        )
    };
    if !ok || has_err(err) {
        return want_all;
    }
    // SAFETY: `spec.ext` and `vars` are valid.
    unsafe {
        let x = &*spec.ext;
        let nv = pg_list_len(vars);
        let mut res = want_all;
        for i in 0..nv {
            let mut v = core::mem::zeroed();
            sift_pg_pp_node_view(pg_list_nth(vars, i), false, &mut v);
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
        pg_list_free(vars);
        res
    }
}

pub(super) unsafe fn spec_uses_no_lookup_elem_keys(
    spec: &CSiftAggSpec,
    pc: &PreaggPlanCand,
    err: *mut SiftErrBuf,
) -> bool {
    if spec.ext.is_null() {
        return true;
    }
    // SAFETY: `spec.key` and `spec.ext` are valid.
    unsafe {
        for i in 0..(spec.nkeys.max(0) as usize) {
            let k = &*spec.key.add(i);
            if k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == SIFT_AGG_JOINED_DIM {
                return false;
            }
            if lookup_col_match(spec, pc, ptr::null(), k, cand_leaf_is_key, false, false) {
                return false;
            }
        }
        let resid = (*spec.ext).resid;
        let nr = pg_list_len(resid);
        for i in 0..nr {
            if lookup_expr_match(
                spec,
                pc,
                ptr::null(),
                pg_list_nth(resid, i),
                cand_leaf_is_key,
                false,
                false,
                err,
            ) || has_err(err)
            {
                return false;
            }
        }
        true
    }
}

pub(super) unsafe fn lookup_dims_cover(
    spec: &CSiftAggSpec,
    pc: &PreaggPlanCand,
    schema: *const SiftColSchema,
    err: *mut SiftErrBuf,
) -> bool {
    if spec.ext.is_null() {
        return true;
    }
    // SAFETY: `spec.key` and `spec.ext` are valid.
    unsafe {
        let x = &*spec.ext;
        let jlen = pg_list_len(x.jexpr);
        for i in 0..(spec.nkeys.max(0) as usize) {
            let k = &*spec.key.add(i);
            if k.derive == 0 && k.src == SAGG_SRC_DIM && k.dim == SIFT_AGG_JOINED_DIM {
                if k.slot >= 0
                    && k.slot < jlen
                    && (!lookup_expr_match(
                        spec,
                        pc,
                        schema,
                        pg_list_nth(x.jexpr, k.slot),
                        cand_leaf_covered,
                        true,
                        true,
                        err,
                    ) || has_err(err))
                {
                    return false;
                }
            } else if !lookup_col_match(spec, pc, schema, k, cand_leaf_covered, true, true) {
                return false;
            }
        }
        let nr = pg_list_len(x.resid);
        for i in 0..nr {
            if !lookup_expr_match(
                spec,
                pc,
                schema,
                pg_list_nth(x.resid, i),
                cand_leaf_covered,
                true,
                true,
                err,
            ) || has_err(err)
            {
                return false;
            }
        }
        true
    }
}

pub(super) unsafe fn load_cand_lookup(
    entry: &mut PreaggPlanCand,
    heap: *mut c_void,
    base: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) {
    if entry.lookup_checked {
        return;
    }
    entry.lookup_checked = true;
    // SAFETY: guarded PG calls.
    unsafe {
        sift_pg_pp_note_stat(4);
        let mut def: *const CSiftPreaggIndexSpec = ptr::null();
        if lookup_ready_inner(heap, index, base, &mut def, err)
            && !has_err(err)
            && !def.is_null()
            && !(*def).lookup_decl.is_null()
        {
            let decl = &*(*def).lookup_decl;
            let mut schema: *const SiftColSchema = ptr::null();
            sift_pg_pp_rel_schema(
                heap,
                base,
                &mut schema,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            if has_err(err) {
                return;
            }
            entry.lookup_ready = true;
            entry.group_leaf = (*def).group_leaf;
            entry.lookup_ncols = (*def).plan.ncols;
            if (*def).plan.ncubes > 0 {
                entry.has_lookup_cube = true;
                entry.lookup_cube = (*def).plan.cube[0];
            }
            for i in 0..2 {
                entry.lookup_raw_leaf[i] = find_lookup_raw(schema, (*def).group_leaf, decl.raw[i]);
                entry.lookup_relid[i] = sift_pg_pp_rel_op(
                    8,
                    0,
                    ptr::null_mut(),
                    0,
                    decl.schema[i],
                    decl.relation[i],
                    err,
                ) as usize as u32;
                if has_err(err) {
                    return;
                }
            }
            let nc = (*def).plan.ncubes.max(0) as usize;
            let mut flags = Vec::with_capacity(nc);
            let mut leaves = Vec::with_capacity(nc);
            for k in 0..nc {
                let cd = &(*def).plan.cube[k];
                flags.push(cd.flags);
                leaves.push(&cd.dim_leaf[..usize::from(cd.ndims)]);
            }
            let (mask, overall) =
                analyze_lookup_cubes(entry.lookup_ncols, entry.lookup_raw_leaf, &flags, &leaves);
            entry.lookup_out_mask = mask;
            entry.has_overall_rollup = overall;
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn plan_cand_get(
    root: *mut c_void,
    heap: *mut c_void,
    base: *mut c_void,
    ix_oid: u32,
    ix_has_pred: bool,
    elem_unnest: bool,
    err: *mut SiftErrBuf,
) -> (PreaggPlanCand, Option<usize>, (u32, u32, u32), bool, u64) {
    // SAFETY: guarded PG calls.
    unsafe {
        let env = pg_env();
        let heap_oid = pg_rel_info(heap, false, err).oid;
        let base_oid = pg_rel_info(base, false, err).oid;
        let key = (heap_oid, base_oid, ix_oid);
        let mut plan_epoch = 0u64;
        let mut memo_cx_h: *mut sift_abi::HostMemCtx = ptr::null_mut();
        sift_rs_col_plan_memo(&mut plan_epoch, &mut memo_cx_h, err);
        let memo_cx: *mut c_void = memo_cx_h.cast();
        let (use_memo, slot_opt, cx) = if !memo_cx.is_null() {
            (true, None, memo_cx)
        } else {
            let ri = pg_plan_rel_info(root, ptr::null_mut(), err);
            if has_err(err) {
                return (PreaggPlanCand::default(), None, key, true, 0);
            }
            let si = ensure_glob_slot(ri.glob as usize, ri.glob_cx, err);
            (false, Some(si), ri.glob_cx)
        };
        let existing = with_caches(|pc| {
            if use_memo {
                if pc.memo_epoch != plan_epoch {
                    pc.memo_cands.clear();
                    pc.memo_epoch = plan_epoch;
                }
                pc.memo_cands.get(&key).cloned()
            } else {
                pc.slots[slot_opt.unwrap()]
                    .as_ref()
                    .and_then(|s| s.cands.get(&key).cloned())
            }
        });
        let mut entry = if let Some(e) = existing {
            if e.inval == env.inval && e.cid == env.cid {
                if e.is_list_lookup {
                    sift_pg_pp_note_stat(5);
                }
                if e.base_resolved || (!elem_unnest && !env.arms_noted) {
                    return (e, slot_opt, key, use_memo, plan_epoch);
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
        let index = sift_pg_pp_rel_op(
            1,
            ix_oid,
            ptr::null_mut(),
            ACCESS_SHARE_LOCK,
            ptr::null(),
            ptr::null(),
            err,
        );
        if has_err(err) || index.is_null() {
            return (entry, slot_opt, key, use_memo, plan_epoch);
        }
        let ri = pg_rel_info(index, false, err);
        if !has_err(err) {
            entry.is_list_lookup = ri.has_list_lookup;
            entry.has_unnest = ri.has_unnest;
            if elem_unnest || (!entry.is_list_lookup && !entry.has_unnest) || env.arms_noted {
                let mut rbase = ix_oid;
                sift_pg_pp_derived_op(
                    4,
                    heap,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut rbase,
                    ptr::null_mut(),
                    err,
                );
                if !has_err(err) {
                    entry.resolved_base_oid = rbase;
                    entry.base_resolved = true;
                    if rbase == base_oid {
                        let old = pg_mcxt_switch(cx);
                        entry.relname =
                            sift_pg_pp_list_bms(11, ri.relname.cast_mut().cast(), 0, 0, err)
                                as usize;
                        if !has_err(err) && ix_has_pred && !ri.indpred.is_null() {
                            entry.indpred = sift_pg_pp_list_bms(10, ri.indpred, 0, 0, err) as usize;
                        }
                        if !has_err(err) && entry.has_unnest {
                            let mut sc: *const SiftColSchema = ptr::null();
                            sift_pg_pp_rel_schema(
                                heap,
                                base,
                                &mut sc,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                err,
                            );
                            if !has_err(err) {
                                entry.group_leaf = sift_preagg_find_group(sc.cast(), ri.unnest_opt);
                            }
                        }
                        pg_mcxt_switch(old);
                    }
                }
            }
        }
        let mut ce = SiftErrBuf::zeroed();
        sift_pg_pp_rel_op(
            3,
            0,
            index,
            100 + ACCESS_SHARE_LOCK,
            ptr::null(),
            ptr::null(),
            &mut ce,
        );
        save_cand(use_memo, plan_epoch, slot_opt, key, &entry);
        (entry, slot_opt, key, use_memo, plan_epoch)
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
