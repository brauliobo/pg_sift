use crate::c::sift_host_free;
use crate::f2::manifest::col_delta_idx::CSiftCdRemapMap;
use crate::f2::manifest::col_delta_idx::remap::sift_cd_remap_free;
use crate::f2::manifest::fsm::release_guard::{
    CSiftUncommittedGuard, sift_uncommitted_guard_finish, sift_uncommitted_guard_init,
};
use crate::f2::manifest::mf::io::{CSiftManifestEdit, CSiftStructRead};
use crate::f2::manifest::mf::rt_parts::part_tail_commit_heads_inner;
use crate::f2::manifest::mf::rt_read::{
    find_key_ver_inner, struct_read_end_inner, struct_read_push_inner,
};
use crate::f2::manifest::mf::rt_tail::part_tail_read_chain_at_inner;
use crate::f2::manifest::mf::rt_write::manifest_commit_inner;
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::abi::structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::f2::storage::build::du::{
    DeleteMetadata, WriteDeletes, mf_find_entry_inner, mf_part_tail_read_res, part_change_lock_res,
    part_change_unlock, unit_to_status,
};
use crate::f2::storage::col_delta::srv_scan::cdi_remap_load_inner;
use crate::f2::storage::common::{err_from_buf, scope_alloc};
use crate::f2::storage::l0::del::bulk_orch::api::CDelCommitEdit;
use crate::f2::storage::l0::del::pg::{
    MAX_GENERIC_XLOG_PAGES, SIFT_BUDGET_MAINT_MEM, WALK_MAX, pd_hdr, pend_del_append_inner,
    write_chain_pages_inner,
};
use crate::f2::storage::l0::del::{
    CPartTailViewBuf, CPartitionEntryBuf, CXlPdAppend, SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_SETTLED,
};
use crate::f2::storage::l0::ops::sift_r3_l0_lock_range;
use crate::host::{sift_mem_end, sift_mem_used, sift_rs_r3_mem_init};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::handles::XLogReaderState;
use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
use sift_pg_base::host_result;
/* ---- Direct C-ABI export replacing `sift_pd_xlog_redo` ---- */
pub unsafe extern "C" fn sift_pd_xlog_redo(r_ptr: *mut XLogReaderState) {
    unsafe {
        crate::f2::storage::common::pg_rs_call(ptr::null_mut(), |eb| {
            let res = pd_xlog_redo_inner(r_ptr.cast());
            unit_to_status(res, eb)
        });
    }
}
fn pd_xlog_damage(msg: &str) -> Result<(), SiftError> {
    let cbuf = std::ffi::CString::new(msg).unwrap_or_default();
    let mut r = WriteDeletes::new(9, 0, cbuf.as_ptr());
    unsafe { r.pending_result() }
}
unsafe fn pd_xlog_redo_inner(r_ptr: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let info = DeleteMetadata::run(8, 4, r_ptr);
        let data = info.state.cast::<u8>();
        let len = info.oid as usize;
        if len < size_of::<CXlPdAppend>() {
            return pd_xlog_damage(&format!("sift pend_del append record of {len} bytes"));
        }
        let recs_ptr = data.cast::<CXlPdAppend>();
        let first_is_new = recs_ptr.read_unaligned().is_new;
        let npages = if first_is_new > 1 { first_is_new } else { 1 } as usize;
        if npages > MAX_GENERIC_XLOG_PAGES {
            return pd_xlog_damage(&format!("sift pend_del append batch of {npages} pages"));
        }
        let hdr_bytes = npages * size_of::<CXlPdAppend>();
        if len < hdr_bytes {
            return pd_xlog_damage(&format!(
                "sift pend_del append batch short ({len} < {hdr_bytes})"
            ));
        }
        let mut recs = Vec::with_capacity(npages);
        let mut total_held: usize = 0;
        for i in 0..npages {
            let rec = recs_ptr.add(i).read_unaligned();
            let held = rec.held as usize;
            if held > SIFT_PEND_DEL_CAP {
                return pd_xlog_damage(&format!("sift pend_del append held {held} exceeds cap"));
            }
            total_held += held;
            recs.push(rec);
        }
        let legacy = total_held > 0 && len != hdr_bytes;
        let expect_len = if legacy {
            hdr_bytes + total_held * size_of::<CPendDelRec>()
        } else {
            hdr_bytes
        };
        if len != expect_len {
            return pd_xlog_damage(&format!(
                "sift pend_del append record length {len} mismatches held {total_held}"
            ));
        }
        let mut enc_buf: Vec<CPendDelRec> = Vec::new();
        let mut enc_off: usize = 0;
        if legacy && total_held > 0 {
            enc_buf.reserve_exact(total_held);
            let raw_enc = data.add(hdr_bytes).cast::<CPendDelRec>();
            for k in 0..total_held {
                enc_buf.push(raw_enc.add(k).read_unaligned());
            }
        }
        for (i, rec) in recs.iter().enumerate() {
            let page_ptr = if enc_buf.is_empty() {
                ptr::null_mut()
            } else {
                enc_buf.as_mut_ptr().add(enc_off).cast()
            };
            let mut br = WriteDeletes {
                oid: i as u32,
                snapshot: crate::host::input_ptr(core::ptr::from_ref(rec)),
                page: page_ptr,
                ..WriteDeletes::new(8, i32::from(legacy), r_ptr)
            };
            br.pending_result()?;
            enc_off += rec.held as usize;
        }
        Ok(())
    }
}
/* ---- Hook replacements matching `del_ops_ffi/{mod,pend,bulk_orch,slab_flush}` ---- */
pub fn sift_r3_del_rel_index_invalid(rel: *mut HostRel) -> bool {
    unsafe { DeleteMetadata::run(1, 0, rel).mode != 0 }
}
pub unsafe fn sift_r3_del_xid_in_progress(xid: u32) -> bool {
    unsafe { DeleteMetadata::run_oid(1, 1, xid).mode != 0 }
}
pub unsafe fn sift_r3_del_global_vis_removable_fxid(fxid: u64) -> bool {
    let mut r = DeleteMetadata {
        kind: 2,
        value: fxid,
        ..Default::default()
    };
    unsafe { r.inspect(1) };
    r.mode != 0
}
pub unsafe fn del_manifest_find_entry(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    out: *mut CPartitionEntryBuf,
) -> Result<bool, SiftError> {
    unsafe {
        let (found, _ver, ent) = mf_find_entry_inner(rel, part_id, key_lo)?;
        sift_pg_base::guard::copy_opt((&raw const ent).cast::<u8>(), (*out).0.as_mut_ptr(), 192);
        Ok(found)
    }
}
pub unsafe fn sift_r3_del_manifest_find_entry_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    out: *mut CPartitionEntryBuf,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *found_out = del_manifest_find_entry(rel, part_id, key_lo, out)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_r3_del_manifest_find_key_try(
    rel: *mut HostRel,
    key_lo: *const u8,
    out: *mut CPartitionEntryBuf,
) -> Result<(), SiftError> {
    unsafe {
        let key = if key_lo.is_null() {
            None
        } else {
            Some(&*key_lo.cast::<[u8; 40]>())
        };
        let (_ver, ent) = find_key_ver_inner(rel, key, false)?;
        sift_pg_base::guard::copy_opt((&raw const ent).cast::<u8>(), (*out).0.as_mut_ptr(), 192);
        Ok(())
    }
}
pub unsafe fn sift_r3_del_part_tail_read_try(
    rel: *mut HostRel,
    e: *const CPartitionEntryBuf,
    tv: *mut CPartTailViewBuf,
) -> Result<(), SiftError> {
    unsafe { mf_part_tail_read_res(rel, (*e).0.as_ptr(), (*tv).0.as_mut_ptr()) }
}
pub unsafe fn sift_r3_del_pd_read_page_try(
    rel: *mut HostRel,
    blk: u32,
    part_id: u32,
    out_page: *mut u8,
) -> Result<(), SiftError> {
    let mut r = WriteDeletes {
        snapshot: out_page.cast(),
        oid: blk,
        block: part_id,
        ..WriteDeletes::new(1, 0, rel)
    };
    unsafe { r.pending_result() }
}
pub use crate::host::sift_maint_here_available as sift_r3_del_maint_here_available;
pub unsafe fn sift_r3_del_maint_request_fold_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    wake: bool,
    out: &mut bool,
) -> Result<(), SiftError> {
    let mut r = WriteDeletes {
        result_code: i32::from(wake),
        snapshot: crate::host::input_ptr(key_lo),
        ..WriteDeletes::new(10, 0, rel)
    };
    r.value = part_id;
    unsafe { r.pending_result() }?;
    *out = r.mode != 0;
    Ok(())
}
pub unsafe fn sift_r3_del_maint_note_parts_try(
    rel: *mut HostRel,
    e: *const CPartitionEntryBuf,
) -> Result<(), SiftError> {
    let mut r = WriteDeletes {
        snapshot: crate::host::input_ptr(e),
        ..WriteDeletes::new(11, 0, rel)
    };
    unsafe { r.pending_result() }
}
pub unsafe fn sift_r3_del_note_flushes_try(
    rel: *mut HostRel,
    e: *const CPartitionEntryBuf,
) -> Result<(), sift_host::SiftError> {
    let mut r = WriteDeletes {
        snapshot: crate::host::input_ptr(e),
        ..WriteDeletes::new(12, 0, rel)
    };
    unsafe { r.pending_result() }
}
pub unsafe fn sift_r3_del_grace_visit() {
    unsafe { DeleteMetadata::run_op(2, 4) };
}

