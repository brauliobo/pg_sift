use super::pend::pd_hdr;

use crate::f2::manifest::mf::io::{CSiftManifestEdit, CSiftStructRead};
use crate::f2::manifest::mf::rt_parts::part_tail_commit_heads_inner;
use crate::f2::manifest::mf::rt_read::{find_key_ver_inner, struct_read_end_inner, struct_read_push_inner};
use crate::f2::manifest::mf::rt_tail::part_tail_read_chain_at_inner;
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::f2::storage::build::du::{
    DeleteMetadata, WriteDeletes, mf_find_entry_inner, mf_part_tail_read_res, unit_to_status,
};
use crate::f2::storage::col_delta::srv_scan::cdi_remap_load_inner;
use sift_f2_manifest::BoundBytes;

use crate::f2::storage::l0::del::bulk_orch::api::CDelCommitEdit;
use crate::f2::storage::l0::del::pg::{WALK_MAX, write_chain_pages_inner};
use crate::f2::storage::l0::del::{CPartTailViewBuf, CPartitionEntryBuf, SIFT_PEND_DEL_SETTLED};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;
use sift_pg_base::pg::wal::WalRecord;
use sift_pg_sys::pg::XLogReaderState;
pub unsafe extern "C" fn sift_pd_xlog_redo(r: *mut XLogReaderState) {
    // SAFETY: PostgreSQL passes the reader at the record to replay.
    unsafe {
        let record = WalRecord::new(r.cast());
        crate::f2::storage::common::pg_rs_call(ptr::null_mut(), |eb| {
            unit_to_status(crate::f2::storage::l0::del::pend_xlog::pd_redo(record), eb)
        });
    }
}
/* ---- Hook replacements matching `del_ops_ffi/{mod,pend,bulk_orch,slab_flush}` ---- */
pub fn sift_r3_del_rel_index_invalid(rel: &HostRel) -> bool {
    unsafe { DeleteMetadata::run(1, 0, rel.as_ptr()).mode != 0 }
}
pub unsafe fn sift_r3_del_global_vis_removable_fxid(fxid: u64) -> bool {
    let mut r = DeleteMetadata { kind: 2, value: fxid, ..Default::default() };
    unsafe { r.inspect(1) };
    r.mode != 0
}
pub fn del_manifest_find_entry(
    rel: &HostRel,
    part_id: u64,
    key: Option<&BoundBytes>,
) -> Result<(bool, CSiftPartitionEntry), SiftError> {
    let entry = sift_r3_del_manifest_find_key_try(rel, key)?;
    Ok((entry.part_id == part_id, entry))
}
pub fn sift_r3_del_manifest_find_key_try(
    rel: &HostRel,
    key: Option<&BoundBytes>,
) -> Result<CSiftPartitionEntry, SiftError> {
    let (_, entry) = find_key_ver_inner(rel, key, false)?;
    Ok(unsafe { ptr::read(ptr::from_ref(&entry).cast()) })
}
pub unsafe fn sift_r3_del_part_tail_read_try(
    rel: &HostRel,
    e: &CPartitionEntryBuf,
    tv: &mut CPartTailViewBuf,
) -> Result<(), SiftError> {
    unsafe { mf_part_tail_read_res(rel, e.0.as_ptr(), tv.0.as_mut_ptr()) }
}
pub fn sift_r3_del_pd_read_page_try(
    rel: &HostRel,
    blk: u32,
    part_id: u32,
    out_page: &mut sift_pg_core::sys::common::AlignedPage,
) -> Result<(), SiftError> {
    let mut r = WriteDeletes {
        snapshot: out_page.0.as_mut_ptr().cast(),
        oid: blk,
        block: part_id,
        ..WriteDeletes::new(1, 0, rel.as_ptr())
    };
    unsafe { r.pending_result() }
}
pub fn sift_r3_del_maint_request_fold_try(
    rel: &HostRel,
    part_id: u64,
    key_lo: Option<&sift_f2_manifest::bounds::BoundBytes>,
    wake: bool,
) -> Result<bool, SiftError> {
    let mut r = WriteDeletes {
        result_code: i32::from(wake),
        snapshot: key_lo.map_or(ptr::null(), |k| k.as_ptr()).cast_mut().cast(),
        ..WriteDeletes::new(10, 0, rel.as_ptr())
    };
    r.value = part_id;
    unsafe { r.pending_result() }?;
    Ok(r.mode != 0)
}
pub fn sift_r3_del_maint_note_parts_try(
    rel: &HostRel,
    e: &sift_f2_manifest::SiftPartitionEntry,
) -> Result<(), SiftError> {
    let mut r =
        WriteDeletes { snapshot: core::ptr::from_ref(e).cast_mut().cast(), ..WriteDeletes::new(11, 0, rel.as_ptr()) };
    unsafe { r.pending_result() }
}
pub unsafe fn sift_r3_del_note_flushes_try(rel: &HostRel, e: &CSiftPartitionEntry) -> Result<(), sift_host::SiftError> {
    let mut r =
        WriteDeletes { snapshot: core::ptr::from_ref(e).cast_mut().cast(), ..WriteDeletes::new(12, 0, rel.as_ptr()) };
    unsafe { r.pending_result() }
}
pub unsafe fn sift_r3_del_grace_visit() {
    unsafe { DeleteMetadata::run_op(2, 4) };
}

