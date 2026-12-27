//! Pure-Rust logic for `src/agg/join/rels.c`:
//! per-planning relation ownership/volatility/path-raises cache and target/batch helpers.

use crate::agg_join::host::AggJoinOp;
use std::cell::RefCell;
use std::collections::HashMap;

use crate::agg_join::host::JoinHost;
use crate::agg_join::host::NTAG_PARAM;
use crate::agg_join::host::NTAG_PHV;
use crate::agg_join::host::NTAG_SUBLINK;
use crate::agg_join::host::NTAG_SUBPLAN;
use crate::agg_join::host::NTAG_VAR;
use crate::agg_join::host::PTAG_APPEND;
use crate::agg_join::host::PTAG_CUSTOM;
use crate::agg_join::host::PTAG_SUBQUERY;
use crate::agg_join::host::RELOPT_KIND_BASEREL;
use crate::agg_join::host::RELOPT_KIND_OTHER_MEMBER_REL;
use crate::agg_join::host::RTE_KIND_FUNCTION;
use crate::agg_join::host::RTE_KIND_SUBQUERY;
use crate::agg_join::host::RelSet;

// Module-local ext ops for rels.c
pub(crate) const RELS_EXT_REGISTER_RESET: u32 = 120;
pub(crate) const RELS_EXT_DECIDE_REL_INFO: u32 = 121;
pub(crate) const RELS_EXT_DB_STORE_READY: u32 = 122;
pub(crate) const RELS_EXT_VOL_RTE_CHECK: u32 = 123;
pub(crate) const RELS_EXT_BATCH_PATH_INFO: u32 = 124;
pub(crate) const RELS_EXT_TLIST_EXPR: u32 = 125;

#[derive(Default)]
struct PlanRelsState {
    root: u64,
    decided: RelSet,
    owned: RelSet,
    touched: RelSet,
    vol_rte_checked: RelSet,
    vol_rte: RelSet,
    vol_ri_checked: RelSet,
    vol_ri: RelSet,
    join_quals_checked: bool,
    join_quals_raise: bool,
    path_raises: HashMap<u64, (u64, bool)>,
    try_fact_calls: i64,
}

impl PlanRelsState {
    fn reset_for(&mut self, root: u64) {
        self.root = root;
        self.decided = RelSet::empty();
        self.owned = RelSet::empty();
        self.touched = RelSet::empty();
        self.vol_rte_checked = RelSet::empty();
        self.vol_rte = RelSet::empty();
        self.vol_ri_checked = RelSet::empty();
        self.vol_ri = RelSet::empty();
        self.join_quals_checked = false;
        self.join_quals_raise = false;
        self.path_raises.clear();
    }
}

thread_local! {
    static PLAN_RELS: RefCell<PlanRelsState> = RefCell::new(PlanRelsState::default());
}

/// Invoked from PostgreSQL's `MemoryContextCallback` when `root->planner_cxt` resets.
pub fn reset_plan_rels_if(root: u64) {
    PLAN_RELS.with(|cell| {
        let mut st = cell.borrow_mut();
        if root == 0 || st.root == root {
            st.reset_for(0);
        }
    });
}

pub fn note_try_fact_call() {
    PLAN_RELS.with(|cell| {
        cell.borrow_mut().try_fact_calls += 1;
    });
}

pub fn test_try_fact_calls(reset: bool) -> i64 {
    PLAN_RELS.with(|cell| {
        let mut st = cell.borrow_mut();
        let n = st.try_fact_calls;
        if reset {
            st.try_fact_calls = 0;
        }
        n
    })
}

fn ensure_root<H: JoinHost>(h: &H, root: u64) -> Result<(), H::Error> {
    let need_reset = PLAN_RELS.with(|cell| cell.borrow().root != root);
    if need_reset {
        let _ = h.ext(RELS_EXT_REGISTER_RESET, root, 0, 0, &[], &[], &mut [])?;
        PLAN_RELS.with(|cell| cell.borrow_mut().reset_for(root));
    }
    Ok(())
}

