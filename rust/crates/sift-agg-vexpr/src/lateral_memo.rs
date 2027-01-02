//! Safe lateral subquery planning memoization registry and keyed-plan retry
//! state machine moved out of `src/agg/lateral_memo.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use crate::ast::{PgAstHost, PgPtr, RTEK_CTE, RTEK_FUNCTION};

use core::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

pub const SIFT_DEFERRED_LOC_BASE: i32 = -100000;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct LatDimPlanSnap {
    pub sub: PgPtr,
    pub subpath: PgPtr,
}

#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct LatKeyedPlanSnap {
    pub planned: PgPtr,
    pub final_path: PgPtr,
    pub outerjoinpath: PgPtr,
    pub run_cost: f64,
}

#[derive(Clone, Debug)]
pub struct DimMemoEntry {
    pub dq: PgPtr,
    pub ix_oid: u32,
    pub attrs: PgPtr,
    pub unread: bool,
    pub ranked: bool,
    pub ok: bool,
    pub plan: LatDimPlanSnap,
}

#[derive(Clone, Debug)]
pub struct KeyedMemoEntry {
    pub kq: PgPtr,
    pub attrs: PgPtr,
    pub cte_plans: Vec<u64>,
    pub ok: bool,
    pub plan: LatKeyedPlanSnap,
}

#[derive(Default, Debug)]
struct GlobMemo {
    glob: PgPtr,
    dims: RefCell<Vec<DimMemoEntry>>,
    keyed: RefCell<Vec<KeyedMemoEntry>>,
}

/// Only the registry owns the query. A reset invalidates every outstanding handle,
/// even when the next planner reuses the same address.
#[derive(Debug)]
pub struct QueryMemo(Weak<GlobMemo>);

impl QueryMemo {
    pub fn is_live(&self) -> bool {
        self.0.strong_count() != 0
    }

    fn clear(&self) {
        if let Some(q) = self.0.upgrade() {
            q.dims.borrow_mut().clear();
            q.keyed.borrow_mut().clear();
        }
    }

    pub fn dims(&self) -> Vec<DimMemoEntry> {
        self.0.upgrade().map_or_else(Vec::new, |q| q.dims.borrow().clone())
    }

    pub fn keyed(&self) -> Vec<KeyedMemoEntry> {
        self.0.upgrade().map_or_else(Vec::new, |q| q.keyed.borrow().clone())
    }

    pub fn push_dim(&self, entry: DimMemoEntry) {
        if let Some(q) = self.0.upgrade() {
            q.dims.borrow_mut().insert(0, entry);
        }
    }

    pub fn push_keyed(&self, entry: KeyedMemoEntry) {
        if let Some(q) = self.0.upgrade() {
            q.keyed.borrow_mut().insert(0, entry);
        }
    }
}

#[derive(Default, Debug)]
pub struct LateralMemoRegistry {
    globs: RefCell<Vec<Rc<GlobMemo>>>,
    dim_subq_plans: Cell<i64>,
    keyed_subq_plans: Cell<i64>,
    dim_memo_hits: Cell<i64>,
    keyed_memo_hits: Cell<i64>,
}

impl LateralMemoRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn ensure_glob(&self, glob: PgPtr) -> (QueryMemo, bool) {
        let mut globs = self.globs.borrow_mut();
        if let Some(q) = globs.iter().find(|q| q.glob == glob) {
            return (QueryMemo(Rc::downgrade(q)), false);
        }
        let q = Rc::new(GlobMemo { glob, ..Default::default() });
        let handle = QueryMemo(Rc::downgrade(&q));
        globs.push(q);
        (handle, true)
    }

    pub fn remove_glob(&self, glob: PgPtr) {
        let mut globs = self.globs.borrow_mut();
        if let Some(pos) = globs.iter().position(|g| g.glob == glob) {
            globs.swap_remove(pos);
        }
    }

    pub fn note_dim_plan(&self) {
        self.dim_subq_plans.set(self.dim_subq_plans.get() + 1);
    }
    fn note_keyed_plan(&self) {
        self.keyed_subq_plans.set(self.keyed_subq_plans.get() + 1);
    }
    fn note_dim_hit(&self) {
        self.dim_memo_hits.set(self.dim_memo_hits.get() + 1);
    }
    pub fn note_keyed_hit(&self) {
        self.keyed_memo_hits.set(self.keyed_memo_hits.get() + 1);
    }
    pub fn take_stats(&self, reset: bool) -> (i64, i64, i64, i64) {
        let read = |n: &Cell<i64>| if reset { n.take() } else { n.get() };
        (
            read(&self.dim_subq_plans),
            read(&self.keyed_subq_plans),
            read(&self.dim_memo_hits),
            read(&self.keyed_memo_hits),
        )
    }
}

