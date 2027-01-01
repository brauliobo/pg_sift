use core::ffi::c_void;
use core::ptr;
use sift_pg_table::types::CF2KeySet;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_col_am::am_orch::make_sqlstate;
use sift_f2_l0::rows::Rows;
use sift_f2_l0::rows::batch::Pick;
use sift_host::SiftError;
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::zero::FromZeros;
use sift_pg_table::rows::new_rows;
use sift_pg_table::types::CSiftF2Store;

use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::abi::consts::SIFT_TIER_HOT_L0;
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::granule::part::{SiftR3PartWriteRowsArgs, sift_r3_part_write_rows};
use crate::f2::storage::l0::gbuf::pin_cache::sift_r3_gbuf_single_row;
use crate::f2::storage::l0::ops::slab::read_slab;
use crate::f2::storage::l0::ops::slab_flush::flush_slab;
use crate::f2::storage::l0::ops::stage::stage_exports::sift_r3_stage_flush;
use crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending;
use crate::f2::storage::l0::rows::lend;
use crate::f2::storage::part::vis::sift_vis_inserted_cached;
use crate::f2::storage::root::cache::CSiftPlanSnapshot;
use crate::f2::storage::root::scan::locate::CSiftF2Loc;
use crate::host::CXidCache;

/// How a statement reads the slabs of a relation.
struct SlabReads<'a> {
    spec: &'a CSiftPartSpec,
    snap: *mut HostSnap,
    in_recovery: bool,
}

unsafe fn slab_reads<'a>(store: &CSiftF2Store) -> Result<SlabReads<'a>, SiftError> {
    let (mut spec, mut snap, mut in_recovery) = (ptr::null_mut(), ptr::null_mut(), false);
    // SAFETY: the caller has the store open, and its spec lives as long.
    unsafe {
        host_result!(f2e_slab_info(ptr::from_ref(store).cast_mut(), &mut spec, &mut snap, &mut in_recovery))?;
        Ok(SlabReads { spec: &*spec.cast(), snap, in_recovery })
    }
}

pub(super) fn slab_error(what: &str, part_id: u64) -> SiftError {
    SiftError::host_sqlstate(
        make_sqlstate(b'4', b'0', b'0', b'0', b'1') as u32,
        format!("the micro-slab of partition {part_id} {what}"),
    )
    .with_hint("Run the statement again.")
}

/// The rows of a slab which the statement sees, sorted; `expected` says how many there have to be.
///
/// # Safety
/// `store` must be that of the open relation `rel`.
pub(super) unsafe fn slab_visible_rows(
    rel: &HostRel,
    store: &CSiftF2Store,
    part_id: u64,
    head: u32,
    expected: Option<u64>,
) -> Result<Rows, SiftError> {
    // SAFETY: the caller promises it, and the cache is set up before it is asked.
    unsafe {
        let SlabReads { spec, snap, in_recovery } = slab_reads(store)?;
        let mut rows = new_rows(spec)?;
        read_slab(rel, part_id, head, spec, snap, &Pick::default(), Some(&mut rows))?;
        if in_recovery && !snap.is_null() {
            let mut cache = CXidCache::new_zeroed();
            (crate::host::bindings().crt.sift_xid_cache_init)(&mut cache, snap);
            let cache = ptr::from_mut(&mut cache).cast();
            rows.drop_if(|rows, row| !sift_vis_inserted_cached(cache, rows.xmins()[row], rows.cmins()[row]))?;
        }
        if expected.is_some_and(|count| count != rows.len() as u64) {
            return Err(slab_error("changed while the statement read it", part_id));
        }
        rows.sort()?;
        Ok(rows)
    }
}