pub unsafe fn sift_r3_del_gate_finish_try() -> Result<(), SiftError> {
    let mut r = WriteDeletes::op(16, 2);
    unsafe { r.delete_result() }
}
pub unsafe fn sift_r3_pend_count_read() {
    unsafe { DeleteMetadata::run_op(3, 1) };
}
pub unsafe fn sift_r3_pend_global_vis_removable_xid(xid: u32) -> bool {
    unsafe { DeleteMetadata::run_oid(1, 3, xid).mode != 0 }
}
pub fn sift_r3_pend_wal_conflict_try(rel: &HostRel, fxid: u64) -> Result<(), SiftError> {
    let mut r = WriteDeletes { oid: INVALID_BLOCK_NUMBER, value: fxid, ..WriteDeletes::new(7, 0, rel.as_ptr()) };
    unsafe { r.delete_result() }
}
pub fn sift_r3_pend_clear_prev_try(rel: &HostRel, part_id: u32, blk: u32) -> Result<(), SiftError> {
    let mut r = WriteDeletes { oid: blk, block: part_id, ..WriteDeletes::new(3, 0, rel.as_ptr()) };
    unsafe { r.pending_result() }
}
pub fn sift_r3_pend_release_until_quiet(rel: &HostRel, part_id: u64, head: u32, stop: u32) {
    unsafe {
        let mut blks: Vec<u32> = Vec::new();
        let mut blk = head;
        let mut steps: u32 = 0;
        let mut page = sift_pg_core::sys::common::AlignedPage::zero();
        let mut orphan = false;
        while blk != stop && blk != INVALID_BLOCK_NUMBER {
            steps += 1;
            if steps > WALK_MAX {
                orphan = true;
                break;
            }
            if sift_r3_del_pd_read_page_try(rel, blk, part_id as u32, &mut page).is_err() {
                orphan = true;
                break;
            }
            let next = pd_hdr(&page.0).next_or_prev_blk;
            blks.push(blk);
            blk = next;
        }
        if !blks.is_empty() || orphan {
            let mut r = DeleteMetadata {
                kind: 5,
                mode: if orphan { 0 } else { blks.len() as i32 },
                result_code: i32::from(orphan),
                relation: rel.as_ptr().cast(),
                state: blks.as_ptr().cast_mut().cast(),
                ..Default::default()
            };

            r.inspect(4);
        }
    }
}

