#![allow(clippy::too_many_arguments, clippy::missing_safety_doc)]
use crate::f2::manifest::col_delta_types::CSiftCell;
use crate::f2::manifest::common::ACCESS_EXCLUSIVE_LOCK;
use crate::f2::manifest::core_f2::*;
use crate::f2::manifest::core_f2_wrap_f2r::sift_f2r_pg_walk_open_part_try;
use crate::f2::manifest::fsm::rt_release::release_unpublished_quiet;
use crate::f2::manifest::fsm::rt_sweep::note_orphans;
use crate::f2::manifest::mf::rt_parts::read_parts_vec;
use crate::f2::manifest::mf::rt_read::find_key_ver_inner;
use crate::f2::manifest::mf::rt_tail::part_tail_read_chain_inner;
use crate::f2::manifest::mf::state::ScratchMcxtGuard;

use crate::f2::manifest::{CSiftExtent, CSiftPartTailView};

use crate::manifest::col_delta_idx::SiftCdGroupCellFn;

use crate::manifest::core_ext_vis::{CSiftVisF2Guard, sift_rs_vis_f2_part};
use crate::manifest::core_f2::{Cf2Gate, Cf2InvalidateBlocks, Cf2TryRelation, Cf2WaitTail, PeekPhase};

use core::ffi::{c_char, c_int, c_void};

use sift_abi::format::SIFT_PART_FLAG_DV_SETTLED;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_manifest::bounds::SIFT_BOUND_BYTES;
use sift_f2_manifest::wire::{SiftPartDesc, SiftPartitionEntry};
use sift_pg_base::pg::xact::hold_interrupts;
use sift_pg_base::pg_leaf;
/* ---- Common MemoryContext PG hooks ---- */
#[inline]
pub(crate) unsafe fn sift_r3_pfree<T>(ptr_val: *mut T) {
    unsafe { pfree(ptr_val.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_r3_gen_mcxt_create_try(
    parent: &HostMemCtx,
    name: *const c_char,
) -> Result<*mut HostMemCtx, sift_host::SiftError> {
    const GEN_BLOCK_BYTES: usize = 64 * 1024;
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            GenerationContextCreate(
                parent.as_ptr(),
                name,
                crate::consts::SIFT_MEM_INIT_BLOCK,
                GEN_BLOCK_BYTES,
                GEN_BLOCK_BYTES,
            )
        })
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_mcxt_set_parent(cx: &HostMemCtx, parent: &HostMemCtx) {
    unsafe { sift_cache_adopt_in(cx.as_ptr(), parent.as_ptr()) };
}
#[inline]
pub(crate) unsafe fn sift_r3_mcxt_mem_allocated(cx: &HostMemCtx, recurse: bool) -> usize {
    unsafe { MemoryContextMemAllocated(cx.as_ptr(), recurse) }
}
/* ---- ColDelta & Overlay PG hooks ---- */
#[inline]
pub(crate) fn sift_r3_col_delta_enabled() -> bool {
    (cf2_env_flags().n0 & 16) != 0
}
pub(crate) unsafe fn sift_r3_cd_ops_visible_try(
    ops: &sift_pg_table::leaf::cd_exec::CSiftColDeltaOps,
    xmin: u32,
    cid: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| (ops.visible)(ops.ctx, xmin, cid)) }
}
pub use crate::f2::storage::codec::p1::sift_r3_p1_mem_release_os as sift_r3_mem_release_os;
pub use crate::host::sift_cache_delete_context as sift_r3_cache_delete_context;
#[inline]
pub(crate) fn sift_r3_phase_visit_pm_unref() {
    let mut a = PeekPhase { n1: 0, n0: 3 };
    unsafe { a.read() };
}
#[inline]
pub(crate) fn sift_r3_phase_visit_pm_ref() {
    let mut a = PeekPhase { n1: 1, n0: 3 };
    unsafe { a.read() };
}
pub(crate) unsafe extern "C" fn pm_unref_cb(arg: *mut c_void) {
    unsafe { sift_pg_table::common::sift_col_delta_part_map_unref(arg.cast()) };
}
#[inline]
pub(crate) unsafe fn sift_r3_cdi_load_leaves_try(
    load_leaves: crate::manifest::fm_entry::LoadLeavesFn,
    load_ctx: *mut c_void,
    leaves: *const c_int,
    nleaves: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| load_leaves(load_ctx, leaves, nleaves)) }
}