pub(crate) fn search_quals_raise<H: JoinHost>(h: &H, root: u64) -> Result<bool, H::Error> {
    ensure_root(h, root)?;
    let cached = PLAN_RELS.with(|cell| {
        let st = cell.borrow();
        if st.join_quals_checked {
            Some(st.join_quals_raise)
        } else {
            None
        }
    });
    if let Some(v) = cached {
        return Ok(v);
    }
    let all_bms = h.pg(AggJoinOp::RootInfo as u32, root, 0, 0)?[0];
    let raises = h.pg(AggJoinOp::DimQualsRaise as u32, root, all_bms, 0)?[0] != 0;
    PLAN_RELS.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.root == root {
            st.join_quals_checked = true;
            st.join_quals_raise = raises;
        }
    });
    Ok(raises)
}

pub fn path_raises_lookup<H: JoinHost>(
    h: &H,
    root: u64,
    path: u64,
    target: u64,
) -> Result<Option<bool>, H::Error> {
    ensure_root(h, root)?;
    Ok(PLAN_RELS.with(|cell| {
        let st = cell.borrow();
        st.path_raises
            .get(&path)
            .and_then(|&(t, r)| if t == target { Some(r) } else { None })
    }))
}

pub fn path_raises_store<H: JoinHost>(
    h: &H,
    root: u64,
    path: u64,
    target: u64,
    raises: bool,
) -> Result<(), H::Error> {
    ensure_root(h, root)?;
    PLAN_RELS.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.root == root {
            st.path_raises.insert(path, (target, raises));
        }
    });
    Ok(())
}

fn decide_rel<H: JoinHost>(h: &H, root: u64, rel_ptr: u64) -> Result<(), H::Error> {
    let info = h.ext(
        RELS_EXT_DECIDE_REL_INFO,
        root,
        rel_ptr,
        0,
        &[],
        &[],
        &mut [],
    )?;
    let relid = (info[0] & 0xffff_ffff) as u32;
    let mut owner = ((info[0] >> 32) & 1) != 0;
    let sifted = ((info[0] >> 33) & 1) != 0;
    let live_parts_bms = info[1];
    if !owner && live_parts_bms != 0 {
        let parts = h.bms_read(live_parts_bms)?;
        for part in parts.members() {
            let child = h.ext(
                RELS_EXT_DECIDE_REL_INFO,
                root,
                rel_ptr,
                (part + 1) as i32,
                &[],
                &[],
                &mut [],
            )?;
            let child_ptr = child[0];
            let child_relid = child[1] as u32;
            let already = PLAN_RELS.with(|c| c.borrow().decided.contains(child_relid));
            if !already && child_ptr != 0 {
                decide_rel(h, root, child_ptr)?;
            }
            owner = PLAN_RELS.with(|c| c.borrow().owned.contains(child_relid));
            if owner {
                break;
            }
        }
    }
    PLAN_RELS.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.root == root {
            st.decided.insert(relid);
            if owner {
                st.owned.insert(relid);
            }
            if owner || sifted {
                st.touched.insert(relid);
            }
        }
    });
    Ok(())
}

fn is_decidable<H: JoinHost>(h: &H, rel_ptr: u64) -> Result<bool, H::Error> {
    if rel_ptr == 0 {
        return Ok(false);
    }
    let reloptkind = (h.pg(AggJoinOp::RelInfo as u32, rel_ptr, 0, 0)?[0] & 0xff) as u32;
    Ok(reloptkind == RELOPT_KIND_BASEREL || reloptkind == RELOPT_KIND_OTHER_MEMBER_REL)
}