fn query_memo<H: LateralMemoHost>(
    reg: &LateralMemoRegistry,
    root: PgPtr,
    h: &mut H,
) -> Result<(QueryMemo, PgPtr), H::Err> {
    let (glob, cxt) = h.root_glob_cxt(root)?;
    let (memo, created) = reg.ensure_glob(glob);
    if created && let Err(err) = h.register_glob_cb(glob, cxt) {
        if memo.is_live() {
            reg.remove_glob(glob);
        }
        return Err(err);
    }
    Ok((memo, cxt))
}

/// Host callbacks for lateral memo lookup/planning.
pub trait LateralMemoHost: PgAstHost {
    fn root_glob_cxt(&mut self, root: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err>;
    fn register_glob_cb(&mut self, glob: PgPtr, cxt: PgPtr) -> Result<(), Self::Err>;
    fn root_parent(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err>;
    /// The id of the plan that `owner` made for the CTE that `rte` reads; PostgreSQL gives an id to no second plan.
    fn cte_plan_id(&mut self, owner: PgPtr, rte: PgPtr) -> Result<u64, Self::Err>;
    fn bms_equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err>;
    fn bms_is_subset(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err>;
    fn call_superset(&mut self, build_sup: PgPtr, sup_arg: PgPtr, have: PgPtr) -> Result<PgPtr, Self::Err>;
    fn copy_in_cxt(&mut self, cxt: PgPtr, q: PgPtr, attrs: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err>;
    fn rtf_has_deferred_loc(&mut self, functions: PgPtr) -> Result<bool, Self::Err>;
    fn plan_keyed_once(&mut self, root: PgPtr, kq: PgPtr, entry: PgPtr) -> Result<(bool, LatKeyedPlanSnap), Self::Err>;
    fn path_has_func_scan(&mut self, path: PgPtr) -> Result<bool, Self::Err>;
    /// PostgreSQL renumbers the append relations of a planner state in place when it puts its plan into the
    /// statement, so the plan of a state that lists any, at any level, has one place there and no other.
    fn fits_one_place(&mut self, planned: PgPtr) -> Result<bool, Self::Err>;
    fn copy_obj(&mut self, node: PgPtr) -> Result<PgPtr, Self::Err>;
    fn fence_deferred_keys_on(&mut self, kq_fenced: PgPtr) -> Result<bool, Self::Err>;
}

/// The plan of the CTE that each `RTE_CTE` of `keys->rtable` reads.
pub(crate) fn collect_keyed_cte_plans<H: LateralMemoHost>(
    h: &mut H,
    root: PgPtr,
    keys: PgPtr,
) -> Result<Vec<PgPtr>, H::Err> {
    let rt = h.query_rtable(keys)?;
    let mut plans = Vec::new();
    for rte in h.list_items(rt)? {
        let info = h.rte_info(rte)?;
        if info.kind != RTEK_CTE {
            continue;
        }
        let mut p = root;
        let up = info.ctelevelsup.saturating_sub(2);
        for _ in 0..up {
            if p == 0 {
                break;
            }
            p = h.root_parent(p)?;
        }
        plans.push(h.cte_plan_id(p, rte)?);
    }
    Ok(plans)
}

/// Checks whether `keys` has a lateral `RTE_FUNCTION` carrying a deferred-fenced SRF location.
pub(crate) fn keys_has_deferred_srf<H: LateralMemoHost>(h: &mut H, keys: PgPtr) -> Result<bool, H::Err> {
    if keys == 0 {
        return Ok(false);
    }
    let rt = h.query_rtable(keys)?;
    for rte in h.list_items(rt)? {
        let info = h.rte_info(rte)?;
        if info.lateral && info.kind == RTEK_FUNCTION && h.rtf_has_deferred_loc(info.functions)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug)]
pub struct MemoFindDimArgs<'a> {
    pub reg: &'a LateralMemoRegistry,
    pub root: PgPtr,
    pub dq: PgPtr,
    pub ix_oid: u32,
    pub attrs: PgPtr,
    pub unread: bool,
    pub ranked: bool,
    pub build_sup: PgPtr,
    pub sup_arg: PgPtr,
}

/// Implements `sift_agg_lateral_memo_find_dim`.
pub fn memo_find_dim<H: LateralMemoHost>(
    args: MemoFindDimArgs<'_>,
    h: &mut H,
) -> Result<Option<(bool, LatDimPlanSnap)>, H::Err> {
    let (memo, _) = query_memo(args.reg, args.root, h)?;
    let snapshot = memo.dims();
    for e in &snapshot {
        if e.unread == args.unread
            && e.ranked == args.ranked
            && e.ix_oid == args.ix_oid
            && h.bms_equal(e.attrs, args.attrs)?
            && h.equal_nodes(e.dq, args.dq)?
        {
            args.reg.note_dim_hit();
            return Ok(Some((e.ok, e.plan)));
        }
    }
    if !args.unread && !args.ranked && args.build_sup != 0 {
        for e in &snapshot {
            if !e.ok || e.unread || e.ranked || e.ix_oid != args.ix_oid {
                continue;
            }
            if h.bms_equal(e.attrs, args.attrs)? || !h.bms_is_subset(args.attrs, e.attrs)? {
                continue;
            }
            let sup = h.call_superset(args.build_sup, args.sup_arg, e.attrs)?;
            if !memo.is_live() {
                return Ok(None);
            }
            if sup != 0 && h.equal_nodes(e.dq, sup)? {
                args.reg.note_dim_hit();
                return Ok(Some((true, e.plan)));
            }
        }
    }
    Ok(None)
}

#[derive(Debug)]
pub struct MemoPutDimArgs<'a> {
    pub reg: &'a LateralMemoRegistry,
    pub root: PgPtr,
    pub dq: PgPtr,
    pub ix_oid: u32,
    pub attrs: PgPtr,
    pub unread: bool,
    pub ranked: bool,
    pub ok: bool,
    pub plan: LatDimPlanSnap,
}

/// Implements `sift_agg_lateral_memo_put_dim`.
pub fn memo_put_dim<H: LateralMemoHost>(args: MemoPutDimArgs<'_>, h: &mut H) -> Result<(), H::Err> {
    let (memo, cxt) = query_memo(args.reg, args.root, h)?;
    if !memo.is_live() || h.fits_one_place(args.plan.sub)? {
        return Ok(());
    }
    let (dq_copy, attrs_copy) = h.copy_in_cxt(cxt, args.dq, args.attrs)?;
    memo.push_dim(DimMemoEntry {
        dq: dq_copy,
        ix_oid: args.ix_oid,
        attrs: attrs_copy,
        unread: args.unread,
        ranked: args.ranked,
        ok: args.ok,
        plan: args.plan,
    });
    Ok(())
}

#[derive(Debug)]
pub struct MemoPlanKeyedArgs<'a> {
    pub reg: &'a LateralMemoRegistry,
    pub root: PgPtr,
    pub kq: PgPtr,
    pub keys: PgPtr,
    pub attrs: PgPtr,
    pub entry: PgPtr,
    pub build_sup: PgPtr,
    pub sup_arg: PgPtr,
}

/// Implements `sift_agg_lateral_memo_plan_keyed`.
pub fn memo_plan_keyed<H: LateralMemoHost>(
    args: MemoPlanKeyedArgs<'_>,
    h: &mut H,
) -> Result<(bool, LatKeyedPlanSnap), H::Err> {
    let (memo, cxt) = query_memo(args.reg, args.root, h)?;
    let cte_plans = collect_keyed_cte_plans(h, args.root, args.keys)?;
    let snapshot = memo.keyed();
    for e in &snapshot {
        if e.cte_plans == cte_plans && h.bms_equal(e.attrs, args.attrs)? && h.equal_nodes(e.kq, args.kq)? {
            args.reg.note_keyed_hit();
            return Ok((e.ok, e.plan));
        }
    }
    if args.build_sup != 0 {
        for e in &snapshot {
            if !e.ok || e.cte_plans != cte_plans {
                continue;
            }
            if h.bms_equal(e.attrs, args.attrs)? || !h.bms_is_subset(args.attrs, e.attrs)? {
                continue;
            }
            let sup = h.call_superset(args.build_sup, args.sup_arg, e.attrs)?;
            if !memo.is_live() {
                return Ok((false, LatKeyedPlanSnap::default()));
            }
            if sup != 0 && h.equal_nodes(e.kq, sup)? {
                args.reg.note_keyed_hit();
                return Ok((true, e.plan));
            }
        }
    }

    let kq_key = h.copy_obj(args.kq)?;
    args.reg.note_keyed_plan();
    let (mut ok, mut plan) = h.plan_keyed_once(args.root, args.kq, args.entry).inspect_err(|_| memo.clear())?;
    if !memo.is_live() {
        return Ok((false, LatKeyedPlanSnap::default()));
    }
    if ok && keys_has_deferred_srf(h, args.keys)? && h.path_has_func_scan(plan.outerjoinpath)? {
        let kq_fenced = h.copy_obj(kq_key)?;
        if h.fence_deferred_keys_on(kq_fenced)? {
            let (fok, fplan) = h.plan_keyed_once(args.root, kq_fenced, args.entry).inspect_err(|_| memo.clear())?;
            ok = fok;
            plan = fplan;
        }
    }
    if !memo.is_live() {
        return Ok((false, LatKeyedPlanSnap::default()));
    }
    if ok && h.fits_one_place(plan.planned)? {
        return Ok((ok, plan));
    }
    let (kq_copy, attrs_copy) = h.copy_in_cxt(cxt, kq_key, args.attrs)?;
    if !memo.is_live() {
        return Ok((false, LatKeyedPlanSnap::default()));
    }
    memo.push_keyed(KeyedMemoEntry { kq: kq_copy, attrs: attrs_copy, cte_plans, ok, plan });
    Ok((ok, plan))
}
