#![allow(
    non_camel_case_types,
    non_snake_case,
    non_upper_case_globals,
    missing_debug_implementations,
    clippy::missing_safety_doc
)]

#[cfg_attr(feature = "pg17", path = "../../bindings/pg17.rs")]
#[cfg_attr(feature = "pg19", path = "../../bindings/pg19.rs")]
#[cfg_attr(not(any(feature = "pg17", feature = "pg19")), path = "../../bindings/pg18.rs")]
#[allow(unsafe_op_in_unsafe_fn, clippy::all, clippy::pedantic, clippy::undocumented_unsafe_blocks)]
mod bindings;

/// Functions over live server objects, which share one contract.
macro_rules! of_live {
    ($($name:ident $(<$generic:ident>)? ($($arg:ident: $ty:ty),+) -> $ret:ty => $body:expr;)*) => { $(
        /// # Safety
        /// Every pointer must address a live object of its type, and an index must be inside it. Can raise an error.
        #[inline(always)]
        #[allow(unused_unsafe)]
        pub unsafe fn $name $(<$generic>)? ($($arg: $ty),+) -> $ret {
            // SAFETY: the caller passes live objects.
            unsafe { $body }
        }
    )* };
}

mod catalog;
mod datum;
mod exec;
mod fmgr;
mod node;
mod page;
mod plan;
mod rmgr;
mod rt;
mod scope;
#[cfg(all(feature = "host-pg", feature = "testing"))]
mod selftest;
#[cfg(all(feature = "host-pg", feature = "testing"))]
pub use selftest::sift_rs_test_pg_bindings;
mod table;
mod tuple;
mod varatt;

pub use bindings::*;

/// # Safety
/// Initialize all columns before returning. The descriptor belongs to the current
/// memory context. PostgreSQL can raise an error during construction.
pub unsafe fn tuple_desc(natts: core::ffi::c_int, init: impl FnOnce(TupleDesc)) -> TupleDesc {
    // SAFETY: the caller supplies the entries for this new descriptor.
    unsafe {
        let desc = bindings::CreateTemplateTupleDesc(natts);
        init(desc);
        #[cfg(feature = "pg19")]
        bindings::TupleDescFinalize(desc);
        desc
    }
}

/// # Safety
/// `desc`, `values`, and `isnull` must be valid for `desc->natts` attributes. Can raise an error.
#[inline]
pub unsafe fn form_minimal_tuple(desc: TupleDesc, values: *const Datum, isnull: *const bool) -> MinimalTuple {
    // SAFETY: caller passes valid tuple descriptor and arrays matching `natts`.
    unsafe {
        #[cfg(feature = "pg17")]
        {
            bindings::heap_form_minimal_tuple(desc, values, isnull)
        }
        #[cfg(not(feature = "pg17"))]
        {
            bindings::heap_form_minimal_tuple(desc, values, isnull, 0)
        }
    }
}

/// # Safety
/// `ssup` must be a live initialized `SortSupport`. Can raise an error.
#[inline]
unsafe fn apply_sort_with(
    datum1: Datum,
    is_null1: bool,
    datum2: Datum,
    is_null2: bool,
    ssup: SortSupport,
    cmp: Option<unsafe extern "C-unwind" fn(Datum, Datum, SortSupport) -> core::ffi::c_int>,
) -> core::ffi::c_int {
    unsafe {
        if is_null1 {
            if is_null2 {
                0
            } else if (*ssup).ssup_nulls_first {
                -1
            } else {
                1
            }
        } else if is_null2 {
            if (*ssup).ssup_nulls_first { 1 } else { -1 }
        } else {
            let mut compare = match cmp {
                Some(f) => f(datum1, datum2, ssup),
                None => 0,
            };
            if (*ssup).ssup_reverse {
                compare = if compare == i32::MIN { i32::MAX } else { -compare };
            }
            compare
        }
    }
}
/// # Safety
/// `ssup` must be a live `SortSupportData` with a valid `comparator`.
#[inline]
pub unsafe fn apply_sort_comparator(
    datum1: Datum,
    is_null1: bool,
    datum2: Datum,
    is_null2: bool,
    ssup: SortSupport,
) -> core::ffi::c_int {
    unsafe { apply_sort_with(datum1, is_null1, datum2, is_null2, ssup, (*ssup).comparator) }
}
/// # Safety
/// `ssup` must be a live `SortSupportData` with `abbrev_full_comparator` set.
#[inline]
pub unsafe fn apply_sort_abbrev_full_comparator(
    datum1: Datum,
    is_null1: bool,
    datum2: Datum,
    is_null2: bool,
    ssup: SortSupport,
) -> core::ffi::c_int {
    unsafe { apply_sort_with(datum1, is_null1, datum2, is_null2, ssup, (*ssup).abbrev_full_comparator) }
}
/// # Safety
/// `slot` must be a live virtual `TupleTableSlot`. Can raise an error.
#[inline]
pub unsafe fn copy_virtual_minimal_tuple(slot: *mut TupleTableSlot, extra: u32) -> MinimalTuple {
    unsafe {
        #[cfg(feature = "pg17")]
        {
            let _ = extra;
            bindings::TTSOpsVirtual.copy_minimal_tuple.map_or(core::ptr::null_mut(), |f| f(slot))
        }
        #[cfg(not(feature = "pg17"))]
        {
            bindings::TTSOpsVirtual.copy_minimal_tuple.map_or(core::ptr::null_mut(), |f| f(slot, extra as usize))
        }
    }
}