pub unsafe fn sift_r3_del_pd_append_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    waiting: u16,
) -> Result<c_int, SiftError> {
    unsafe { pend_del_append_inner(rel, part_id, key_lo, recs, n, waiting) }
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
pub unsafe fn sift_r3_pend_wal_conflict_try(rel: *mut HostRel, fxid: u64) -> Result<(), SiftError> {
    let mut r = WriteDeletes {
        oid: INVALID_BLOCK_NUMBER,
        value: fxid,
        ..WriteDeletes::new(7, 0, rel)
    };
    unsafe { r.delete_result() }
}
pub unsafe fn sift_r3_pend_clear_prev_try(
    rel: *mut HostRel,
    part_id: u32,
    blk: u32,
) -> Result<(), SiftError> {
    let mut r = WriteDeletes {
        oid: blk,
        block: part_id,
        ..WriteDeletes::new(3, 0, rel)
    };
    unsafe { r.pending_result() }
}
pub unsafe fn sift_r3_pend_release_until_quiet(
    rel: *mut HostRel,
    part_id: u64,
    head: u32,
    stop: u32,
) {
    unsafe {
        let mut blks: Vec<u32> = Vec::new();
        let mut blk = head;
        let mut steps: u32 = 0;
        let mut page = [0u8; BLCKSZ];
        let mut orphan = false;
        while blk != stop && blk != INVALID_BLOCK_NUMBER {
            steps += 1;
            if steps > WALK_MAX {
                orphan = true;
                break;
            }
            if sift_r3_del_pd_read_page_try(rel, blk, part_id as u32, page.as_mut_ptr()).is_err() {
                orphan = true;
                break;
            }
            let next = pd_hdr(page.as_ptr()).next_or_prev_blk;
            blks.push(blk);
            blk = next;
        }
        if !blks.is_empty() || orphan {
            let mut r = DeleteMetadata {
                kind: 5,
                mode: if orphan { 0 } else { blks.len() as i32 },
                result_code: i32::from(orphan),
                relation: rel.cast(),
                state: crate::host::input_ptr(blks.as_ptr()),
                ..Default::default()
            };

            r.inspect(4);
        }
    }
}
/* ---- bulk_orch/ffi.rs replacements ---- */
pub(crate) unsafe fn sift_r3_del_mem_begin_try(
    name: *const c_char,
) -> Result<(*mut c_void, *mut sift_abi::HostMemCtx), SiftError> {
    unsafe {
        let m = scope_alloc(size_of::<CMemTracker>(), true)?.cast::<CMemTracker>();
        let st = host_result!(sift_rs_r3_mem_init(
            m,
            name,
            sift_r3_mcxt_current(),
            true,
            SIFT_BUDGET_MAINT_MEM,
            1,
            1
        ));
        if let Err(e) = st {
            sift_host_free(m);
            return Err(e);
        }
        Ok((m.cast(), (*m).root_cx))
    }
}
pub(crate) unsafe fn sift_r3_del_mem_used(mem: *mut u8) {
    unsafe {
        let _ = sift_mem_used(mem.cast());
    }
}
pub(crate) unsafe fn sift_r3_del_mem_end(mem: *mut u8) {
    unsafe {
        sift_mem_end(mem.cast());
        sift_host_free(mem);
    }
}
pub(crate) use crate::host::sift_maint_step_active as sift_r3_del_maint_step_active;
pub(crate) unsafe fn sift_r3_del_guard_new_try(
    rel: *mut HostRel,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let g =
            scope_alloc(size_of::<CSiftUncommittedGuard>(), true)?.cast::<CSiftUncommittedGuard>();
        sift_uncommitted_guard_init(g, rel);
        Ok(g.cast())
    }
}
pub(crate) unsafe fn sift_r3_del_guard_finish(guard: *mut c_void, committed: bool) {
    if guard.is_null() {
        return;
    }
    unsafe {
        sift_uncommitted_guard_finish(guard.cast(), committed);
        sift_host_free(guard);
    }
}
pub(crate) unsafe fn sift_r3_del_lock_pair_try(
    rel: *mut HostRel,
    part_id: u64,
    acquire: bool,
) -> Result<(), SiftError> {
    unsafe {
        if acquire {
            part_change_lock_res(rel, part_id)
        } else {
            part_change_unlock(rel, part_id);
            Ok(())
        }
    }
}
pub(crate) unsafe fn sift_r3_del_l0_lock_range_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    entry_out: *mut CSiftPartitionEntry,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_l0_lock_range(rel, part_id, key_lo, key_hi, entry_out.cast(), ok_out) }
}

