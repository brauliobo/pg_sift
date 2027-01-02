use crate::plan::host::join as host;
use crate::plan::rewrites::plan::index_owned_impl;
use sift_col_api::agg_join::host::RelSet;
use sift_host::SiftError;
use sift_pg_base::backend_cell::StateCell;
use sift_pg_base::pg::McxtOps as _;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgSet};
use sift_pg_base::pg::planner;
use sift_pg_sys::pg as sys;

type Root<'a> = PgRef<'a, sys::PlannerInfo>;
type Rel<'a> = PgRef<'a, sys::RelOptInfo>;
#[derive(Default)]
struct RelationChecks {
    checked: RelSet,
    volatile: RelSet,
}
impl RelationChecks {
    const fn new() -> Self {
        Self { checked: RelSet::empty(), volatile: RelSet::empty() }
    }
}
#[derive(Default)]
struct PlannerRelations {
    identity: *const sys::PlannerInfo,
    decided: RelSet,
    owned: RelSet,
    touched: bool,
    entries: RelationChecks,
    quals: RelationChecks,
    raises: Option<bool>,
}
impl PlannerRelations {
    const fn new() -> Self {
        Self {
            identity: core::ptr::null(),
            decided: RelSet::empty(),
            owned: RelSet::empty(),
            touched: false,
            entries: RelationChecks::new(),
            quals: RelationChecks::new(),
            raises: None,
        }
    }
}
sift_pg_base::pg_backend_local! {
    static RELATIONS: StateCell<PlannerRelations> = const { StateCell::new(PlannerRelations::new()) };
}
extern "C" fn reset(root: *mut core::ffi::c_void) {
    let root = root.cast::<sys::PlannerInfo>();
    RELATIONS.with_data(|state| {
        if root.is_null() || state.identity == root {
            *state = PlannerRelations::new();
        }
    })
}
fn select(root: Root<'_>) -> Result<(), SiftError> {
    if !RELATIONS.with_data(|state| state.identity == root.as_ptr()) {
        unsafe {
            sift_pg_base::pg::McxtRef::from_raw(root.planner_cxt().cast()).on_reset(reset, root.as_ptr().cast())?
        };
        RELATIONS.replace(PlannerRelations { identity: root.as_ptr(), ..PlannerRelations::new() });
    }
    Ok(())
}
fn decide(root: Root<'_>, rel: Rel<'_>) -> Result<bool, SiftError> {
    let id = rel.relid();
    if let Some(owned) = RELATIONS.with_data(|state| state.decided.contains(id).then(|| state.owned.contains(id))) {
        return Ok(owned);
    }
    let mut owned = match root.rte(id) {
        Some(entry) if entry.rtekind() == sys::RTEKind::RTE_RELATION => {
            host::ext::rel_owned(entry.relid().into())? != 0
        }
        _ => false,
    };
    let am = host::ext::catalog()?[0] as u32;
    let mut touched = false;
    for index in rel.indexlist().of::<sys::IndexOptInfo>() {
        owned |= index_owned_impl(Some(index))?;
        touched |= index.relam() == am;
    }
    if !owned {
        for part in rel.live_parts().iter() {
            if let Some(child) = rel.partition(part)
                && decide(root, child)?
            {
                owned = true;
                break;
            }
        }
    }
    RELATIONS.with_data(|state| {
        if state.identity == root.as_ptr() {
            state.decided.insert(id);
            if owned {
                state.owned.insert(id)
            }
            state.touched |= touched || owned;
        }
    });
    Ok(owned)
}
fn check(root: Root<'_>, id: u32) -> Result<bool, SiftError> {
    let Some(rel) = root.rel(id) else { return Ok(false) };
    if !matches!(rel.reloptkind(), sys::RelOptKind::RELOPT_BASEREL | sys::RelOptKind::RELOPT_OTHER_MEMBER_REL) {
        return Ok(false);
    }
    decide(root, rel)
}
pub(crate) fn indexed(root: Root<'_>, ids: PgSet<'_>) -> Result<bool, SiftError> {
    if host::ext::catalog()?[3] == 0 || !crate::hooks::sift_store_ops_any() {
        return Ok(false);
    }
    select(root)?;
    if let Some(hit) = RELATIONS.with_data(|state| {
        ids.iter().all(|id| state.decided.contains(id)).then(|| ids.iter().any(|id| state.owned.contains(id)))
    }) {
        return Ok(hit);
    }
    let mut any = false;
    for id in ids.iter() {
        any |= check(root, id)?;
    }
    Ok(any)
}
pub(super) fn touches(root: Root<'_>) -> Result<bool, SiftError> {
    if host::ext::catalog()?[3] == 0 {
        return Ok(false);
    }
    select(root)?;
    for id in 1..root.simple_rel_array_size() {
        check(root, id as u32)?;
    }
    Ok(RELATIONS.with_data(|state| state.touched))
}
fn volatile_entry(root: Root<'_>, id: u32) -> Result<bool, SiftError> {
    let Some(entry) = root.rte(id) else { return Ok(false) };
    let node = match entry.rtekind() {
        sys::RTEKind::RTE_SUBQUERY => entry.subquery().map(|q| q.node()),
        sys::RTEKind::RTE_VALUES => entry.values_lists().node(),
        sys::RTEKind::RTE_FUNCTION => entry.functions().node(),
        _ => return Ok(false),
    };
    Ok(planner::is_volatile(node)?)
}
pub(super) fn volatile(root: Root<'_>, ids: PgSet<'_>) -> Result<bool, SiftError> {
    select(root)?;
    for entries in [true, false] {
        for id in ids.iter() {
            let cached = RELATIONS.with_data(|state| {
                let checks = if entries { &state.entries } else { &state.quals };
                checks.checked.contains(id).then(|| checks.volatile.contains(id))
            });
            if let Some(value) = cached {
                if value {
                    return Ok(true);
                }
                continue;
            }
            let value = if entries {
                volatile_entry(root, id)?
            } else {
                planner::is_volatile(root.rel(id).and_then(|rel| rel.baserestrictinfo().node()))?
            };
            RELATIONS.with_data(|state| {
                if state.identity == root.as_ptr() {
                    let checks = if entries { &mut state.entries } else { &mut state.quals };
                    checks.checked.insert(id);
                    if value {
                        checks.volatile.insert(id)
                    }
                }
            });
            if value {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
pub(super) fn quals_raise(root: Root<'_>) -> Result<bool, SiftError> {
    select(root)?;
    if let Some(raises) = RELATIONS.with_data(|state| state.raises) {
        return Ok(raises);
    }
    let raises = crate::plan::pb::join_star::join_dim_quals_raise_rs(root, root.all_baserels())?;
    RELATIONS.with_data(|state| {
        if state.identity == root.as_ptr() {
            state.raises = Some(raises)
        }
    });
    Ok(raises)
}

type List<'a> = PgListRef<'a, sys::Node>;
pub(crate) fn child_targets(plans: List<'_>, index: usize) -> Result<List<'_>, SiftError> {
    plans
        .get(index)
        .and_then(|node| node.cast::<sys::Plan>())
        .map(|plan| plan.targetlist())
        .ok_or_else(|| SiftError::invariant("join input has a child plan"))
}
pub(crate) fn child_resno(targets: List<'_>, varno: u32, attno: i16) -> i32 {
    targets
        .of::<sys::TargetEntry>()
        .find_map(|te| {
            let v = te.expr()?.cast::<sys::Var>()?;
            (v.varno() as u32 == varno && v.varattno() == attno).then(|| i32::from(te.resno()))
        })
        .unwrap_or(0)
}
pub(crate) fn target_has(exprs: List<'_>, varno: u32, attno: i16) -> bool {
    exprs.of::<sys::Var>().any(|v| v.varno() as u32 == varno && v.varattno() == attno)
}
pub(crate) fn batch_path_rows(path: PgRef<'_, sys::Path>) -> Result<f64, SiftError> {
    if path.cast::<sys::CustomPath>().is_some() {
        let (mask, cp) = host::ext::tail::custom_path(path.node())?;
        if mask & 1 != 0 {
            let packed = cp.custom_private().and_then(|node| node.list()).and_then(|list| list.get(0));
            let spec =
                crate::ile::host_spec::unpack_spec(packed.and_then(|n| n.list()).unwrap_or_default(), None)?.as_ptr();
            // SAFETY: unpack owns the spec until the matching free.
            let numeric = unsafe {
                let numeric = crate::hooks::sift_agg_has_numeric_paths(spec.as_ref());
                crate::plan::host::inlines::sift_agg_spec_free(PgRef::from_raw(spec.cast()))?;
                numeric
            };
            return Ok(if numeric { 0.0 } else { path.rows() });
        }
        return Ok(if mask & 6 != 0 { path.rows() } else { 0.0 });
    }
    if let Some(scan) = path.cast::<sys::SubqueryScanPath>() {
        let Some(sub) = scan.subpath() else { return Ok(0.0) };
        let exprs = path.pathtarget().map_or(PgListRef::NIL, |t| t.exprs());
        if path.parent().is_some_and(|r| !r.baserestrictinfo().is_empty())
            || exprs.len() != sub.pathtarget().map_or(0, |t| t.exprs().len())
            || !exprs
                .iter()
                .enumerate()
                .all(|(i, n)| n.and_then(|e| e.cast::<sys::Var>()).is_some_and(|v| v.varattno() as usize == i + 1))
        {
            return Ok(0.0);
        }
        return Ok(path.rows().min(batch_path_rows(sub)?));
    }
    if let Some(append) = path.cast::<sys::AppendPath>()
        && !path.parallel_aware()
    {
        let mut rows = 0.0;
        for child in append.subpaths().of::<sys::Path>() {
            rows += batch_path_rows(child)?;
        }
        return Ok(path.rows().min(rows));
    }
    Ok(0.0)
}
pub(crate) fn lateral(root: Root<'_>, base: PgSet<'_>, topk: bool) -> (RelSet, RelSet) {
    let mut functions = RelSet::empty();
    let mut dependencies = RelSet::empty();
    if root.has_lateral_rtes() {
        for id in base.iter() {
            let Some(rel) = root.rel(id) else { continue };
            let ids = rel.lateral_relids();
            if ids.is_empty() || rel.rtekind() == sys::RTEKind::RTE_SUBQUERY {
                continue;
            }
            dependencies.insert(id);
            if !topk
                && rel.reloptkind() == sys::RelOptKind::RELOPT_BASEREL
                && rel.rtekind() == sys::RTEKind::RTE_FUNCTION
                && ids.iter().nth(1).is_none()
            {
                functions.insert(id);
            }
        }
    }
    (functions, dependencies)
}
