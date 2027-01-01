use core::cell::Cell;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;

use sift_abi::HostRel;
use sift_f2_l0::staged::StagedRows;
use sift_f2_l0::staged_deletes::StagedDeletes;
use sift_host::SiftError;
use sift_pg_base::pg::{LockMode, McxtOps, McxtRef, OpenRel, RelFields as _, guard, xact};
use sift_pg_base::zero::FromZeros as _;
use sift_pg_col::host::agg::sift_quarantine_skips;
use sift_pg_sys::pg;
use sift_pg_table::rows::rows_budget;
use sift_pg_table::types::{CSiftManifestRoute, CTxnStage};

use crate::abi::consts::SIFT_F2_HOST_INDEX;
use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::consts::RELKIND_INDEX;
use crate::f2::manifest::mf::io::{CSiftManifestEdit, sift_route_stats};
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::CPartDesc;
use crate::f2::storage::common::scope_alloc;
use crate::f2::storage::l0::ops::pg::calls::{BaseChange, queue_derived, work_mem_bytes};
use crate::f2::storage::l0::ops::pg::l0::stage_row_source;
use crate::f2::storage::l0::ops::stage::{held_bytes, sift_r3_stg_bulk_budget};
use crate::f2::storage::l0::rows::host_of;
use crate::f2::storage::root::entry::sift_batch_flush_rows;
use crate::f2::storage::root::rel::rel::sift_part_spec_clone_options;
use crate::f2::storage::root::stor::stor_mcxt_create;
use crate::host::{CSubXactCb, CXactCb};

/// `SIFT_SKIP_WRITE` in C.
const SKIP_WRITE: u32 = 0;

