use super::abi::{SpecView, to_f2b_span};
use crate::f2::scope::common::Datum;
use crate::scope::exec::run::pg::{
    base_type, btree_cursor_close, btree_cursor_eval, btree_cursor_matches, btree_cursor_open, btree_cursor_probe,
    scan_column_type, slot_step, store_result_row,
};
use crate::scope::leaf::call_host_init;
use crate::scope::store::open::{KeyCodes, OpenRequest, OpenScope, PlannedMaps, ScopeRead, sift_f2_scope_plan_keymap};
use crate::shared::CScopeSpec;

use core::ptr;
use sift_abi::{HostRel, HostSlot, HostSnap, PgCustomScanState, PgExecutorState, PgExprContext};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::executor::Executor;
use sift_pg_base::pg::{LockMode, guard};
use sift_pg_sys::pg::{self, ExprState};

/// Opens a relation of the plan, whose lock the executor holds. [`rel_close`] closes it.
pub fn rel_open(oid: u32, is_table: bool) -> Result<*mut HostRel, SiftError> {
    let open = if is_table { pg::table_open } else { pg::index_open };
    // SAFETY: both take any object id, and raise for one that they refuse.
    Ok(guard(|| unsafe { open(oid, LockMode::ACCESS_SHARE.as_raw()) })?.cast())
}

/// Closes a relation and keeps its lock.
///
/// # Safety
/// The relation is one of [`rel_open`], and nothing uses it after this.
pub unsafe fn rel_close(rel: *mut HostRel) {
    // SAFETY: the caller's promise. Closing what is open raises nothing.
    unsafe { pg::relation_close(rel.cast(), LockMode::NO_LOCK.as_raw()) };
}

pub fn count_index_scan(index: &HostRel) -> Result<(), SiftError> {
    // SAFETY: the index is open.
    Ok(guard(|| unsafe { pg::pgstat_count_index_scan(index.as_ptr().cast()) })?)
}

/// Whether a query of a transaction with one snapshot comes after changes of that transaction.
pub fn reads_own_changes(query: &PgExecutorState) -> bool {
    let changed = |snap: &HostSnap| {
        // SAFETY: a `&HostSnap` is a live snapshot.
        unsafe { (*snap.as_ptr().cast::<pg::SnapshotData>()).curcid > 0 }
    };
    // SAFETY: a setting of this backend.
    let one_snapshot = unsafe { pg::XactIsoLevel >= pg::XACT_REPEATABLE_READ as i32 };
    one_snapshot && query.snapshot().is_some_and(changed)
}

/// The codes of the keys of scope `ord`, null for keys that are their own codes.
pub fn planned_key_map(rel: &HostRel, summary: u32, ord: i32) -> Result<*mut CSiftKeyMap, SiftError> {
    // SAFETY: the relation is open.
    unsafe { Ok(guard(|| sift_f2_scope_plan_keymap(rel.as_ptr(), summary, ord))?) }
}

pub(crate) struct ArrayElements<'a> {
    data: &'a [core::mem::MaybeUninit<Datum>],
    nulls: &'a [bool],
}

impl ArrayElements<'_> {
    pub(crate) fn iter(&self) -> impl ExactSizeIterator<Item = Option<Datum>> + '_ {
        // PostgreSQL supplies a Datum only for non-null elements.
        self.data.iter().zip(self.nulls).map(|(d, &null)| (!null).then(|| unsafe { d.assume_init() }))
    }
}

