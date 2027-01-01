use crate::crt::host::leaf::queries::relid_relam;
use crate::crt::host::store::{
    sift_store_host_call_owns_rel, sift_store_host_catalog_am, sift_store_host_raise_no_owner,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::backend_cell::StateCell;
use sift_pg_base::pg::mcxt::pg_alloc_in;
pub(crate) type OwnsRelFn = unsafe extern "C" fn(u32, bool) -> bool;
/// Exact C-ABI mirror of `SiftOrderOps` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct COrderOps {
    pub sorted_by: *const c_void,
    pub lead_att: *const c_void,
    pub scan_rows: *const c_void,
    pub rows_end: *const c_void,
    pub rows_serves: u8,
    pub walk_rows: *const c_void,
    pub topn_open: *const c_void,
}
/// Exact C-ABI mirror of `SiftZoneOps` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CZoneOps {
    pub table_text: bool,
    pub table_star: bool,
    pub table_json: bool,
    pub batch_cols: c_int,
    pub in_keys_max: u32,
    pub compile_quals: *const c_void,
    pub bind_quals: *const c_void,
    pub quals_keys: *const c_void,
    pub scan_table: *const c_void,
    pub scan_run: *const c_void,
    pub scan_arms: *const c_void,
}
/// Exact C-ABI mirror of `SiftJsonbOps` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CJsonbOps {
    pub key_leaf: *const c_void,
    pub member_leaf: *const c_void,
    pub key_exists: bool,
    pub key_presence: bool,
    pub exact_values: bool,
    pub array_length: bool,
    pub unnest_keys: bool,
    pub paths_plan_cheap: *const c_void,
    pub paths_exact: *const c_void,
    pub recordset_exact: *const c_void,
    pub float8_paths_bounded: *const c_void,
    pub int_casts: bool,
    pub doc_presence: bool,
    pub row_quals: bool,
    pub path_casts: bool,
    pub raise_after_quals: bool,
    pub raise_after_filter: bool,
    pub raise_in_groups: bool,
    pub unnest_raise_rows: bool,
    pub tests_raise_in_groups: bool,
    pub streams: bool,
    pub where_flags: bool,
    pub table_elems: bool,
    pub path_declared: *const c_void,
    pub unnest_run: *const c_void,
    pub unnest_arms: *const c_void,
    pub unnest_two_level: *const c_void,
    pub unnest_two_level_multi: *const c_void,
    pub two_lookup_distinct_ok: *const c_void,
    pub two_gran_set_new: *const c_void,
    pub two_scope_eligible: *const c_void,
    pub two_stream_specs: *const c_void,
    pub two_scope_level: *const c_void,
    pub unnest_par: *const c_void,
}
pub use sift_pg_agg_exec::abi::spec::CSiftHybridOps as CHybridOps;
pub use sift_pg_agg_plan::plan::abi::scope::CSiftScopeOpsPrefix as CScopeOps;
/// Exact C-ABI mirror of `SiftStoreOps` in `src/core/store/ops.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CStoreOps {
    pub name: *const c_char,
    pub any_am: bool,
    pub owns_rel: Option<OwnsRelFn>,
    pub schema: *const c_void,
    pub stats: *const c_void,
    pub open: *const c_void,
    pub leaf_holds: *const c_void,
    pub card_view: *const c_void,
    pub cached_open: *const c_void,
    pub range_prune: *const c_void,
    pub card_leaf: *const c_void,
    pub delta: *const c_void,
    pub order: *const COrderOps,
    pub preagg: *const c_void,
    pub scope: *const CScopeOps,
    pub hybrid: *const CHybridOps,
    pub gpu: bool,
    pub zone: *const CZoneOps,
    pub dict: *const c_void,
    pub par: *const c_void,
    pub jsonb: *const CJsonbOps,
    pub conn: *const c_void,
}
sift_pg_base::pg_backend_local! {
    static STORES: StateCell<Vec<&'static CStoreOps>> = const { StateCell::new(Vec::new()) };
}
impl CStoreOps {
    /// Whether the store can do what every caller relies on.
    fn is_complete(&self) -> bool {
        // SAFETY: a store names null or its own operations.
        let order = unsafe { self.order.as_ref() };
        let required = [self.name.cast(), self.schema, self.stats, self.open, self.leaf_holds];
        self.owns_rel.is_some()
            && required.iter().all(|call| !call.is_null())
            && order.is_none_or(|order| !order.sorted_by.is_null() && !order.lead_att.is_null())
    }
}
fn store_at(at: usize) -> Option<&'static CStoreOps> {
    STORES.with_data(|stores| stores.get(at).copied())
}
/// # Safety
/// `ops` must be null or a store that stays valid and unchanged until [`sift_store_ops_unregister`].
pub(crate) unsafe fn register(ops: *const CStoreOps) -> Result<(), SiftError> {
    // SAFETY: as the caller promises.
    let ops = unsafe { ops.as_ref() }.filter(|ops| ops.is_complete());
    let ops = ops.ok_or_else(|| SiftError::invariant("sift: incomplete SiftStoreOps registration"))?;
    STORES.with_data(|stores| {
        if !stores.iter().any(|known| ptr::eq(*known, ops)) {
            stores.push(ops);
        }
    });
    Ok(())
}
pub extern "C" fn sift_store_ops_unregister(ops: *const CStoreOps) {
    STORES.with_data(|stores| stores.retain(|known| !ptr::eq(*known, ops)));
}
pub extern "C" fn sift_store_ops_may_own(relam: u32, is_table: bool) -> bool {
    relam != 0 && relam == sift_store_host_catalog_am(is_table) || sift_store_ops_any_am()
}
pub extern "C" fn sift_store_ops_any() -> bool {
    store_at(0).is_some()
}
pub extern "C" fn sift_store_ops_any_am() -> bool {
    STORES.with_data(|stores| stores.iter().any(|store| store.any_am))
}
pub extern "C" fn sift_store_ops_count() -> c_int {
    STORES.with_data(|stores| stores.len()) as c_int
}
pub extern "C" fn sift_store_ops_at(at: c_int) -> *const CStoreOps {
    usize::try_from(at).ok().and_then(store_at).map_or(ptr::null(), ptr::from_ref)
}
/// The store of a relation, or `None` when it is stored by none.
pub(crate) fn store_of(relid: u32, is_table: bool) -> Result<Option<&'static CStoreOps>, SiftError> {
    if relid == 0 || !sift_store_ops_may_own(relid_relam(relid), is_table) {
        return Ok(None);
    }
    for store in (0..).map_while(store_at) {
        let Some(owns) = store.owns_rel else { continue };
        // SAFETY: a store names a function that takes any relation.
        if unsafe { sift_store_host_call_owns_rel(owns, relid, is_table) }? {
            return Ok(Some(store));
        }
    }
    Ok(None)
}
pub(crate) fn require_store_of(relid: u32, is_table: bool) -> Result<&'static CStoreOps, SiftError> {
    // SAFETY: the error reads the name of the relation from the catalog.
    store_of(relid, is_table)?.ok_or_else(|| unsafe { sift_store_host_raise_no_owner(relid) })
}
/// What two stores have in common: the operation of the first when the second has it too.
trait Common {
    fn common(self, other: Self) -> Self;
}
impl Common for bool {
    fn common(self, other: Self) -> Self {
        self && other
    }
}
impl<T> Common for *const T {
    fn common(self, other: Self) -> Self {
        if other.is_null() { other } else { self }
    }
}
impl<T> Common for Option<T> {
    fn common(self, other: Self) -> Self {
        other.and(self)
    }
}
/// A copy of `$a` in which the named operations are only those that `$b` has too.
macro_rules! common {
    ($ops:ident, $a:ident, $b:ident: $($field:ident)*) => {
        $ops { $($field: $a.$field.common($b.$field),)* ..*$a }
    };
}
fn order(a: &COrderOps, b: &COrderOps) -> COrderOps {
    let both = common!(COrderOps, a, b: scan_rows topn_open);
    COrderOps { rows_serves: if both.scan_rows.is_null() { 0 } else { a.rows_serves & b.rows_serves }, ..both }
}
fn zone(a: &CZoneOps, b: &CZoneOps) -> CZoneOps {
    CZoneOps {
        batch_cols: if a.batch_cols == 0 || b.batch_cols == 0 {
            a.batch_cols.max(b.batch_cols)
        } else {
            a.batch_cols.min(b.batch_cols)
        },
        in_keys_max: a.in_keys_max.min(b.in_keys_max),
        ..common!(CZoneOps, a, b: table_text table_star table_json scan_table scan_run scan_arms)
    }
}
fn jsonb(a: &CJsonbOps, b: &CJsonbOps) -> CJsonbOps {
    common!(CJsonbOps, a, b:
        key_exists key_presence exact_values array_length unnest_keys int_casts doc_presence row_quals path_casts
        raise_after_quals raise_after_filter raise_in_groups unnest_raise_rows tests_raise_in_groups streams
        where_flags table_elems paths_plan_cheap paths_exact float8_paths_bounded unnest_run unnest_arms
        unnest_two_level unnest_two_level_multi two_lookup_distinct_ok two_gran_set_new unnest_par)
}
fn scope(a: &CScopeOps, b: &CScopeOps) -> CScopeOps {
    CScopeOps {
        readiness: a.readiness,
        derived_layout: a.derived_layout.common(b.derived_layout),
        excl_ok: a.excl_ok.common(b.excl_ok),
        ring_col: a.ring_col.common(b.ring_col),
        exec: a.exec.common(b.exec),
        key_members: a.key_members.common(b.key_members),
        upper_paths: a.upper_paths.common(b.upper_paths),
        topk_paths: a.topk_paths.common(b.topk_paths),
        route_key: a.route_key.common(b.route_key),
        route_member: a.route_member.common(b.route_member),
        key_rows: a.key_rows.common(b.key_rows),
        topk_window_in_reach: a.topk_window_in_reach.common(b.topk_window_in_reach),
        members_covered: a.members_covered.common(b.members_covered),
        key_summary_state: a.key_summary_state.common(b.key_summary_state),
        build_router: a.build_router.common(b.build_router),
        build_member_router: a.build_member_router.common(b.build_member_router),
        router_nparts: a.router_nparts.common(b.router_nparts),
        router_counts: a.router_counts.common(b.router_counts),
        router_equal: a.router_equal.common(b.router_equal),
        router_intersect: a.router_intersect.common(b.router_intersect),
        ..*a
    }
}
fn hybrid(a: &CHybridOps, b: &CHybridOps) -> CHybridOps {
    common!(CHybridOps, a, b:
        numeric_keys scan survey table_has_preds fold_begin fold_cols fold_batch_scored fold_end can_hybrid
        open_hybrid batch_scores)
}
/// `a` when both are the same, null when one is null, and else what `both` makes of them, in `cx`.
///
/// # Safety
/// `a` and `b` must be null or valid.
unsafe fn in_context<T>(
    a: *const T,
    b: *const T,
    cx: *mut HostMemCtx,
    both: impl FnOnce(&T, &T) -> Result<T, SiftError>,
) -> Result<*const T, SiftError> {
    // SAFETY: as the caller promises.
    let (Some(first), Some(second)) = (unsafe { a.as_ref() }, unsafe { b.as_ref() }) else { return Ok(ptr::null()) };
    if a == b {
        return Ok(a);
    }
    let common = both(first, second)?;
    let at = pg_alloc_in(cx, size_of::<T>(), false)?.cast::<T>();
    // SAFETY: the memory is new and large enough, and PostgreSQL aligns it for every type.
    unsafe { at.write(common) };
    Ok(at)
}
/// A store that can do what `a` and `b` can both do, allocated in `cx`.
///
/// # Safety
/// `a` and `b` must be null or stores.
pub unsafe fn sift_rs_store_caps_intersect(
    a: *const CStoreOps,
    b: *const CStoreOps,
    cx: *mut HostMemCtx,
) -> Result<*const CStoreOps, SiftError> {
    // SAFETY: as the caller promises, and a store names null or its own operations.
    unsafe {
        in_context(a, b, cx, |a, b| {
            Ok(CStoreOps {
                order: in_context(a.order, b.order, cx, |a, b| Ok(order(a, b)))?,
                zone: in_context(a.zone, b.zone, cx, |a, b| Ok(zone(a, b)))?,
                jsonb: in_context(a.jsonb, b.jsonb, cx, |a, b| Ok(jsonb(a, b)))?,
                scope: in_context(a.scope, b.scope, cx, |a, b| Ok(scope(a, b)))?,
                hybrid: in_context(a.hybrid, b.hybrid, cx, |a, b| Ok(hybrid(a, b)))?,
                gpu: a.gpu && b.gpu,
                ..common!(CStoreOps, a, b: preagg dict par conn)
            })
        })
    }
}