#[inline]
pub(crate) unsafe fn sift_r3_cdi_group_cb_try(
    fn_ptr: SiftCdGroupCellFn,
    leaf_idx: u16,
    kind: u32,
    is_elem: bool,
    elem_idx: u32,
    elem_count: u32,
    cell: *const CSiftCell,
    ctx: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            fn_ptr(leaf_idx, kind, is_elem, elem_idx, elem_count, cell, ctx);
        })
    }
}
/* ---- Extent & Vis PG hooks ---- */
pub(crate) unsafe fn sift_r3_vis_f2_part_try(
    index: &HostRel,
    er: &SiftPartitionEntry,
    dr: &SiftPartDesc,
    g: &mut CSiftVisF2Guard,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        g.part_id = er.part_id;
        g.key_lo = er.key_lo;
        g.part_gen = dr.part_gen;
        g.dv_gen = dr.dv_gen;
        g.dv_blk = dr.dv_blk;
        g.dv_len = 0;
        let takes =
            dr.dv_blk != INVALID_BLOCK_NUMBER && (u32::from(dr.flags) & SIFT_PART_FLAG_DV_SETTLED) == 0 && dr.ndead > 0;
        if !takes {
            g.moved = false;
            return Ok(());
        }
        let mut dv_len = 0u32;
        let untailed = sift_pg_base::pg::pg_try_call(|| {
            crate::f2::storage::l0::delvec::v2_append::sift_dv_stream_untailed(index.as_ptr(), dr.dv_blk, &mut dv_len)
        })?;
        g.dv_len = dv_len;
        g.moved = !untailed;
        Ok(())
    }
}
#[inline]
pub(crate) fn sift_r3_vis_f2_manifest_now_try(index: &HostRel) -> Result<u64, sift_host::SiftError> {
    let meta = unsafe {
        sift_pg_base::pg::pg_try_call(|| crate::f2::storage::root::rel::meta_ops::sift_col_meta_read(index.as_ptr()))?
    };
    Ok(meta.manifest_version)
}
pub(crate) unsafe fn sift_r3_vis_f2_desc_try(
    index: &HostRel,
    scan_ver: u64,
    dr: &SiftPartDesc,
    gr: &mut CSiftVisF2Guard,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (_ver, e) = find_key_ver_inner(index, Some(&dr.key_lo), false)?;
        sift_rs_vis_f2_part(gr, &e, dr)?;
        let mut tv = CSiftPartTailView::none(false);
        let found = part_tail_read_chain_inner(index, &e, scan_ver, dr.part_gen, &mut tv)?;
        if !found {
            gr.moved = true;
            gr.remapped = true;
        } else {
            gr.remapped = tv.has_col_delta;
        }
        Ok(())
    }
}
#[inline]
pub(crate) fn sift_r3_vis_dv_stream_len_try(
    index: &HostRel,
    dv_blk: u32,
    out_len: &mut u32,
) -> Result<(), sift_host::SiftError> {
    *out_len = unsafe {
        sift_pg_base::pg::pg_try_call(|| crate::f2::storage::l0::delvec::api::sift_dv_stream_len(index, dv_blk))?
    };
    Ok(())
}
pub(crate) unsafe fn sift_r3_vis_part_unchanged_try(
    index: &HostRel,
    part_id: u64,
    kl: &[u8; SIFT_BOUND_BYTES],
    part_gen: u64,
    dv_gen: u64,
) -> Result<bool, sift_host::SiftError> {
    let (_ver, e) = find_key_ver_inner(index, Some(kl), false)?;
    if e.part_id != part_id {
        return Ok(false);
    }
    Ok(match read_parts_vec(index, &e, None, None, None, None)? {
        Some(parts) => parts.iter().any(|p| p.part_gen == part_gen && p.dv_gen == dv_gen),
        None => false,
    })
}
/* ---- FSM Shrink & Release Guard PG hooks ---- */
pub(crate) use crate::f2::storage::granule::part::write_abi::externs::sift_r3_gpw_is_testing as sift_r3_fsm_testing_assert_enabled;
#[inline]
pub(crate) fn sift_r3_fsm_note_tail_deferred() {
    let db = cf2_env_flags().n1;
    crate::host::sift_maint_note_tail_deferred(db);
}
pub(crate) use crate::host::sift_maint_step_note_cut as sift_r3_fsm_maint_step_note_cut;
#[inline]
pub(crate) fn sift_r3_fsm_gate_tail_shrink_try() -> Result<(), sift_host::SiftError> {
    let mut a = Cf2Gate { n0: 0 };
    unsafe { a.try_call() }
}
fn unpublished_part_blocks(
    rel: &HostRel,
    header_blk: u32,
    part_gen: u64,
    part_id: u32,
) -> Result<Vec<CSiftExtent>, sift_host::SiftError> {
    let scratch = ScratchMcxtGuard::aside(c"sift release part quiet")?;
    // SAFETY: the relation is open, no descriptor is given, and the blocks live in `scratch`.
    unsafe {
        let (_, _, blocks) =
            sift_f2r_pg_walk_open_part_try(rel, scratch.cx.mcxt(), 0, None, header_blk, part_gen, part_id)?;
        Ok(blocks.as_deref().unwrap_or_default().to_vec())
    }
}
/// Gives the blocks of a part back that no manifest names. A sweep finds what an error leaves.
pub(crate) fn release_part_quiet(rel: &HostRel, header_blk: u32, part_gen: u64, part_id: u32) {
    let _held = hold_interrupts();
    match unpublished_part_blocks(rel, header_blk, part_gen, part_id) {
        Ok(mut blocks) => release_unpublished_quiet(rel, &mut blocks),
        Err(_) => note_orphans(rel),
    }
}
fn vacuum_reading(rel: &HostRel) -> Result<bool, sift_host::SiftError> {
    // SAFETY: the relation is open.
    unsafe { crate::host::sift_horizon_vacuum_reading(rel.as_ptr()) }
}
fn try_access_excl(rel: &HostRel) -> Result<bool, sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2TryRelation; p0: rel.as_ptr());
    a.b1 = true;
    // SAFETY: the relation is open.
    unsafe { a.try_call()? };
    Ok(a.b0)
}
/// The `AccessExclusiveLock` of a relation that this backend has open.
#[derive(Debug)]
pub(crate) struct AccessExclusive<'r>(&'r HostRel);
impl Drop for AccessExclusive<'_> {
    fn drop(&mut self) {
        // SAFETY: this value owns the lock.
        unsafe { UnlockRelation(self.0.as_ptr(), ACCESS_EXCLUSIVE_LOCK) };
    }
}
/// Why the end of the file has to stay.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) enum TailBusy {
    Lock,
    Standby,
}
/// Takes the lock to cut the file, in at most `attempts` tries.
pub(crate) fn lock_tail(
    rel: &HostRel,
    foreground: bool,
    mut attempts: c_int,
) -> Result<Result<AccessExclusive<'_>, TailBusy>, sift_host::SiftError> {
    // SAFETY: the relation is open.
    if unsafe { sift_fsm_scanned_here(rel.as_ptr()) } || vacuum_reading(rel)? {
        return Ok(Err(TailBusy::Lock));
    }
    let db = cf2_env_flags().n1;
    let locked = loop {
        if crate::host::sift_maint_standby_blocks_tail() {
            return Ok(Err(TailBusy::Standby));
        }
        if try_access_excl(rel)? {
            break AccessExclusive(rel);
        }
        attempts -= 1;
        if attempts == 0 || crate::host::sift_worker_should_yield(db) {
            return Ok(Err(TailBusy::Lock));
        }
        let mut wait = Cf2WaitTail { b0: foreground };
        // SAFETY: a wait without arguments from outside.
        unsafe { wait.try_call()? };
    };
    Ok(if crate::host::sift_maint_standby_blocks_tail() {
        Err(TailBusy::Standby)
    } else if vacuum_reading(rel)? {
        Err(TailBusy::Lock)
    } else {
        Ok(locked)
    })
}
/// Cuts the file to `nblocks`. `false`: a standby still needs the end.
pub(crate) fn truncate_main(locked: &AccessExclusive<'_>, nblocks: u32) -> Result<bool, sift_host::SiftError> {
    let mut a = pg_leaf!(Cf2InvalidateBlocks; p0: locked.0.as_ptr(), n0: nblocks);
    // SAFETY: the relation is open, and `locked` keeps others out.
    unsafe { a.try_call()? };
    Ok(a.b0)
}
