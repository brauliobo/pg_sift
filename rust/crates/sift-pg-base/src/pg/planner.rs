//! Safe calls of the PostgreSQL planner.

use super::borrow::{PgListRef, PgRef, PgSet};
use super::guard;
use core::ffi::{CStr, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_host::SiftError;
use sift_pg_sys::{Node, pg as sys, version};

type Clauses<'a> = PgListRef<'a, Node>;
type Root<'a> = PgRef<'a, sys::PlannerInfo>;

pub fn bitmap_entries_in_work_mem() -> Result<f64, SiftError> {
    // SAFETY: only this backend writes its settings.
    Ok(guard(|| unsafe { version::bitmap_entries_in_work_mem() })?)
}

/// SAFETY: as `PgRef::from_raw`. A null pointer is an error: the planner always sets the object.
pub unsafe fn live<'a, T, U>(object: *const U) -> Result<PgRef<'a, T>, SiftError> {
    // SAFETY: the caller gives a readable object of this type.
    unsafe { PgRef::from_raw(object.cast()) }.ok_or_else(|| SiftError::invariant("the planner has no such object"))
}
pub(super) fn raw<T>(object: PgRef<'_, T>) -> *mut T {
    object.as_ptr()
}
pub(super) fn raw_node(node: Option<PgRef<'_, Node>>) -> *mut sys::Node {
    node.map_or(ptr::null_mut(), |node| raw(node).cast())
}
pub(super) fn raw_list(list: Clauses<'_>) -> *mut sys::List {
    list.as_ptr().cast()
}

pub fn final_relation<'a>(root: Root<'a>, choose: bool) -> Result<PgRef<'a, sys::RelOptInfo>, SiftError> {
    // SAFETY: the planner makes the relation when it has none, and keeps it as long as its state.
    unsafe {
        live(guard(|| {
            let rel = sys::fetch_upper_rel(raw(root), sys::UpperRelationKind::UPPERREL_FINAL, ptr::null_mut());
            if choose {
                sys::set_cheapest(rel);
            }
            rel
        })?)
    }
}
pub fn final_paths<'a>(root: Root<'a>) -> Result<PgListRef<'a, Node>, SiftError> {
    Ok(final_relation(root, false)?.pathlist())
}
pub fn final_path<'a>(root: Root<'a>, choose: bool) -> Result<Option<PgRef<'a, sys::Path>>, SiftError> {
    Ok(final_relation(root, choose)?.cheapest_total_path())
}
pub fn entry_name(entry: PgRef<'_, sys::RangeTblEntry>) -> Result<&CStr, SiftError> {
    entry
        .eref()
        .and_then(|alias| alias.aliasname())
        .ok_or_else(|| SiftError::invariant("range table entry has no name"))
}
/// Plans `query`, which must be its own copy: planning changes it.
pub fn plan_subquery<'a>(
    parent: Root<'a>,
    query: PgRef<'_, sys::Query>,
    name: &CStr,
) -> Result<PgRef<'a, sys::PlannerInfo>, SiftError> {
    // SAFETY: both are live, and the new planner state lives in the context of its parent.
    unsafe { live(guard(|| version::plan_subquery(raw(parent), raw(query), name))?) }
}
pub fn add_array_init_plan(root: Root<'_>, subroot: Root<'_>, param: PgRef<'_, sys::Param>) -> Result<(), SiftError> {
    let path = final_path(subroot, false)?.ok_or_else(|| SiftError::invariant("a planned subquery has no path"))?;
    // SAFETY: both planner states are live; the new init plan is the last of the list.
    Ok(guard(|| unsafe {
        sys::SS_make_initplan_from_plan(raw(root), raw(subroot), sys::create_plan(raw(subroot), raw(path)), raw(param));
        let plans = (*root.as_ptr()).init_plans;
        let last = (*sys::list_nth_cell(plans, (*plans).length as usize - 1)).ptr_value;
        (*last.cast::<sys::SubPlan>()).subLinkType = sys::SubLinkType::ARRAY_SUBLINK;
    })?)
}
pub fn copied_permissions(root: Root<'_>, rte: PgRef<'_, sys::RangeTblEntry>) -> Result<*mut sys::List, SiftError> {
    // SAFETY: the range table entry has the permission index of the query of the planner state.
    Ok(guard(|| unsafe {
        if (*rte.as_ptr()).perminfoindex == 0 {
            return ptr::null_mut();
        }
        let info = sys::getRTEPermissionInfo((*(*root.as_ptr()).parse).rteperminfos, raw(rte));
        sys::lappend(ptr::null_mut(), sys::copyObjectImpl(info.cast()))
    })?)
}