pub(crate) fn rels_have_index<H: JoinHost>(
    h: &H,
    root: u64,
    relids_bms: u64,
) -> Result<bool, H::Error> {
    let ready = h.ext(RELS_EXT_DB_STORE_READY, 0, 0, 0, &[], &[], &mut [])?;
    if ready[0] == 0 || ready[1] == 0 {
        return Ok(false);
    }
    ensure_root(h, root)?;
    let relids = h.bms_read(relids_bms)?;
    let need_scan = PLAN_RELS.with(|c| !relids.is_subset(&c.borrow().decided));
    if need_scan {
        for id in relids.members() {
            let already = PLAN_RELS.with(|c| c.borrow().decided.contains(id));
            if !already {
                let r = h.pg(AggJoinOp::RootRel as u32, root, 0, id as i32)?[0];
                if is_decidable(h, r)? {
                    decide_rel(h, root, r)?;
                }
            }
        }
    }
    Ok(PLAN_RELS.with(|c| relids.overlaps(&c.borrow().owned)))
}

pub(crate) fn query_touches_sift<H: JoinHost>(h: &H, root: u64) -> Result<bool, H::Error> {
    let ready = h.ext(RELS_EXT_DB_STORE_READY, 0, 0, 0, &[], &[], &mut [])?;
    if ready[0] == 0 {
        return Ok(false);
    }
    ensure_root(h, root)?;
    let arr_size = h.pg(AggJoinOp::RootInfo as u32, root, 0, 0)?[1] as i32;
    for i in 1..arr_size {
        let already = PLAN_RELS.with(|c| c.borrow().decided.contains(i as u32));
        if !already {
            let r = h.pg(AggJoinOp::RootRel as u32, root, 0, i)?[0];
            if is_decidable(h, r)? {
                decide_rel(h, root, r)?;
            }
        }
    }
    Ok(PLAN_RELS.with(|c| !c.borrow().touched.is_empty()))
}

pub(crate) fn child_resno<H: JoinHost>(
    h: &H,
    tlist: u64,
    varno: u32,
    varattno: i32,
) -> Result<i32, H::Error> {
    for te in h.list_ptrs(tlist)? {
        let info = h.ext(RELS_EXT_TLIST_EXPR, te, 0, 0, &[], &[], &mut [])?;
        let expr = info[0];
        let resno = info[1] as i32;
        if h.node_tag(expr)? == NTAG_VAR {
            let vi = h.pg(AggJoinOp::VarInfo as u32, expr, 0, 0)?;
            if (vi[0] & 0xffff_ffff) as u32 == varno && (vi[0] >> 32) as i32 == varattno {
                return Ok(resno);
            }
        }
    }
    Ok(0)
}