pub(crate) unsafe fn sift_r3_del_lf_snapshot_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    entry_out: *mut CSiftPartitionEntry,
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
        let (found, ver, mut ent) = mf_find_entry_inner(rel, part_id, key_lo)?;
        *ver_out = ver;
        sift_pg_base::guard::copy_opt((&raw const ent).cast::<u8>(), entry_out.cast::<u8>(), 192);
        if !found {
            return Ok(false);
        }
        let tv_ref = &mut *(*tv_out)
            .0
            .as_mut_ptr()
            .cast::<crate::f2::manifest::common::CSiftPartTailView>();
        let ok = part_tail_read_chain_at_inner(&read, &mut ent, ver, u64::MAX, tv_ref)?;
        sift_pg_base::guard::copy_opt((&raw const ent).cast::<u8>(), entry_out.cast::<u8>(), 192);
        Ok(ok)
    }
}
pub(crate) unsafe fn sift_r3_del_cdi_remap_load_try(
    rel: *mut HostRel,
    e: &CSiftPartitionEntry,
    tv: *const CPartTailViewBuf,
    ver: u64,
) -> Result<*mut CSiftCdRemapMap, SiftError> {
    unsafe { cdi_remap_load_inner(rel, e, tv.cast::<CSiftPartTailView>(), ver) }
}
pub(crate) unsafe fn sift_r3_del_cdi_remap_free(rm: *mut CSiftCdRemapMap) {
    unsafe { sift_cd_remap_free(rm) };
}
pub(crate) unsafe fn sift_r3_del_rel_is_index_appends(
    rel: *mut HostRel,
    part_id: u64,
    is_idx_out: &mut bool,
    appends_out: &mut u64,
) {
    let is_idx = unsafe { DeleteMetadata::run(1, 6, rel).mode != 0 };
    *is_idx_out = is_idx;
    if is_idx {
        let mut ar = DeleteMetadata {
            kind: 4,
            relation: rel.cast(),
            value: part_id,
            ..Default::default()
        };
        unsafe { ar.inspect(4) };
        *appends_out = ar.value;
    } else {
        *appends_out = 0;
    }
}
pub(crate) fn sift_r3_del_gate_try(which: c_int) -> Result<(), sift_host::SiftError> {
    let mut r = WriteDeletes {
        kind: 16,
        mode: if which == 0 { 0 } else { 1 },
        ..Default::default()
    };
    unsafe { r.delete_result() }
}
pub(crate) unsafe fn sift_r3_del_derived_req_try(
    rel: *mut HostRel,
    is_compressed: bool,
    marks: c_int,
) -> Result<(), SiftError> {
    let mut r = WriteDeletes {
        result_code: marks,
        ..WriteDeletes::new(15, i32::from(is_compressed), rel)
    };
    unsafe { r.delete_result() }
}
pub(crate) unsafe fn sift_r3_del_pend_settle_try(
    rel: *mut HostRel,
    part_id: u64,
    settled: u32,
    recs: *const CPendDelRec,
    n: c_int,
) -> Result<u32, SiftError> {
    unsafe {
        write_chain_pages_inner(
            rel,
            part_id,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            settled,
            ptr::null_mut(),
            false,
            SIFT_PEND_DEL_SETTLED,
            recs,
            n,
            false,
        )
    }
}