pub(crate) unsafe fn sift_r3_del_lf_snapshot_try(
    rel: &HostRel,
    part_id: u64,
    key_lo: &sift_f2_manifest::BoundBytes,
    entry_out: &mut CSiftPartitionEntry,
    tv_out: &mut CPartTailViewBuf,
    ver_out: &mut u64,
    cd_appends_out: &mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let mut read = <CSiftStructRead as sift_pg_base::zero::FromZeros>::new_zeroed();
        struct_read_push_inner(rel, &mut read, false)?;
        struct EndGuard(*mut CSiftStructRead);
        impl Drop for EndGuard {
            fn drop(&mut self) {
                let _ = struct_read_end_inner(unsafe { &mut *self.0 });
            }
        }
        let _eg = EndGuard(&mut read);
        let (mut is_idx, mut appends) = (false, 0u64);
        sift_r3_del_rel_is_index_appends(rel, part_id, &mut is_idx, &mut appends);
        *cd_appends_out = appends;
        let (found, ver, mut ent) = mf_find_entry_inner(rel, part_id, key_lo.as_ptr())?;
        *ver_out = ver;
        sift_pg_base::guard::copy_opt((&raw const ent).cast::<u8>(), ptr::from_mut(entry_out).cast::<u8>(), 192);
        if !found {
            return Ok(false);
        }
        let tv_ref = &mut *(*tv_out).0.as_mut_ptr().cast::<crate::f2::manifest::common::CSiftPartTailView>();
        let ok = part_tail_read_chain_at_inner(&read, &mut ent, ver, u64::MAX, tv_ref)?;
        sift_pg_base::guard::copy_opt((&raw const ent).cast::<u8>(), ptr::from_mut(entry_out).cast::<u8>(), 192);
        Ok(ok)
    }
}
pub(crate) unsafe fn sift_r3_del_cdi_remap_load_try<'a>(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    tv: &CPartTailViewBuf,
    ver: u64,
) -> Result<Option<crate::manifest::col_delta_idx::remap::ColDeltaRemap<'a>>, SiftError> {
    unsafe {
        cdi_remap_load_inner(
            &*sift_pg_base::pg::xact::current_context(),
            rel,
            e,
            Some(&*ptr::from_ref(tv).cast::<CSiftPartTailView>()),
            ver,
        )
    }
}
pub(crate) fn sift_r3_del_rel_is_index_appends(
    rel: &HostRel,
    part_id: u64,
    is_idx_out: &mut bool,
    appends_out: &mut u64,
) {
    let is_idx = unsafe { DeleteMetadata::run(1, 6, rel.as_ptr()).mode != 0 };
    *is_idx_out = is_idx;
    if is_idx {
        let mut ar = DeleteMetadata { kind: 4, relation: rel.as_ptr().cast(), value: part_id, ..Default::default() };
        unsafe { ar.inspect(4) };
        *appends_out = ar.value;
    } else {
        *appends_out = 0;
    }
}
pub(crate) fn sift_r3_del_gate_try(which: c_int) -> Result<(), sift_host::SiftError> {
    let mut r = WriteDeletes { kind: 16, mode: if which == 0 { 0 } else { 1 }, ..Default::default() };
    unsafe { r.delete_result() }
}
pub(crate) unsafe fn sift_r3_del_derived_req_try(
    rel: &HostRel,
    is_compressed: bool,
    marks: c_int,
) -> Result<(), SiftError> {
    let mut r = WriteDeletes { result_code: marks, ..WriteDeletes::new(15, i32::from(is_compressed), rel.as_ptr()) };
    unsafe { r.delete_result() }
}
pub(crate) fn sift_r3_del_pend_settle_try(
    rel: &HostRel,
    part_id: u64,
    settled: u32,
    recs: &[CPendDelRec],
) -> Result<u32, SiftError> {
    write_chain_pages_inner(rel, part_id, settled, None, SIFT_PEND_DEL_SETTLED, recs, None)
}

pub(crate) fn sift_r3_del_pend_chain_try(
    rel: &HostRel,
    part_id: u64,
    below: u32,
    recs: &[CPendDelRec],
    waiting: u16,
) -> Result<u32, SiftError> {
    write_chain_pages_inner(rel, part_id, below, Some(&mut 0), waiting, recs, None)
}

pub(crate) fn sift_r3_del_pend_release_trimmed_try(
    rel: &HostRel,
    part_id: u64,
    key: Option<&sift_f2_manifest::bounds::BoundBytes>,
    settled: u32,
    pages: &[u32],
    quiet: bool,
) -> Result<(), SiftError> {
    if settled == INVALID_BLOCK_NUMBER || pages.is_empty() {
        return Ok(());
    }
    let exts = crate::manifest::fsm::rt_release::single_blocks(pages);
    let edit = CSiftManifestEdit {
        part_id,
        key_lo: key.map_or(ptr::null(), |k| k.as_ptr()),
        release: exts.as_ptr(),
        nrelease: exts.len() as c_int,
        ..CSiftManifestEdit::default()
    };
    let res = manifest_commit_inner(rel, &edit).map(|_| ());
    if quiet { Ok(()) } else { res }
}
pub(crate) unsafe fn sift_r3_del_commit_edit_try(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    tv: &CPartTailViewBuf,
    ed_r: &CDelCommitEdit,
    committed_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut committed = false;
        let e = CSiftManifestEdit {
            part_id: ed_r.part_id,
            key_lo: ed_r.key_lo,
            update_parts: ed_r.update_parts.cast(),
            nupdate: ed_r.nupdate,
            release: ed_r.release,
            nrelease: ed_r.nrelease,
            set_pend_del: ed_r.set_pend_del,
            new_pend_del_blk: ed_r.new_pend_del_blk,
            new_pend_del_pages: ed_r.new_pend_del_pages,
            new_pend_del_recs: ed_r.new_pend_del_recs,
            committed: &mut committed,
            ..CSiftManifestEdit::default()
        };
        let res = if e.nupdate > 0 || e.nrelease > 0 {
            manifest_commit_inner(rel, &e).map(|_| ())
        } else if e.set_pend_del {
            part_tail_commit_heads_inner(rel, &*ptr::from_ref(entry).cast(), &*ptr::from_ref(tv).cast(), &e)
        } else {
            Ok(())
        };
        *committed_out = res.is_ok() || ptr::read_volatile(&committed);

        res
    }
}