pub(crate) fn target_has<H: JoinHost>(
    h: &H,
    target_exprs: u64,
    varno: u32,
    varattno: i32,
) -> Result<bool, H::Error> {
    for e in h.list_ptrs(target_exprs)? {
        if h.node_tag(e)? == NTAG_VAR {
            let vi = h.pg(AggJoinOp::VarInfo as u32, e, 0, 0)?;
            if (vi[0] & 0xffff_ffff) as u32 == varno && (vi[0] >> 32) as i32 == varattno {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn relids_have_volatile_cached<H: JoinHost, F>(
    h: &H,
    root: u64,
    relids_bms: u64,
    is_quals: bool,
    mut check_rti: F,
) -> Result<bool, H::Error>
where
    F: FnMut(&H, u32) -> Result<bool, H::Error>,
{
    ensure_root(h, root)?;
    let relids = h.bms_read(relids_bms)?;
    let need = PLAN_RELS.with(|c| {
        let st = c.borrow();
        let checked = if is_quals {
            &st.vol_ri_checked
        } else {
            &st.vol_rte_checked
        };
        !relids.is_subset(checked)
    });
    if need {
        for rti in relids.members() {
            let already = PLAN_RELS.with(|c| {
                let st = c.borrow();
                let checked = if is_quals {
                    &st.vol_ri_checked
                } else {
                    &st.vol_rte_checked
                };
                checked.contains(rti)
            });
            if !already {
                let vol = check_rti(h, rti)?;
                PLAN_RELS.with(|c| {
                    let mut st = c.borrow_mut();
                    if st.root == root {
                        if is_quals {
                            st.vol_ri_checked.insert(rti);
                            if vol {
                                st.vol_ri.insert(rti);
                            }
                        } else {
                            st.vol_rte_checked.insert(rti);
                            if vol {
                                st.vol_rte.insert(rti);
                            }
                        }
                    }
                });
            }
        }
    }
    Ok(PLAN_RELS.with(|c| {
        let st = c.borrow();
        let set = if is_quals { &st.vol_ri } else { &st.vol_rte };
        relids.overlaps(set)
    }))
}

pub(crate) fn relids_have_volatile_rte<H: JoinHost>(
    h: &H,
    root: u64,
    relids_bms: u64,
) -> Result<bool, H::Error> {
    relids_have_volatile_cached(h, root, relids_bms, false, |host, rti| {
        Ok(host.ext(
            RELS_EXT_VOL_RTE_CHECK,
            root,
            0,
            rti as i32,
            &[],
            &[],
            &mut [],
        )?[0]
            != 0)
    })
}

pub(crate) fn relids_have_volatile_quals<H: JoinHost>(
    h: &H,
    root: u64,
    relids_bms: u64,
) -> Result<bool, H::Error> {
    relids_have_volatile_cached(h, root, relids_bms, true, |host, rti| {
        let r = host.pg(AggJoinOp::RootRel as u32, root, 0, rti as i32)?[0];
        if r == 0 {
            return Ok(false);
        }
        let bri = host.pg(AggJoinOp::RelInfo as u32, r, 0, 0)?[2];
        Ok(bri != 0 && host.pg(AggJoinOp::ContainVolatile as u32, bri, 0, 0)?[0] != 0)
    })
}

fn expr_vars_in_targets<H: JoinHost>(
    h: &H,
    n: u64,
    ot_exprs: u64,
    it_exprs: u64,
    allow_inner: bool,
) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(true);
    }
    match h.node_tag(n)? {
        NTAG_VAR => {
            let vi = h.pg(AggJoinOp::VarInfo as u32, n, 0, 0)?;
            let varno = (vi[0] & 0xffff_ffff) as u32;
            let varattno = (vi[0] >> 32) as i32;
            let level = (vi[1] >> 32) as u32;
            if level != 0 {
                return Ok(false);
            }
            if target_has(h, ot_exprs, varno, varattno)? {
                return Ok(true);
            }
            Ok(allow_inner && target_has(h, it_exprs, varno, varattno)?)
        }
        NTAG_SUBLINK | NTAG_SUBPLAN | NTAG_PHV => Ok(false),
        NTAG_PARAM => {
            let pk = h.pg(AggJoinOp::ParamInfo as u32, n, 0, 0)?[0] as u32;
            // PARAM_EXEC == 1
            Ok(pk != 1)
        }
        _ => {
            let children_list = h.pg(AggJoinOp::WalkExprChildren as u32, n, 0, 0)?[0];
            for ch in h.list_ptrs(children_list)? {
                if !expr_vars_in_targets(h, ch, ot_exprs, it_exprs, allow_inner)? {
                    return Ok(false);
                }
            }
            Ok(true)
        }
    }
}

pub(crate) fn join_expr_in_targets<H: JoinHost>(
    h: &H,
    n: u64,
    ot_exprs: u64,
    it_exprs: u64,
    allow_inner: bool,
) -> Result<bool, H::Error> {
    if n == 0 {
        return Ok(true);
    }
    if h.pg(AggJoinOp::ContainVolatile as u32, n, 0, 0)?[0] != 0 {
        return Ok(false);
    }
    expr_vars_in_targets(h, n, ot_exprs, it_exprs, allow_inner)
}

pub(crate) fn batch_path_rows<H: JoinHost>(h: &H, path: u64) -> Result<f64, H::Error> {
    let pi = h.path_info(path)?;
    if pi.tag == PTAG_CUSTOM {
        let info = h.ext(RELS_EXT_BATCH_PATH_INFO, path, 0, 0, &[], &[], &mut [])?;
        return Ok(f64::from_bits(info[0]));
    }
    if pi.tag == PTAG_SUBQUERY {
        let info = h.ext(RELS_EXT_BATCH_PATH_INFO, path, 1, 0, &[], &[], &mut [])?;
        if info[0] == 0 {
            return Ok(0.0);
        }
        let sub = info[1];
        let path_rows = f64::from_bits(info[2]);
        let exprs = h.list_ptrs(info[3])?;
        let sub_exprs_n =
            h.ext(RELS_EXT_BATCH_PATH_INFO, sub, 2, 0, &[], &[], &mut [])?[0] as usize;
        if exprs.len() != sub_exprs_n {
            return Ok(0.0);
        }
        for (i, &e) in exprs.iter().enumerate() {
            if h.node_tag(e)? != NTAG_VAR {
                return Ok(0.0);
            }
            let attno = (h.pg(AggJoinOp::VarInfo as u32, e, 0, 0)?[0] >> 32) as i32;
            if attno != (i as i32) + 1 {
                return Ok(0.0);
            }
        }
        return Ok(path_rows.min(batch_path_rows(h, sub)?));
    }
    if pi.tag == PTAG_APPEND && !pi.parallel_aware {
        let path_rows =
            f64::from_bits(h.ext(RELS_EXT_BATCH_PATH_INFO, path, 3, 0, &[], &[], &mut [])?[0]);
        let mut rows = 0.0f64;
        for sub in h.list_ptrs(h.pg(AggJoinOp::PathChildren as u32, path, 0, 0)?[0])? {
            rows += batch_path_rows(h, sub)?;
        }
        return Ok(rows.min(path_rows));
    }
    Ok(0.0)
}

pub(crate) fn collect_lateral<H: JoinHost>(
    h: &H,
    root: u64,
    base_bms: u64,
    topk: bool,
) -> Result<(u64, u64), H::Error> {
    let has_lat = h.pg(AggJoinOp::RootInfo as u32, root, 1, 0)?[0] != 0;
    if !has_lat {
        return Ok((0, 0));
    }
    let base = h.bms_read(base_bms)?;
    let mut lat_fns = RelSet::empty();
    let mut lat_non_subq = RelSet::empty();
    for r in base.members() {
        let rel = h.pg(AggJoinOp::RootRel as u32, root, 0, r as i32)?[0];
        if rel == 0 {
            continue;
        }
        let info = h.pg(AggJoinOp::RelInfo as u32, rel, 2, 0)?;
        let lat_bms = info[0];
        if lat_bms == 0 {
            continue;
        }
        let reloptkind = (info[1] & 0xff) as u32;
        let rtekind = ((info[1] >> 8) & 0xff) as u32;
        if rtekind != RTE_KIND_SUBQUERY {
            lat_non_subq.insert(r);
        }
        if !topk && reloptkind == RELOPT_KIND_BASEREL && rtekind == RTE_KIND_FUNCTION {
            let lat_set = h.bms_read(lat_bms)?;
            if lat_set.is_singleton() {
                lat_fns.insert(r);
            }
        }
    }
    Ok((h.bms_build(&lat_fns)?, h.bms_build(&lat_non_subq)?))
}

pub(crate) fn fact_needs_elem<H: JoinHost>(
    h: &H,
    root: u64,
    lat_non_subq_bms: u64,
    fact_relid: u32,
) -> Result<bool, H::Error> {
    let set = h.bms_read(lat_non_subq_bms)?;
    for e in set.members() {
        if e == fact_relid {
            continue;
        }
        let erel = h.pg(AggJoinOp::RootRel as u32, root, 0, e as i32)?[0];
        if erel == 0 {
            continue;
        }
        let lat_bms = h.pg(AggJoinOp::RelInfo as u32, erel, 2, 0)?[0];
        if h.bms_read(lat_bms)?.contains(fact_relid) {
            return Ok(true);
        }
    }
    Ok(false)
}