pub(crate) unsafe fn sift_r3_del_pend_chain_try(
    rel: *mut HostRel,
    part_id: u64,
    below: u32,
    recs: *const CPendDelRec,
    n: c_int,
    waiting: u16,
) -> Result<u32, SiftError> {
    let mut pages: c_int = 0;
    unsafe {
        write_chain_pages_inner(
            rel,
            part_id,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            below,
            &mut pages,
            true,
            waiting,
            recs,
            n,
            false,
        )
    }
}

pub(crate) unsafe fn sift_r3_del_pend_release_trimmed_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    settled: u32,
    pages: *const u32,
    n: c_int,
    quiet: bool,
) -> Result<(), SiftError> {
    unsafe {
        if settled == INVALID_BLOCK_NUMBER || n <= 0 {
            return Ok(());
        }
        let mut exts = Vec::with_capacity(n as usize);
        for i in 0..n as usize {
            exts.push(crate::f2::manifest::common::CSiftExtent {
                start: *pages.add(i),
                nblocks: 1,
            });
        }
        let edit = CSiftManifestEdit {
            part_id,
            key_lo,
            release: exts.as_ptr(),
            nrelease: n,
            ..CSiftManifestEdit::default()
        };
        let res = manifest_commit_inner(rel, &edit).map(|_| ());
        if quiet { Ok(()) } else { res }
    }
}
pub(crate) unsafe fn sift_r3_del_commit_edit_try(
    rel: *mut HostRel,
    entry: *const CSiftPartitionEntry,
    tv: *const CPartTailViewBuf,
    ed: *const CDelCommitEdit,
    committed_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let ed_r = &*ed;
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
            part_tail_commit_heads_inner(rel, entry.cast(), tv.cast(), &e)
        } else {
            Ok(())
        };
        *committed_out = res.is_ok() || ptr::read_volatile(&committed);
        let _ = err_from_buf;
        res
    }
}