/// Opens the relation of a stage, which may have another object id by now.
///
/// # Safety
/// `st` is a live stage.
pub fn open_stage_rel(st: &mut CTxnStage) -> Result<Option<OpenRel>, SiftError> {
    let (relid, locator) = (st.relid, st.locator);
    let open = |relid| -> Result<Option<OpenRel>, SiftError> {
        Ok(OpenRel::<HostRel>::existing(relid, LockMode::ROW_EXCLUSIVE)?.filter(|rel| rel.locator() == locator))
    };
    if let Some(rel) = open(relid)? {
        return Ok(Some(rel));
    }
    // SAFETY: reads the catalog on the backend thread.
    let relid = guard(|| unsafe { pg::RelidByRelfilenumber(locator.spc_oid, locator.rel_number) })?;
    st.relid = relid;
    open(relid)
}
/// Lets `write` write what a stage holds, or `drop` drop it when the relation is gone or takes no writes.
///
/// # Safety
/// `st` is a live stage.
pub unsafe fn with_stage_rel(
    mut st: core::ptr::NonNull<CTxnStage>,
    write: impl FnOnce(&HostRel) -> Result<(), SiftError>,
    drop: impl FnOnce() -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    // SAFETY: as the caller promises.
    let Some(rel) = open_stage_rel(unsafe { st.as_mut() })? else {
        return drop();
    };
    let done = if is_quarantined(&rel)? { drop() } else { write(&rel) };
    rel.keep_lock();
    done
}
/// As [`with_stage_rel`] for a stage whose relation is there.
pub fn with_rel(relid: u32, write: impl FnOnce(&HostRel) -> Result<(), SiftError>) -> Result<(), SiftError> {
    let rel = OpenRel::<HostRel>::open(relid, LockMode::ROW_EXCLUSIVE)?;
    let done = write(&rel);
    rel.keep_lock();
    done
}
/// Whether the relation takes no writes because it is damaged.
fn is_quarantined(rel: &HostRel) -> Result<bool, SiftError> {
    // SAFETY: the relation is open.
    Ok(guard(|| unsafe { sift_quarantine_skips(rel.as_ptr(), SKIP_WRITE) })?)
}
/// Tells the table that staged rows of its own what becomes of the stage.
///
/// # Safety
/// `st` is a live stage, and `rel` its open relation if available.
pub unsafe fn sift_r3_stg_host_event_try(
    rel: Option<&HostRel>,
    st: &mut CTxnStage,
    event: c_int,
    a: u32,
    b: u32,
) -> Result<(), SiftError> {
    // SAFETY: as the caller promises.
    unsafe {
        let tell = st.host_event.ok_or_else(|| SiftError::invariant("a stage of a table has no event function"))?;
        Ok(guard(|| tell(rel.map_or(core::ptr::null_mut(), HostRel::as_ptr), st, event, a, b))?)
    }
}
/// Whether the table staged a row with an address from `lo` to `hi`.
///
/// # Safety
/// `st` is a live stage.
pub unsafe fn sift_r3_stg_host_holds_in(st: &CTxnStage, lo: u64, hi: u64) -> bool {
    // SAFETY: as the caller promises, and the function takes what the table staged.
    unsafe { st.host_holds_in.is_none_or(|holds| holds(st.host_stage.cast(), lo, hi)) }
}
fn clone_opt_slice<'a, T: Copy>(cx: McxtRef<'a>, values: &[T]) -> Result<Option<&'a [T]>, SiftError> {
    if values.is_empty() {
        return Ok(None);
    }
    Ok(Some(cx.alloc_slice(values)?))
}
/// An empty stage for a relation, in a context of its own that ends with the transaction.
pub unsafe fn sift_r3_stg_alloc_new_try(
    rel: &HostRel,
    spec: &CSiftPartSpec,
) -> Result<core::ptr::NonNull<CTxnStage>, SiftError> {
    unsafe {
        let cx = stor_mcxt_create(xact::top_context().as_ref(), c"sift stage", 0)?.into_raw();
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let row_source = stage_row_source(rel)?;
        let mut copy = guard(|| sift_part_spec_clone_options(spec, cx))?;
        let (from, to) = (spec, &mut copy);
        let memory = McxtRef::from_raw(cx);
        let (ncols, nsort) = (from.ncols.max(0) as usize, from.nsort.max(0) as usize);
        to.kinds = clone_opt_slice(memory, sift_pg_base::guard::opt_slice(from.kinds, ncols))?
            .map_or(ptr::null(), <[_]>::as_ptr);
        to.sort_cols = if nsort > 0 {
            clone_opt_slice(memory, sift_pg_base::guard::opt_slice(from.sort_cols, nsort))?
                .map_or(ptr::null(), <[_]>::as_ptr)
        } else {
            scope_alloc(size_of::<u16>(), true)?.leak().as_mut_ptr().cast::<u16>()
        };
        to.hints = clone_opt_slice(memory, sift_pg_base::guard::opt_slice(from.hints, ncols))?
            .map_or(ptr::null(), <[_]>::as_ptr);
        to.scales = clone_opt_slice(memory, sift_pg_base::guard::opt_slice(from.scales, ncols))?
            .map_or(ptr::null(), <[_]>::as_ptr);
        to.key_leaf = clone_opt_slice(memory, sift_pg_base::guard::opt_slice(from.key_leaf, ncols))?
            .map_or(ptr::null(), <[_]>::as_ptr);
        to.parent = clone_opt_slice(memory, sift_pg_base::guard::opt_slice(from.parent, ncols))?
            .map_or(ptr::null(), <[_]>::as_ptr);
        let budget = rows_budget()?;
        let mut owned = memory.own(CTxnStage {
            cx,
            relid: rel.oid(),
            locator: rel.locator(),
            spec: copy,
            routing: CSiftManifestRoute::new_zeroed(),
            cd_cache: ptr::null_mut(),
            host_stage: ptr::null_mut(),
            host_event: None,
            host_holds_in: None,
            bulk_rows: 0,
            bulk_budget: 0,
            host_pending: 0,
            host_mem: 0,
            row_source,
            sub_max: 0,
            dels: StagedDeletes::new(&budget)?,
            rows: StagedRows::new(budget, held_bytes())?,
            updates: Vec::new(),
        })?;
        let st = owned.get().ok_or_else(|| SiftError::invariant("A new stage is gone."))?;
        sift_route_stats.stages += 1;
        Ok(core::ptr::NonNull::from(st))
    }
}
pub unsafe fn sift_r3_stg_bulk_when_loading_try(rel: &HostRel, st: &mut CTxnStage) -> Result<(), SiftError> {
    unsafe {
        let (bytes, count) = (st.rows.mem_bytes() as u64, st.rows.len() as u64);
        if st.bulk_rows == 0
            && bytes >= work_mem_bytes()
            && count > 0
            && host_of(rel)?.1.host_kind == SIFT_F2_HOST_INDEX
        {
            st.bulk_budget = sift_r3_stg_bulk_budget();
            st.bulk_rows = sift_batch_flush_rows(st.bulk_budget, bytes / count);
        }
        Ok(())
    }
}
/// Commits a part, and says whether the relation is a table. `committed` also holds after an error that follows it.
pub fn sift_r3_sf_manifest_commit_add_try(
    rel: &HostRel,
    part_id: u64,
    key_lo: &[u8; sift_abi::format::SIFT_BOUND_BYTES],
    d: &CPartDesc,
    key_sig: u32,
    committed: &mut bool,
) -> Result<bool, SiftError> {
    let is_table = i32::from(rel.kind()) != RELKIND_INDEX;
    let mut edit = <CSiftManifestEdit as sift_pg_base::zero::FromZeros>::new_zeroed();
    edit.part_id = part_id;
    edit.key_lo = key_lo.as_ptr();
    edit.add_parts = core::ptr::from_ref(d).cast();
    edit.nadd = 1;
    edit.key_sig = key_sig;
    edit.committed = committed;
    manifest_commit_inner(rel, &edit)?;
    Ok(is_table)
}
/// Tells the readers of derived data about rows written, by subtransaction.
///
/// # Safety
/// `rel` is an open relation.
pub unsafe fn note_part_flushed(rel: &HostRel, compressed: bool, runs: &[(u32, usize)]) -> Result<(), SiftError> {
    // SAFETY: as the caller promises.
    unsafe {
        let (store, host) = host_of(rel)?;
        guard(|| (host.reset_shred_keys)(rel.as_ptr(), ptr::from_ref(store).cast_mut()))?;
        queue_derived(rel, if compressed { BaseChange::COMPRESSED } else { BaseChange::ROWS }, runs)
    }
}
/// Has PostgreSQL call these functions at the end of each transaction and subtransaction from now on.
pub fn call_at_end(registered: &Cell<bool>, xact: CXactCb, subxact: CSubXactCb) -> Result<(), SiftError> {
    guard(|| {
        (crate::host::bindings().crt.sift_xact_touch)();
        if !registered.get() {
            (crate::host::bindings().crt.sift_xact_callback)(xact, ptr::null_mut());
            (crate::host::bindings().crt.sift_subxact_callback)(subxact, ptr::null_mut());
            registered.set(true);
        }
    })?;
    Ok(())
}