/// # Safety
/// The array and its PostgreSQL allocation context must remain live throughout the callback.
pub(crate) unsafe fn with_array<T>(
    arr: Datum,
    read: impl FnOnce(u32, ArrayElements<'_>) -> Result<T, SiftError>,
) -> Result<T, SiftError> {
    let array = call_host_init(
        sift_pg_f2_storage::storage::leaf::primitives::DatumGetArrayTypeP { value0: arr as u64, ..Default::default() },
        |r, err| unsafe { r.call(err) },
    )?;
    let n = array.index0 as usize;
    let data = unsafe { crate::guard::opt_slice(array.arg0.cast(), n) };
    let nulls = unsafe { crate::guard::opt_slice(array.arg1, n) };
    read(array.oid0, ArrayElements { data, nulls })
}

#[inline]
pub unsafe fn scan_col_typid(st: &PgCustomScanState, col: i32) -> u32 {
    unsafe { scan_column_type(ptr::from_ref(st).cast_mut(), col) }
}

#[inline]
pub unsafe fn push_row_raw(st: &mut PgCustomScanState, v: &mut [Datum], n: &mut [bool]) -> Result<(), SiftError> {
    unsafe { store_result_row(st, v.as_mut_ptr(), n.as_mut_ptr()) }
}

/// Owned PostgreSQL btree probe cursor, closed automatically on drop.
#[derive(Debug)]
pub struct BtreeCursor {
    raw: *mut u8,
    key_type: u32,
}

impl BtreeCursor {
    pub unsafe fn open(
        oid: u32,
        is_table: bool,
        snap: Option<&HostSnap>,
        rel: Option<&HostRel>,
    ) -> Result<Option<Self>, SiftError> {
        let snap_p = snap.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut());
        let rel_p = rel.map_or(ptr::null_mut(), |r| ptr::from_ref(r).cast_mut());
        let (raw, key_type, ok) = unsafe { btree_cursor_open(oid, is_table, snap_p, rel_p.cast()) }?;
        if ok {
            Ok(Some(Self { raw, key_type }))
        } else {
            let mut raw = raw;
            if !raw.is_null() {
                unsafe { btree_cursor_close(&mut raw) };
            }
            Ok(None)
        }
    }

    #[inline]
    pub const fn key_type(&self) -> u32 {
        self.key_type
    }

    #[inline]
    pub unsafe fn probe(&mut self, kdat: Datum) -> Result<Option<&mut HostSlot>, SiftError> {
        let (slot, hit) = unsafe { btree_cursor_probe(&mut self.raw, kdat) }?;
        Ok(if hit { unsafe { slot.cast::<HostSlot>().as_mut() } } else { None })
    }

    #[inline]
    pub unsafe fn eval(
        &mut self,
        use_slot: bool,
        ec: &PgExprContext,
        es: &mut ExprState,
    ) -> Result<(Datum, bool), SiftError> {
        unsafe { btree_cursor_eval(&mut self.raw, use_slot, ec.as_ptr().cast(), ptr::from_mut(es).cast()) }
    }
}

impl Drop for BtreeCursor {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            unsafe { btree_cursor_close(&mut self.raw) };
        }
    }
}

#[inline]
pub unsafe fn btree_eq_col(cd: Datum, slot: &mut HostSlot, att: i32) -> Result<bool, SiftError> {
    unsafe { btree_cursor_matches(cd, slot, att) }
}

#[inline]
pub unsafe fn two_slot_op(slot: &mut HostSlot, i0: i32, i1: i32, k0: i64) -> Result<(), SiftError> {
    unsafe { slot_step(ptr::from_mut(slot).cast(), i0, i1, k0) }
}

#[inline]
pub fn two_base_type_ex(oid: u32, elem_mode: i32) -> Result<u32, SiftError> {
    base_type(oid as i32, elem_mode)
}

#[inline]
pub fn two_base_type(oid: u32) -> Result<u32, SiftError> {
    two_base_type_ex(oid, 0)
}

/// Opens the summary of `sp` for `keys`, all of them when none are given; none when it cannot serve the statement.
///
/// # Safety
/// `sp` is a planned scope of `base`.
pub unsafe fn scope_open_summary<'a>(
    base: &'a HostRel,
    sp: &CScopeSpec,
    key_map: Option<KeyCodes<'a>>,
    snap: &'a HostSnap,
    span: ScopeSpanC,
    keys: &[i64],
) -> Result<Option<OpenScope<'a>>, SiftError> {
    unsafe {
        let view = SpecView::new(sp);
        let (info, aggs) = crate::f2::scope::exec::merge::read_scope_agg_items(&view);
        let nmap = if info.map_each { (info.nmap_active.max(1) as usize).min(info.map_slots.len()) } else { 0 };
        let (measures, dim_bins) = sift_f2_agg::scope::merge_lookup::plan_scope_open_measures(
            info.map_each,
            &info.map_slots[..nmap],
            info.nbin_bands,
            info.bin_band_meas,
            info.has_dim_usage,
            &aggs,
        );
        let distinct = view.has_agg_kind(true) || info.by_member || info.has_member_lookup;
        ScopeRead {
            base,
            summary: None,
            summary_gen: sp.summary_gen,
            ord: sp.ord,
            snap,
            excl_col: sp.excl_col,
            keys,
            key_map,
            maps: PlannedMaps::from_raw(sp.map_meas.cast()),
            span: to_f2b_span(span),
            request: OpenRequest {
                live: true,
                distinct,
                complete_maps: sp.map_each,
                dim_bins,
                measures,
                dim_mask: sp.dim_mask,
                nkeys: keys.len() as u32,
                retried: false,
            },
        }
        .open_planned(sp.summary_oid)
    }
}
