//! Safe lateral subquery planning memoization registry and keyed-plan retry
//! state machine moved out of `src/agg/lateral_memo.c`.
//!
//! 100% `#![forbid(unsafe_code)]`.

use crate::ast::PgAstHost;
use crate::ast::PgPtr;
use crate::ast::RTEK_CTE;
use crate::ast::RTEK_FUNCTION;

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
    pub cte_roots: Vec<PgPtr>,
    pub ok: bool,
    pub plan: LatKeyedPlanSnap,
}

#[derive(Default, Debug)]
struct GlobMemo {
    glob: PgPtr,

    dims: Vec<DimMemoEntry>,
    keyed: Vec<KeyedMemoEntry>,
}

/// Backend-local lateral planner memo registry keyed by `PlannerGlobal*`.
#[derive(Default, Debug)]
pub struct LateralMemoRegistry {
    globs: Vec<GlobMemo>,
    pub dim_subq_plans: i64,
    pub keyed_subq_plans: i64,
    pub dim_memo_hits: i64,
    pub keyed_memo_hits: i64,
}

impl LateralMemoRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub(crate) fn ensure_glob(&mut self, glob: PgPtr) -> (usize, bool) {
        if let Some(pos) = self.globs.iter().position(|g| g.glob == glob) {
            return (pos, false);
        }
        self.globs.push(GlobMemo {
            glob,

            dims: Vec::new(),
            keyed: Vec::new(),
        });
        (self.globs.len() - 1, true)
    }

    pub fn remove_glob(&mut self, glob: PgPtr) {
        if let Some(pos) = self.globs.iter().position(|g| g.glob == glob) {
            self.globs.swap_remove(pos);
        }
    }

    pub fn dims_of(&self, glob: PgPtr) -> &[DimMemoEntry] {
        self.globs
            .iter()
            .find(|g| g.glob == glob)
            .map_or(&[], |g| &g.dims)
    }

    pub fn keyed_of(&self, glob: PgPtr) -> &[KeyedMemoEntry] {
        self.globs
            .iter()
            .find(|g| g.glob == glob)
            .map_or(&[], |g| &g.keyed)
    }

    pub fn push_dim(&mut self, glob: PgPtr, _cxt: PgPtr, entry: DimMemoEntry) {
        let (idx, _) = self.ensure_glob(glob);
        self.globs[idx].dims.insert(0, entry);
    }

    pub fn push_keyed(&mut self, glob: PgPtr, _cxt: PgPtr, entry: KeyedMemoEntry) {
        let (idx, _) = self.ensure_glob(glob);
        self.globs[idx].keyed.insert(0, entry);
    }

    pub fn note_dim_plan(&mut self) {
        self.dim_subq_plans += 1;
    }

    pub(crate) fn note_keyed_plan(&mut self) {
        self.keyed_subq_plans += 1;
    }

    pub(crate) fn note_dim_hit(&mut self) {
        self.dim_memo_hits += 1;
    }

    pub fn note_keyed_hit(&mut self) {
        self.keyed_memo_hits += 1;
    }

    pub fn take_stats(&mut self, reset: bool) -> (i64, i64, i64, i64) {
        let out = (
            self.dim_subq_plans,
            self.keyed_subq_plans,
            self.dim_memo_hits,
            self.keyed_memo_hits,
        );
        if reset {
            self.dim_subq_plans = 0;
            self.keyed_subq_plans = 0;
            self.dim_memo_hits = 0;
            self.keyed_memo_hits = 0;
        }
        out
    }
}