/// # Safety
/// `slot` must be a live `TupleTableSlot` and `should_free` valid. Can raise an error.
#[inline]
pub unsafe fn exec_fetch_slot_minimal_tuple(slot: *mut TupleTableSlot, should_free: *mut bool) -> MinimalTuple {
    unsafe {
        let ops = (*slot).tts_ops;
        if let Some(get) = (*ops).get_minimal_tuple {
            *should_free = false;
            return get(slot);
        }
        *should_free = true;
        #[cfg(feature = "pg17")]
        {
            (*ops).copy_minimal_tuple.map_or(core::ptr::null_mut(), |f| f(slot))
        }
        #[cfg(not(feature = "pg17"))]
        {
            (*ops).copy_minimal_tuple.map_or(core::ptr::null_mut(), |f| f(slot, 0))
        }
    }
}

/// # Safety
/// `scan` must be a live bitmap `TableScanDesc` and `offsets` have room for `MaxHeapTuplesPerPage`.
#[inline]
pub unsafe fn tbm_scan_next(
    scan: *mut TableScanDescData,
    offsets: *mut OffsetNumber,
) -> Option<(BlockNumber, bool, bool, core::ffi::c_int)> {
    #[cfg(feature = "pg17")]
    {
        let _ = (scan, offsets);
        None
    }
    #[cfg(not(feature = "pg17"))]
    unsafe {
        let mut r = core::mem::MaybeUninit::<TBMIterateResult>::zeroed();
        let rp = r.as_mut_ptr();
        if !bindings::tbm_iterate(&raw mut (*scan).st.rs_tbmiterator, rp) {
            return None;
        }
        if bindings::InterruptPending != 0 {
            bindings::ProcessInterrupts();
        }
        let count =
            if (*rp).lossy { -1 } else { bindings::tbm_extract_page_tuple(rp, offsets, MaxHeapTuplesPerPage as u32) };
        Some(((*rp).blockno, (*rp).lossy, (*rp).recheck, count))
    }
}

/// # Safety
/// Calls PostgreSQL `vacuum_delay_point`. Can raise an error.
#[inline]
pub unsafe fn vacuum_delay_point_compat() {
    unsafe {
        #[cfg(feature = "pg17")]
        bindings::vacuum_delay_point();
        #[cfg(not(feature = "pg17"))]
        bindings::vacuum_delay_point(false);
    }
}

/// # Safety
/// `rel` must be a live `Relation`. Can raise an error.
#[inline]
pub unsafe fn vac_update_relstats_compat(
    rel: Relation,
    num_pages: BlockNumber,
    num_tuples: f64,
    hasindex: bool,
    frozenxid: TransactionId,
    minmulti: MultiXactId,
) {
    unsafe {
        let (mut fz, mut mz) = (false, false);
        #[cfg(feature = "pg17")]
        bindings::vac_update_relstats(
            rel,
            num_pages,
            num_tuples,
            0,
            hasindex,
            frozenxid,
            minmulti,
            &raw mut fz,
            &raw mut mz,
            false,
        );
        #[cfg(not(feature = "pg17"))]
        bindings::vac_update_relstats(
            rel,
            num_pages,
            num_tuples,
            0,
            0,
            hasindex,
            frozenxid,
            minmulti,
            &raw mut fz,
            &raw mut mz,
            false,
        );
    }
}

/// # Safety
/// `rel` must be a live `Relation`. Can raise an error.
#[inline]
pub unsafe fn pgstat_report_vacuum_compat(rel: Relation, live: f64, dead: f64, start: TimestampTz) {
    unsafe {
        #[cfg(feature = "pg19")]
        bindings::pgstat_report_vacuum(rel, live as i64, dead as i64, start);
        #[cfg(not(any(feature = "pg17", feature = "pg19")))]
        bindings::pgstat_report_vacuum((*rel).rd_id, (*(*rel).rd_rel).relisshared, live as i64, dead as i64, start);
        #[cfg(feature = "pg17")]
        {
            let _ = start;
            bindings::pgstat_report_vacuum((*rel).rd_id, (*(*rel).rd_rel).relisshared, live as i64, dead as i64);
        }
    }
}

/// # Safety
/// `root` and `rel` must be live planner structs. Can raise an error.
#[inline]
pub unsafe fn create_tidscan_paths_compat(root: *mut PlannerInfo, rel: *mut RelOptInfo) -> bool {
    unsafe {
        #[cfg(feature = "pg17")]
        {
            bindings::create_tidscan_paths(root, rel);
            false
        }
        #[cfg(not(feature = "pg17"))]
        {
            bindings::create_tidscan_paths(root, rel)
        }
    }
}

#[inline]
pub const fn full_xid_from_allowable_at(next: u64, xid: TransactionId) -> u64 {
    let mut epoch = (next >> 32) as u32;
    let next_xid = next as u32;
    if xid > next_xid {
        epoch = epoch.wrapping_sub(1);
    }
    ((epoch as u64) << 32) | (xid as u64)
}

pub use catalog::*;
pub use datum::*;
pub use exec::*;
pub use fmgr::*;
pub use node::*;
pub use page::*;
pub use plan::*;
pub use rmgr::*;
pub use rt::*;
pub use scope::*;
pub use table::*;
pub use tuple::*;
pub use varatt::*;

/// Names the major version of these bindings in the archive. `scripts/build/exports.sh` refuses to link another.
#[cfg_attr(feature = "pg17", unsafe(export_name = "sift.pg.17"))]
#[cfg_attr(feature = "pg19", unsafe(export_name = "sift.pg.19"))]
#[cfg_attr(not(any(feature = "pg17", feature = "pg19")), unsafe(export_name = "sift.pg.18"))]
pub static BUILT_FOR: u8 = 0;

#[cfg(all(feature = "pg17", feature = "pg19"))]
compile_error!("the library is built for one PostgreSQL major: enable pg17 or pg19, or neither for 18");