/// The rows of a slab as a part in the current memory context, and what describes it.
///
/// # Safety
/// `store` must be that of the open relation `rel`, and `rows` made for its spec and not empty.
pub(super) unsafe fn slab_part(
    rel: &HostRel,
    store: &CSiftF2Store,
    part_id: u64,
    rows: &Rows,
) -> Result<(*mut CSiftPart, CSiftPartDesc), SiftError> {
    let mut part = ptr::null_mut();
    let mut desc = CPartDesc::new_zeroed();
    // SAFETY: the caller promises it, and the lent rows live until the part is made.
    unsafe {
        let lent = lend(rows, slab_reads(store)?.spec)?;
        sift_r3_part_write_rows(SiftR3PartWriteRowsArgs {
            rel: ptr::from_ref(rel).cast_mut(),
            part_id: part_id as u32,
            part_gen: 0,
            level: 0,
            tier: SIFT_TIER_HOT_L0,
            rows: ptr::from_ref(&*lent).cast(),
            memory: &raw mut part,
            out: &mut desc,
        })?;
        Ok((part.cast(), *ptr::from_ref(&desc).cast()))
    }
}

pub(super) unsafe fn slab_locate_rs(
    rel: &HostRel,
    store: &CSiftF2Store,
    e: &CSiftPartitionEntry,
    l0_head: u32,
    tid: u64,
    loc_out: &mut CSiftF2Loc,
) -> Result<bool, SiftError> {
    // SAFETY: the caller has the relation and its store open, and gives a place for the answer.
    unsafe {
        let SlabReads { spec, snap, .. } = slab_reads(store)?;
        let (pick, mut rows) = (Pick { tid: Some(tid), cols: None }, new_rows(spec)?);
        read_slab(rel, e.part_id, l0_head, spec, snap, &pick, Some(&mut rows))?;
        let row = rows.tids().iter().position(|&at| at == tid);
        if let Some(row) = row {
            let gb = sift_r3_gbuf_single_row(rel, e.part_id as u32, l0_head, &rows, row)?;
            *loc_out = CSiftF2Loc { entry: *e, gb, ..CSiftF2Loc::new_zeroed() };
            return Ok(true);
        }
        Ok(false)
    }
}
unsafe extern "C" fn scan_part_match_cb(e: *const CSiftPartitionEntry, arg: *mut c_void) -> bool {
    unsafe { crate::f2::storage::part::prune::sift_f2_entry_overlaps(&*e.cast(), &*arg.cast()) }
}
pub(super) unsafe fn slab_hydrated_rs<'a>(
    rel: &HostRel,
    mcxt: McxtRef<'a>,
    keys: Option<&CF2KeySet>,
    flush_stage: bool,
) -> Result<&'a CSiftPlanSnapshot, sift_host::SiftError> {
    unsafe {
        if flush_stage && sift_stage_has_pending(rel.as_ptr()) {
            sift_r3_stage_flush(rel.as_ptr())?;
        }
        let plan_out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            let (callback, arg) = keys.map_or((ptr::null_mut(), ptr::null_mut()), |keys| {
                ((scan_part_match_cb as *const ()).cast_mut().cast(), ptr::from_ref(keys).cast_mut().cast())
            });
            f2e_slab_plan(rel.as_ptr(), mcxt.as_ptr(), callback, arg, output, eb)
        })?;
        plan_out.cast::<CSiftPlanSnapshot>().as_ref().ok_or_else(|| sift_host::SiftError::invariant("no slab plan"))
    }
}
pub(super) unsafe fn slab_flush_part_rs(
    rel: &HostRel,
    store: &CSiftF2Store,
    e: &CSiftPartitionEntry,
) -> Result<bool, sift_host::SiftError> {
    unsafe { flush_slab(rel, e.part_id, &e.key_lo, slab_reads(store)?.spec, INVALID_BLOCK_NUMBER) }
}
sift_pg_base::pg_status! {
    fn f2e_slab_plan(rel: *mut HostRel, cx: *mut sift_abi::HostMemCtx, matches: *mut c_void, arg: *mut c_void, plan: *mut *mut c_void);
    pub(super) fn f2e_slab_info(store: *mut CSiftF2Store, spec: *mut *mut c_void, snapshot: *mut *mut sift_abi::HostSnap, recovery: *mut bool);
}