/// Host callbacks for lateral memo lookup/planning.
pub trait LateralMemoHost: PgAstHost {
    fn root_glob_cxt(&mut self, root: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err>;
    fn register_glob_cb(&mut self, glob: PgPtr, cxt: PgPtr) -> Result<(), Self::Err>;
    fn root_parent(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err>;
    fn bms_equal(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err>;
    fn bms_is_subset(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err>;
    fn call_superset(
        &mut self,
        build_sup: PgPtr,
        sup_arg: PgPtr,
        have: PgPtr,
    ) -> Result<PgPtr, Self::Err>;
    fn copy_in_cxt(
        &mut self,
        cxt: PgPtr,
        q: PgPtr,
        attrs: PgPtr,
    ) -> Result<(PgPtr, PgPtr), Self::Err>;
    fn rtf_has_deferred_loc(&mut self, functions: PgPtr) -> Result<bool, Self::Err>;
    fn plan_keyed_once(
        &mut self,
        root: PgPtr,
        kq: PgPtr,
        aliasname: PgPtr,
    ) -> Result<(bool, LatKeyedPlanSnap), Self::Err>;
    fn path_has_func_scan(&mut self, path: PgPtr) -> Result<bool, Self::Err>;
    fn copy_obj(&mut self, node: PgPtr) -> Result<PgPtr, Self::Err>;
    fn fence_deferred_keys_on(&mut self, kq_fenced: PgPtr) -> Result<bool, Self::Err>;
}

/// Resolves each `RTE_CTE` in `keys->rtable` to its owning `PlannerInfo*` (`keyed_cte_roots`).
pub(crate) fn collect_keyed_cte_roots<H: LateralMemoHost>(
    h: &mut H,
    root: PgPtr,
    keys: PgPtr,
) -> Result<Vec<PgPtr>, H::Err> {
    let rt = h.query_rtable(keys)?;
    let n = h.list_len(rt)?;
    let mut owners = Vec::new();
    for i in 0..n {
        let rte = h.list_nth(rt, i)?;
        let info = h.rte_info(0, rte)?;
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
        owners.push(p);
    }
    Ok(owners)
}

/// Checks whether `keys` has a lateral `RTE_FUNCTION` carrying a deferred-fenced SRF location.
pub(crate) fn keys_has_deferred_srf<H: LateralMemoHost>(
    h: &mut H,
    keys: PgPtr,
) -> Result<bool, H::Err> {
    if keys == 0 {
        return Ok(false);
    }
    let rt = h.query_rtable(keys)?;
    for i in 0..h.list_len(rt)? {
        let rte = h.list_nth(rt, i)?;
        let info = h.rte_info(0, rte)?;
        if info.lateral && info.kind == RTEK_FUNCTION && h.rtf_has_deferred_loc(info.functions)? {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug)]
pub struct MemoFindDimArgs<'a> {
    pub reg: &'a mut LateralMemoRegistry,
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
    let (glob, cxt) = h.root_glob_cxt(args.root)?;
    let (_, created) = args.reg.ensure_glob(glob);
    if created {
        h.register_glob_cb(glob, cxt)?;
    }
    let snapshot: Vec<DimMemoEntry> = args.reg.dims_of(glob).to_vec();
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
    pub reg: &'a mut LateralMemoRegistry,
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
    let (glob, cxt) = h.root_glob_cxt(args.root)?;
    let (_, created) = args.reg.ensure_glob(glob);
    if created {
        h.register_glob_cb(glob, cxt)?;
    }
    let (dq_copy, attrs_copy) = h.copy_in_cxt(cxt, args.dq, args.attrs)?;
    args.reg.push_dim(
        glob,
        cxt,
        DimMemoEntry {
            dq: dq_copy,
            ix_oid: args.ix_oid,
            attrs: attrs_copy,
            unread: args.unread,
            ranked: args.ranked,
            ok: args.ok,
            plan: args.plan,
        },
    );
    Ok(())
}

#[derive(Debug)]
pub struct MemoPlanKeyedArgs<'a> {
    pub reg: &'a mut LateralMemoRegistry,
    pub root: PgPtr,
    pub kq: PgPtr,
    pub keys: PgPtr,
    pub attrs: PgPtr,
    pub aliasname: PgPtr,
    pub build_sup: PgPtr,
    pub sup_arg: PgPtr,
}

/// Implements `sift_agg_lateral_memo_plan_keyed`.
pub fn memo_plan_keyed<H: LateralMemoHost>(
    args: MemoPlanKeyedArgs<'_>,
    h: &mut H,
) -> Result<(bool, LatKeyedPlanSnap), H::Err> {
    let (glob, cxt) = h.root_glob_cxt(args.root)?;
    let (_, created) = args.reg.ensure_glob(glob);
    if created {
        h.register_glob_cb(glob, cxt)?;
    }
    let cte_roots = collect_keyed_cte_roots(h, args.root, args.keys)?;
    let snapshot: Vec<KeyedMemoEntry> = args.reg.keyed_of(glob).to_vec();
    for e in &snapshot {
        if e.cte_roots == cte_roots
            && h.bms_equal(e.attrs, args.attrs)?
            && h.equal_nodes(e.kq, args.kq)?
        {
            args.reg.note_keyed_hit();
            return Ok((e.ok, e.plan));
        }
    }
    if args.build_sup != 0 {
        for e in &snapshot {
            if !e.ok || e.cte_roots != cte_roots {
                continue;
            }
            if h.bms_equal(e.attrs, args.attrs)? || !h.bms_is_subset(args.attrs, e.attrs)? {
                continue;
            }
            let sup = h.call_superset(args.build_sup, args.sup_arg, e.attrs)?;
            if sup != 0 && h.equal_nodes(e.kq, sup)? {
                args.reg.note_keyed_hit();
                return Ok((true, e.plan));
            }
        }
    }

    let kq_key = h.copy_obj(args.kq)?;
    args.reg.note_keyed_plan();
    let (mut ok, mut plan) = h.plan_keyed_once(args.root, args.kq, args.aliasname)?;
    if ok && keys_has_deferred_srf(h, args.keys)? && h.path_has_func_scan(plan.outerjoinpath)? {
        let kq_fenced = h.copy_obj(kq_key)?;
        if h.fence_deferred_keys_on(kq_fenced)? {
            let (fok, fplan) = h.plan_keyed_once(args.root, kq_fenced, args.aliasname)?;
            ok = fok;
            plan = fplan;
        }
    }
    let (kq_copy, attrs_copy) = h.copy_in_cxt(cxt, kq_key, args.attrs)?;
    args.reg.push_keyed(
        glob,
        cxt,
        KeyedMemoEntry {
            kq: kq_copy,
            attrs: attrs_copy,
            cte_roots,
            ok,
            plan,
        },
    );
    Ok((ok, plan))
}