/// Adds the index paths of `rel`; true when they needed the scan kinds switched on.
pub fn add_index_paths(
    root: Root<'_>,
    rel: PgRef<'_, sys::RelOptInfo>,
    every_kind_disabled: bool,
) -> Result<bool, SiftError> {
    let forced = version::DISABLED_PATHS_COST_MORE && every_kind_disabled;
    // SAFETY: only this backend writes its settings, and the planner state and relation are live.
    unsafe {
        if forced {
            (sys::enable_indexscan, sys::enable_bitmapscan, sys::enable_indexonlyscan) = (true, true, true);
        }
        let added = guard(|| sys::create_index_paths(raw(root), raw(rel)));
        if forced {
            (sys::enable_indexscan, sys::enable_bitmapscan, sys::enable_indexonlyscan) = (false, false, false);
        }
        added?;
    }
    Ok(forced)
}
pub fn costs_less(a: PgRef<'_, sys::Path>, b: PgRef<'_, sys::Path>) -> Result<bool, SiftError> {
    // SAFETY: both paths are live.
    Ok(guard(|| unsafe { sys::compare_path_costs(raw(a), raw(b), sys::CostSelector::TOTAL_COST) < 0 })?)
}
pub fn nestloop_path<'a>(
    root: Root<'a>,
    join: PgRef<'a, sys::RelOptInfo>,
    outer: PgRef<'a, sys::Path>,
    inner: PgRef<'a, sys::Path>,
) -> Result<PgRef<'a, sys::Path>, SiftError> {
    // SAFETY: all are live, and a path has a relation; the two structs are plain C data.
    unsafe {
        let path = guard(|| {
            let (join_relids, outer_rel, inner_rel) =
                ((*join.as_ptr()).relids, (*outer.as_ptr()).parent, (*inner.as_ptr()).parent);
            let (mut special, mut extra) =
                (MaybeUninit::<sys::SpecialJoinInfo>::zeroed(), MaybeUninit::<sys::JoinPathExtraData>::zeroed());
            let (special, extra) = (special.as_mut_ptr(), extra.as_mut_ptr());
            sys::init_dummy_sjinfo(special, (*outer_rel).relids, (*inner_rel).relids);
            (*extra).sjinfo = special;
            (*extra).restrictlist =
                sys::generate_join_implied_equalities(raw(root), join_relids, (*outer_rel).relids, inner_rel, special);
            let joins = sys::list_concat_copy((*outer_rel).joininfo, (*inner_rel).joininfo);
            for clause in sys::foreach::<sys::RestrictInfo>(joins) {
                if sys::bms_is_subset((*clause).required_relids, join_relids) {
                    (*extra).restrictlist = sys::list_append_unique_ptr((*extra).restrictlist, clause.cast());
                }
            }
            version::create_inner_nestloop_path(raw(root), raw(join), raw(outer), raw(inner), extra)
        })?;
        live(path)
    }
}
pub fn nestloop_allowed(join: PgRef<'_, sys::RelOptInfo>) -> bool {
    // SAFETY: the relation is live.
    unsafe { version::nestloop_allowed(join.as_ptr()) }
}
/// The clauses that equivalence classes give for joining `inner` to `outer`; the sets hold range table indexes.
pub fn implied_equalities<'a>(
    root: Root<'a>,
    join: &[u32],
    outer: &[u32],
    inner: PgRef<'_, sys::RelOptInfo>,
) -> Result<Clauses<'a>, SiftError> {
    // SAFETY: the planner state and the relation are live, and the new list lives with them.
    unsafe {
        let clauses = guard(|| {
            let set =
                |rels: &[u32]| rels.iter().fold(ptr::null_mut(), |set, &rel| sys::bms_add_member(set, rel as c_int));
            sys::generate_join_implied_equalities(raw(root), set(join), set(outer), raw(inner), ptr::null_mut())
        })?;
        Ok(PgListRef::from_raw(clauses.cast()))
    }
}
/// The relations whose columns `expr` reads.
pub fn varnos<'a>(root: Option<Root<'_>>, expr: PgRef<'a, Node>) -> Result<PgSet<'a>, SiftError> {
    let root = root.map_or(ptr::null_mut(), raw);
    // SAFETY: both are live, and the new set lives in the planner context.
    unsafe { Ok(PgSet::from_raw(guard(|| sys::pull_varnos(root, raw(expr).cast()))?)) }
}
/// The columns of this query level that `clause` reads.
pub fn vars(clause: PgRef<'_, Node>) -> Result<Clauses<'_>, SiftError> {
    // SAFETY: the clause is live, and the new list lives in the planner context.
    unsafe {
        let vars = guard(|| sys::pull_var_clause(raw(clause).cast(), sys::PVC_RECURSE_PLACEHOLDERS as c_int))?;
        Ok(PgListRef::from_raw(vars.cast()))
    }
}
/// The distinct rows of the sorted `path`, projected to `target`.
pub fn distinct_projection(
    root: Root<'_>,
    path: PgRef<'_, sys::Path>,
    columns: usize,
    groups: f64,
    target: PgRef<'_, sys::PathTarget>,
) -> Result<*mut sys::Path, SiftError> {
    let rel = final_relation(root, false)?;
    // SAFETY: all are live.
    Ok(guard(|| unsafe {
        let unique = version::create_sorted_unique_path(raw(root), raw(rel), raw(path), columns as c_int, groups);
        sys::create_projection_path(raw(root), raw(rel), unique, raw(target)).cast()
    })?)
}
macro_rules! pg_set {
    ($($vis:vis fn $name:ident($target:ident: $tty:ty, $($arg:ident: $ty:ty),*) { $($field:ident = $val:expr;)+ })*) => {$(
        #[inline]
        $vis fn $name($target: $tty, $($arg: $ty),*) {
            // SAFETY: the target node is live, and nothing else holds a reference to its fields.
            unsafe { $( (*raw($target)).$field = $val; )+ }
        }
    )*};
}
pg_set! {
    pub fn set_costs(path: PgRef<'_, sys::Path>, startup: f64, total: f64) {
        startup_cost = startup;
        total_cost = total;
    }
    pub fn set_rows(rel: PgRef<'_, sys::RelOptInfo>, rows: f64) {
        rows = rows;
    }
    pub fn set_path_rows(path: PgRef<'_, sys::Path>, rows: f64) {
        rows = rows;
    }
    pub fn set_subroot(rel: PgRef<'_, sys::RelOptInfo>, subroot: Root<'_>) {
        subroot = raw(subroot);
    }
}

#[derive(Debug)]
pub struct ArrayValues {
    pub values: *mut sys::Datum,
    pub nulls: *mut bool,
    pub count: c_int,
    pub len: c_int,
    pub by_value: bool,
}

/// The element datums and null flags live in the current PostgreSQL context.
/// Pass-by-reference datums borrow the detoasted array.
pub fn deconstruct(array: PgRef<'_, sys::ArrayType>) -> Result<ArrayValues, SiftError> {
    // SAFETY: the live array carries its own element type. PostgreSQL fills both buffers.
    Ok(guard(|| unsafe {
        let kind = (*array.as_ptr()).elemtype;
        let (mut len, mut by_value, mut align) = (0, false, 0);
        sys::get_typlenbyvalalign(kind, &raw mut len, &raw mut by_value, &raw mut align);
        let (mut values, mut nulls, mut count) = (ptr::null_mut(), ptr::null_mut(), 0);
        let len = c_int::from(len);
        sys::deconstruct_array(raw(array), kind, len, by_value, align, &raw mut values, &raw mut nulls, &raw mut count);
        ArrayValues { values, nulls, count, len, by_value }
    })?)
}

/// # Safety
/// The datum must be a live PostgreSQL array in the current context.
pub fn array_values(value: sys::Datum) -> Result<ArrayValues, SiftError> {
    unsafe { deconstruct(live(guard(|| sys::pg_detoast_datum(sys::DatumGetPointer(value)))?)?) }
}
/// How many distinct values the statistics give; 0 when they are needed and absent, or only a default.
pub fn known_distinct_values(root: Root<'_>, expr: PgRef<'_, Node>, analyzed: bool) -> Result<f64, SiftError> {
    distinct_values(root, expr, analyzed).map(|(values, default)| if default { 0.0 } else { values })
}
/// How many distinct values the planner expects, with its default when it has no statistics.
pub fn expected_distinct_values(root: Root<'_>, expr: PgRef<'_, Node>) -> Result<f64, SiftError> {
    distinct_values(root, expr, false).map(|(values, _)| values)
}
fn distinct_values(root: Root<'_>, expr: PgRef<'_, Node>, analyzed: bool) -> Result<(f64, bool), SiftError> {
    // SAFETY: the planner state and the expression are live; the examined struct is plain C data.
    Ok(guard(|| unsafe {
        let mut seen = MaybeUninit::<sys::VariableStatData>::zeroed();
        let (seen, mut default) = (seen.as_mut_ptr(), false);
        sys::examine_variable(raw(root), raw(expr).cast(), 0, seen);
        let known = !analyzed || !(*seen).statsTuple.is_null();
        let values = if known { sys::get_variable_numdistinct(seen, &raw mut default) } else { 0.0 };
        if let (false, Some(free)) = ((*seen).statsTuple.is_null(), (*seen).freefunc) {
            free((*seen).statsTuple);
        }
        (values, default)
    })?)
}
/// The cost of evaluating `clause`: once, and for each row.
pub fn eval_cost(root: Root<'_>, clause: PgRef<'_, Node>) -> Result<(f64, f64), SiftError> {
    // SAFETY: the planner state and the clause are live.
    Ok(guard(|| unsafe {
        let mut cost = sys::QualCost { startup: 0.0, per_tuple: 0.0 };
        sys::cost_qual_eval_node(&raw mut cost, raw(clause).cast(), raw(root));
        (cost.startup, cost.per_tuple)
    })?)
}
pg_reads! {
    pub fn array_len(array: PgRef<'_, sys::ArrayType>) -> i32 =
        ArrayGetNItems((*array.as_ptr()).ndim, array.as_ptr().add(1).cast());
    pub fn is_volatile(expr: Option<PgRef<'_, Node>>) -> bool = contain_volatile_functions(raw_node(expr));
    pub fn has_subplans(expr: Option<PgRef<'_, Node>>) -> bool = contain_subplans(raw_node(expr));
    pub fn has_children(relid: u32) -> bool = has_subclass(relid);
    pub fn is_dummy(rel: PgRef<'_, sys::RelOptInfo>) -> bool = is_dummy_rel(raw(rel));
    pub fn reads_level(expr: Option<PgRef<'_, Node>>, level: u32) -> bool =
        contain_vars_of_level(raw_node(expr), level as c_int);
    pub fn output_param(root: Root<'_>, kind: u32, collation: u32) -> *mut sys::Param =
        SS_make_initplan_output_param(raw(root), kind, -1, collation);
    pub fn seqscan_path(root: Root<'_>, rel: PgRef<'_, sys::RelOptInfo>) -> *mut sys::Path =
        create_seqscan_path(raw(root), raw(rel), ptr::null_mut(), 0);
    pub fn selectivity(root: Root<'_>, clauses: Clauses<'_>, relid: u32) -> f64 =
        clauselist_selectivity(raw(root), raw_list(clauses), relid as c_int, sys::JoinType::JOIN_INNER, ptr::null_mut());
    pub fn implies(clauses: Clauses<'_>, predicate: Clauses<'_>) -> bool =
        predicate_implied_by(raw_list(predicate), raw_list(clauses), false);
    pub fn strict_vars(clause: PgRef<'_, Node>) -> *mut sys::List = find_nonnullable_vars(raw(clause).cast());
    pub fn add_to_target(target: PgRef<'_, sys::PathTarget>, expr: PgRef<'_, Node>) -> () =
        add_column_to_pathtarget(raw(target), raw(expr).cast(), 0);
    pub fn workers(rel: PgRef<'_, sys::RelOptInfo>, pages: u32) -> i32 =
        compute_parallel_worker(raw(rel), f64::from(pages.max(1)), -1.0, sys::max_parallel_workers_per_gather);
    pub fn add_new_to_target(target: PgRef<'_, sys::PathTarget>, expr: PgRef<'_, Node>) -> () =
        add_new_column_to_pathtarget(raw(target), raw(expr).cast());
}
pub fn cost_target(root: Root<'_>, target: PgRef<'_, sys::PathTarget>) -> Result<(), SiftError> {
    // SAFETY: both are live.
    pg_guard!(set_pathtarget_cost_width(raw(root), raw(target)))?;
    Ok(())
}
/// Whether the expression has an aggregate or a window function.
pub fn has_aggregates(expr: Option<PgRef<'_, Node>>) -> Result<bool, SiftError> {
    let node = raw_node(expr);
    // SAFETY: the expression is live, or null.
    Ok(guard(|| unsafe { sys::contain_agg_clause(node) || sys::contain_window_function(node) })?)
}

pg_live! {
    pub fn empty_target() -> PgRef<'static, sys::PathTarget> = create_empty_pathtarget();
}
pub fn range_ref(rti: u32) -> Result<*mut sys::RangeTblRef, SiftError> {
    // SAFETY: the new node is zeroed, as every node starts.
    Ok(guard(|| unsafe {
        let node = sys::newNode::<sys::RangeTblRef>(sys::NodeTag::T_RangeTblRef);
        (*node).rtindex = rti as c_int;
        node
    })?)
}
pub fn custom_scan(
    rel: PgRef<'_, sys::RelOptInfo>,
    path: PgRef<'_, sys::CustomPath>,
    targets: Clauses<'_>,
    clauses: Clauses<'_>,
    methods: PgRef<'_, sys::CustomScanMethods>,
) -> Result<*mut sys::CustomScan, SiftError> {
    // SAFETY: all are live, and the methods are static; the new node is zeroed, as every node starts.
    Ok(guard(|| unsafe {
        let quals = sys::extract_actual_clauses(raw_list(clauses), false);
        let node = sys::newNode::<sys::CustomScan>(sys::NodeTag::T_CustomScan);
        let (scan, path) = (&mut *node, &*path.as_ptr());
        scan.scan.plan.targetlist = raw_list(targets);
        scan.scan.plan.qual = quals;
        scan.scan.plan.parallel_aware = path.path.parallel_aware;
        scan.scan.plan.parallel_safe = path.path.parallel_safe;
        scan.scan.scanrelid = (*rel.as_ptr()).relid;
        scan.flags = path.flags;
        scan.custom_private = path.custom_private;
        scan.methods = methods.as_ptr();
        node
    })?)
}
/// Makes the plan depend on the relations at 0 and 2 of the first private list of `path`.
pub fn add_plan_relations(root: Root<'_>, path: PgRef<'_, sys::CustomPath>) -> Result<(), SiftError> {
    // SAFETY: both are live, and the first private item is a list of integers.
    Ok(guard(|| unsafe {
        let private = (*path.as_ptr()).custom_private;
        if private.is_null() {
            return;
        }
        let words = (*sys::list_nth_cell(private, 0)).ptr_value.cast::<sys::List>();
        if !words.is_null() && (*words).length > 2 {
            let glob = (*root.as_ptr()).glob;
            for word in [0, 2] {
                let relation = (*sys::list_nth_cell(words, word)).int_value as u32;
                (*glob).relationOids = sys::lappend_oid((*glob).relationOids, relation);
            }
        }
    })?)
}
/// Runs `use_copy` with a copy of `rel` that reads no columns.
pub fn without_targets<R>(
    rel: PgRef<'_, sys::RelOptInfo>,
    use_copy: impl FnOnce(PgRef<'_, sys::RelOptInfo>) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    // SAFETY: both structs are plain C data, and the copy keeps the pointers of a live relation.
    unsafe {
        let (mut copy, mut target) = (ptr::read(rel.as_ptr()), MaybeUninit::<sys::PathTarget>::zeroed());
        copy.reltarget = target.as_mut_ptr();
        (*copy.reltarget).type_ = sys::NodeTag::T_PathTarget;
        use_copy(live(&raw const copy)?)
    }
}
/// Runs `use_copy` with a copy of `root` whose function range table entry `rti` calls nothing.
pub fn without_functions<R>(
    root: Root<'_>,
    rti: u32,
    rte: PgRef<'_, sys::RangeTblEntry>,
    use_copy: impl FnOnce(Root<'_>) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    // SAFETY: the structs are plain C data, the copies keep the pointers of live ones, and `rti` is in the range table.
    unsafe {
        let (mut copy, mut query) = (ptr::read(root.as_ptr()), ptr::read((*root.as_ptr()).parse));
        query.rtable = guard(|| {
            let quiet = sys::copyObjectImpl(rte.as_ptr().cast()).cast::<sys::RangeTblEntry>();
            (*quiet).functions = ptr::null_mut();
            let rtable = sys::list_copy(query.rtable);
            (*sys::list_nth_cell(rtable, rti as usize - 1)).ptr_value = quiet.cast();
            rtable
        })?;
        copy.parse = &raw mut query;
        use_copy(live(&raw const copy)?)
    }
}
/// SAFETY: `run` must accept `arg` when `context` is reset or deleted.
pub unsafe fn call_at_reset(
    context: PgRef<'_, sys::MemoryContextData>,
    run: unsafe extern "C-unwind" fn(*mut c_void),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: the context is live, and the callback lives in it.
    Ok(guard(|| unsafe {
        let size = size_of::<sys::MemoryContextCallback>();
        let callback = sys::MemoryContextAllocZero(raw(context), size).cast::<sys::MemoryContextCallback>();
        ((*callback).func, (*callback).arg) = (Some(run), arg);
        sys::MemoryContextRegisterResetCallback(raw(context), callback);
    })?)
}

/// How many index entries `keys` finds: measured for a few keys spread over the array, and `cutoff` when they find more than `limit`.
#[expect(clippy::too_many_arguments)]
pub fn sampled_entries(
    relid: u32,
    index: u32,
    keys: PgRef<'_, sys::ArrayType>,
    operator: u32,
    collation: u32,
    cutoff: f64,
    samples: i32,
    limit: f64,
) -> Result<f64, SiftError> {
    // SAFETY: the planner holds a lock on the table, and the array is live.
    unsafe {
        if samples <= 0 || !guard(|| sys::ActiveSnapshotSet())? {
            return Ok(cutoff);
        }
        let ArrayValues { values, nulls, count, .. } = deconstruct(keys)?;
        Ok(guard(|| {
            let lock = sys::AccessShareLock;
            if count <= 0 {
                return 0.0;
            }
            let (values, nulls) =
                (crate::guard::opt_slice(values, count as usize), crate::guard::opt_slice(nulls, count as usize));
            let (heap, index) = (sys::table_open(relid, sys::NoLock), sys::index_open(index, lock));
            let scan = version::begin_index_scan(heap, index, sys::GetActiveSnapshot(), 1);
            let mut entries = 0.0;
            for sample in 0..i64::from(samples) {
                let at = ((2 * sample + 1) * i64::from(count) / (2 * i64::from(samples))) as usize;
                if entries > limit || nulls[at] {
                    continue;
                }
                let mut key = MaybeUninit::<sys::ScanKeyData>::zeroed();
                let equal = sys::BTEqualStrategyNumber as u16;
                let function = sys::get_opcode(operator);
                sys::ScanKeyEntryInitialize(
                    key.as_mut_ptr(),
                    0,
                    1,
                    equal,
                    (*keys.as_ptr()).elemtype,
                    collation,
                    function,
                    values[at],
                );
                sys::index_rescan(scan, key.as_mut_ptr(), 1, ptr::null_mut(), 0);
                while entries <= limit
                    && !sys::index_getnext_tid(scan, sys::ScanDirection::ForwardScanDirection).is_null()
                {
                    entries += 1.0;
                }
            }
            sys::index_endscan(scan);
            sys::index_close(index, lock);
            sys::table_close(heap, sys::NoLock);
            if entries > limit { cutoff } else { entries * f64::from(count) / f64::from(samples) }
        })?)
    }
}

/// Cross-version `sift_index_nulls_not_distinct` (`IndexOptInfo::nullsnotdistinct` on PG 18+, false on PG 17).
#[inline]
pub const fn index_nulls_not_distinct(ix: &sift_pg_sys::pg::IndexOptInfo) -> bool {
    #[cfg(not(feature = "pg17"))]
    {
        ix.nullsnotdistinct
    }
    #[cfg(feature = "pg17")]
    {
        let _ = ix;
        false
    }
}

/// Cross-version `sift_strip_disable_cost` (no-op on PG 18+, strips `disable_cost` multiples on PG 17).
#[inline]
pub fn strip_disable_cost(cost: f64) -> f64 {
    #[cfg(not(feature = "pg17"))]
    {
        cost
    }
    #[cfg(feature = "pg17")]
    {
        let dc = unsafe { sift_pg_sys::pg::disable_cost };
        if cost >= dc { cost - (cost / dc).floor() * dc } else { cost }
    }
}

/// Maps `JoinType` to the compact two-level join code (0..=7), handling PG 18+ `JOIN_RIGHT_SEMI`.
#[inline]
pub fn join_type_code(jt: sift_pg_sys::pg::JoinType) -> u64 {
    use sift_pg_sys::pg::JoinType;
    #[cfg(not(feature = "pg17"))]
    const JOIN_RIGHT_SEMI: JoinType = JoinType(6);
    #[cfg(not(feature = "pg17"))]
    const JOIN_RIGHT_ANTI: JoinType = JoinType(7);
    #[cfg(feature = "pg17")]
    const JOIN_RIGHT_ANTI: JoinType = JoinType(6);
    #[cfg(not(feature = "pg17"))]
    if jt == JOIN_RIGHT_SEMI {
        return 4;
    }
    if jt == JoinType::JOIN_INNER {
        0
    } else if jt == JoinType::JOIN_LEFT {
        1
    } else if jt == JoinType::JOIN_RIGHT {
        2
    } else if jt == JoinType::JOIN_SEMI {
        3
    } else if jt == JoinType::JOIN_ANTI {
        5
    } else if jt == JOIN_RIGHT_ANTI {
        6
    } else {
        7
    }
}
