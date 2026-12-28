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
    part_change_unlock, res_to_status, unit_to_status,
};
use crate::f2::storage::col_delta::srv_scan::cdi_remap_load_inner;
use crate::f2::storage::common::{err_from_buf, scope_alloc};
use crate::f2::storage::compact::runner::vac::maint_api::{
    sift_maint_here_available, sift_maint_step_active,
};
use crate::f2::storage::l0::del::bulk_orch::api::CDelCommitEdit;
use crate::f2::storage::l0::del::pend::CMetaNew;
use crate::f2::storage::l0::del::pg::{
    MAX_GENERIC_XLOG_PAGES, SIFT_BUDGET_MAINT_MEM, WALK_MAX, WriteChainPagesInnerArgs,
    WriteNewPagesInnerArgs, meta_new_inner, meta_new_release_inner, pd_hdr, pend_del_append_inner,
    pend_del_can_place_inner, write_chain_pages_inner, write_new_pages_inner,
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
    let mut cbuf = Vec::with_capacity(msg.len() + 1);
    cbuf.extend_from_slice(msg.as_bytes());
    cbuf.push(0);
    let mut r =
        sift_pg_base::req!(WriteDeletes; kind: 9, relation: (cbuf.as_ptr().cast_mut()).cast());
    unsafe { r.pending_result() }
}
unsafe fn pd_xlog_redo_inner(r_ptr: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let mut info = sift_pg_base::req!(DeleteMetadata; kind: 4, relation: r_ptr.cast());
        {
            info.inspect(8)
        };
        let data = info.state.cast::<u8>();
        let len = info.oid as usize;
        if len < size_of::<CXlPdAppend>() {
            return pd_xlog_damage(&format!("sift pend_del append record of {len} bytes"));
        }
        let recs = data.cast::<CXlPdAppend>();
        let first_is_new = { (*recs).is_new };
        let npages = if first_is_new > 1 { first_is_new } else { 1 } as usize;
        if npages > MAX_GENERIC_XLOG_PAGES {
            return pd_xlog_damage(&format!("sift pend_del append batch of {npages} pages"));
        }
        let hdr_bytes = npages * size_of::<CXlPdAppend>();
        if len < hdr_bytes {
            return {
                pd_xlog_damage(&format!(
                    "sift pend_del append batch short ({len} < {hdr_bytes})"
                ))
            };
        }
        let mut total_held: usize = 0;
        for i in 0..npages {
            let held = { (*recs.add(i)).held } as usize;
            if held > SIFT_PEND_DEL_CAP {
                return pd_xlog_damage(&format!("sift pend_del append held {held} exceeds cap"));
            }
            total_held += held;
        }
        let legacy = total_held > 0 && len != hdr_bytes;
        let expect_len = if legacy {
            hdr_bytes + total_held * size_of::<CPendDelRec>()
        } else {
            hdr_bytes
        };
        if len != expect_len {
            return {
                pd_xlog_damage(&format!(
                    "sift pend_del append record length {len} mismatches held {total_held}"
                ))
            };
        }
        let mut enc = { data.add(hdr_bytes).cast::<CPendDelRec>() };
        for i in 0..npages {
            let rec = { recs.add(i) };
            let mut br = sift_pg_base::req!(WriteDeletes; kind: 8, mode: i32::from(legacy), oid: i as u32, relation: r_ptr.cast(), snapshot: rec.cast(), page: enc.cast());
            {
                br.pending_result()?
            };
            enc = enc.add((*rec).held as usize);
        }
        Ok(())
    }
}
/* ---- Hook replacements matching `del_ops_ffi/{mod,pend,bulk_orch,slab_flush}` ---- */
pub unsafe fn sift_r3_del_write_new_pages_try(
    rel: *mut HostRel,
    part_id: u32,
    head: *mut u32,
    pages: *mut c_int,
    count_pages: bool,
    flags: u16,
    recs: *const CPendDelRec,
    n: c_int,
    guard: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut h = { *head };
        let res = {
            write_new_pages_inner(WriteNewPagesInnerArgs {
                rel,
                part_id,
                head: &mut h,
                pages,
                count_pages,
                flags,
                recs,
                n,
                guard,
            })
        };
        {
            *head = h
        };
        unit_to_status(res, err)
    }
}
pub fn sift_r3_del_rel_index_invalid(rel: *mut HostRel) -> bool {
    let mut r = sift_pg_base::req!(DeleteMetadata; relation: rel.cast());
    unsafe { r.inspect(1) };
    r.mode != 0
}
pub unsafe fn sift_r3_del_xid_in_progress(xid: u32) -> bool {
    let mut r = sift_pg_base::req!(DeleteMetadata; kind: 1, oid: xid);
    unsafe { r.inspect(1) };
    r.mode != 0
}
pub unsafe fn sift_r3_del_global_vis_removable_fxid(fxid: u64) -> bool {
    let mut r = sift_pg_base::req!(DeleteMetadata; kind: 2, value: fxid);
    unsafe { r.inspect(1) };
    r.mode != 0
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
        let (v, st) = res_to_status(mf_find_entry_inner(rel, part_id, key_lo), err);
        if let Some((found, _ver, ent)) = v {
            ptr::copy_nonoverlapping((&raw const ent).cast::<u8>(), (*out).0.as_mut_ptr(), 192);
            *found_out = found;
        }
        st
    }
}
pub unsafe fn sift_r3_del_manifest_find_key_try(
    rel: *mut HostRel,
    key_lo: *const u8,
    out: *mut CPartitionEntryBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let key = if key_lo.is_null() {
            None
        } else {
            Some({ &*key_lo.cast::<[u8; 40]>() })
        };
        let (v, st) = { res_to_status(find_key_ver_inner(rel, key, false), err) };
        if let Some((_ver, ent)) = v {
            {
                ptr::copy_nonoverlapping((&raw const ent).cast::<u8>(), (*out).0.as_mut_ptr(), 192);
            }
        }
        st
    }
}
pub unsafe fn sift_r3_del_part_tail_read_try(
    rel: *mut HostRel,
    e: *const CPartitionEntryBuf,
    tv: *mut CPartTailViewBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        unit_to_status(
            mf_part_tail_read_res(rel, (*e).0.as_ptr(), (*tv).0.as_mut_ptr()),
            err,
        )
    }
}
pub unsafe fn sift_r3_del_pd_read_page_try(
    rel: *mut HostRel,
    blk: u32,
    part_id: u32,
    out_page: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 1, relation: rel.cast(), snapshot: out_page.cast(), oid: blk, block: part_id);
    unsafe { r.pending(err) }
}
pub fn sift_r3_del_maint_here_available() -> bool {
    sift_maint_here_available()
}
pub unsafe fn sift_r3_del_maint_request_fold_try(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    wake: bool,
    out: &mut bool,
) -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 10);
    r.result_code = i32::from(wake);
    r.relation = rel.cast();
    r.snapshot = key_lo.cast_mut().cast();
    r.value = part_id;
    unsafe { r.pending_result() }?;
    *out = r.mode != 0;
    Ok(())
}
pub unsafe fn sift_r3_del_maint_note_parts_try(
    rel: *mut HostRel,
    e: *const CPartitionEntryBuf,
) -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 11, relation: rel.cast(), snapshot: e.cast_mut().cast());
    unsafe { r.pending_result() }
}
pub unsafe fn sift_r3_del_note_flushes_try(
    rel: *mut HostRel,
    e: *const CPartitionEntryBuf,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 12, relation: rel.cast(), snapshot: e.cast_mut().cast());
    unsafe { r.pending(err) }
}
pub unsafe fn sift_r3_del_grace_visit() {
    let mut r = sift_pg_base::req!(DeleteMetadata; kind: 4);
    unsafe { r.inspect(2) };
}
#[derive(Debug)]
pub struct SiftR3DelPdAppendTryArgs<'a0> {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub recs: *const CPendDelRec,
    pub n: c_int,
    pub waiting: u16,
    pub out_pages: &'a0 mut c_int,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_del_pd_append_try(
    SiftR3DelPdAppendTryArgs {
        rel,
        part_id,
        key_lo,
        recs,
        n,
        waiting,
        out_pages,
        err,
    }: SiftR3DelPdAppendTryArgs<'_>,
) -> SiftStatus {
    let (v, st) = unsafe {
        res_to_status(
            pend_del_append_inner(rel, part_id, key_lo, recs, n, waiting),
            err,
        )
    };
    if let Some(p) = v {
        *out_pages = p;
    }
    st
}
pub unsafe fn sift_r3_del_gate_finish_try() -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 16, mode: 2);
    unsafe { r.delete_result() }
}
pub unsafe fn sift_r3_pend_count_read() {
    let mut r = sift_pg_base::req!(DeleteMetadata; kind: 1);
    unsafe { r.inspect(3) };
}
pub unsafe fn sift_r3_pend_global_vis_removable_xid(xid: u32) -> bool {
    let mut r = sift_pg_base::req!(DeleteMetadata; kind: 3, oid: xid);
    unsafe { r.inspect(1) };
    r.mode != 0
}
pub unsafe fn sift_r3_pend_wal_conflict_try(rel: *mut HostRel, fxid: u64) -> Result<(), SiftError> {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 7, relation: rel.cast(), oid: INVALID_BLOCK_NUMBER, value: fxid);
    unsafe { r.delete_result() }
}
pub unsafe fn sift_r3_pend_clear_prev_try(
    rel: *mut HostRel,
    part_id: u32,
    blk: u32,
) -> Result<(), SiftError> {
    let mut r =
        sift_pg_base::req!(WriteDeletes; kind: 3, relation: rel.cast(), oid: blk, block: part_id);
    unsafe { r.pending_result() }
}
pub unsafe fn sift_r3_pend_meta_new_try(
    rel: *mut HostRel,
    guard: *mut c_void,
    out: *mut CMetaNew,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (v, st) = res_to_status(meta_new_inner(rel, guard), err);
        if let Some(m) = v {
            *out = m;
        }
        st
    }
}
pub unsafe fn sift_r3_pend_meta_release_try(
    rel: *mut HostRel,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { unit_to_status(meta_new_release_inner(rel, blk), err) }
}
pub unsafe fn sift_r3_pend_can_place_try(
    rel: *mut HostRel,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    recs: *const CPendDelRec,
    n: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (v, st) = res_to_status(pend_del_can_place_inner(rel, e, tv, recs, n), err);
        if let Some(ok) = v {
            *out = ok;
        }
        st
    }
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
        let mut eb = SiftErrBuf::default();
        let mut orphan = false;
        while blk != stop && blk != INVALID_BLOCK_NUMBER {
            steps += 1;
            if steps > WALK_MAX {
                orphan = true;
                break;
            }
            let st = {
                sift_r3_del_pd_read_page_try(rel, blk, part_id as u32, page.as_mut_ptr(), &mut eb)
            };
            if st != SiftStatus::Ok {
                orphan = true;
                break;
            }
            let next = { pd_hdr(page.as_ptr()).next_or_prev_blk };
            blks.push(blk);
            blk = next;
        }
        if !blks.is_empty() || orphan {
            let mut r = DeleteMetadata {
                kind: 5,
                mode: if orphan { 0 } else { blks.len() as i32 },
                result_code: i32::from(orphan),
                relation: rel.cast(),
                state: (blks.as_ptr().cast_mut()).cast(),
                ..Default::default()
            };
            {
                r.inspect(4)
            };
        }
    }
}
/* ---- bulk_orch/ffi.rs replacements ---- */
pub(crate) unsafe fn sift_r3_del_mem_begin_try(
    name: *const c_char,
    mem_out: &mut *mut c_void,
    root_cx_out: &mut *mut sift_abi::HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(*mut c_void, *mut sift_abi::HostMemCtx), SiftError> {
            let m = scope_alloc(size_of::<CMemTracker>(), true)?.cast::<CMemTracker>();
            let st = {
                host_result!(sift_rs_r3_mem_init(
                    m,
                    name,
                    sift_r3_mcxt_current(),
                    true,
                    SIFT_BUDGET_MAINT_MEM,
                    1,
                    1
                ))
            };
            if let Err(e) = st {
                {
                    sift_host_free(m)
                };
                return Err(e);
            }
            Ok((m.cast(), { (*m).root_cx }))
        })();
        let (v, st) = { res_to_status(res, err) };
        if let Some((m, cx)) = v {
            *mem_out = m;
            *root_cx_out = cx;
        }
        st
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
pub(crate) fn sift_r3_del_maint_step_active() -> bool {
    sift_maint_step_active()
}
pub(crate) unsafe fn sift_r3_del_guard_new_try(
    rel: *mut HostRel,
    guard_out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<*mut c_void, SiftError> {
            let g = scope_alloc(size_of::<CSiftUncommittedGuard>(), true)?
                .cast::<CSiftUncommittedGuard>();
            sift_uncommitted_guard_init(g, rel);
            Ok(g.cast())
        })();
        let (v, st) = res_to_status(res, err);
        if let Some(g) = v {
            *guard_out = g;
        }
        st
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        if acquire {
            unit_to_status(part_change_lock_res(rel, part_id), err)
        } else {
            part_change_unlock(rel, part_id);
            SiftStatus::Ok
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
pub(crate) struct SiftR3DelLfSnapshotTryArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) key_lo: *const u8,
    pub(crate) entry_out: *mut CSiftPartitionEntry,
    pub(crate) tv_out: &'a0 mut CPartTailViewBuf,
    pub(crate) ver_out: &'a1 mut u64,
    pub(crate) cd_appends_out: &'a2 mut u64,
    pub(crate) ok_out: &'a3 mut bool,
    pub(crate) err: &'a4 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_del_lf_snapshot_try(
    SiftR3DelLfSnapshotTryArgs {
        rel,
        part_id,
        key_lo,
        entry_out,
        tv_out,
        ver_out,
        cd_appends_out,
        ok_out,
        err,
    }: SiftR3DelLfSnapshotTryArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        let res = (|| -> Result<(), SiftError> {
            let mut read = core::mem::zeroed::<CSiftStructRead>();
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
            ptr::copy_nonoverlapping((&raw const ent).cast::<u8>(), entry_out.cast::<u8>(), 192);
            if !found {
                return Ok(());
            }
            let tv_ref = &mut *(*tv_out)
                .0
                .as_mut_ptr()
                .cast::<crate::f2::manifest::common::CSiftPartTailView>();
            let ok = part_tail_read_chain_at_inner(&read, &mut ent, ver, u64::MAX, tv_ref)?;
            ptr::copy_nonoverlapping((&raw const ent).cast::<u8>(), entry_out.cast::<u8>(), 192);
            *ok_out = ok;
            Ok(())
        })();
        unit_to_status(res, err)
    }
}
pub(crate) unsafe fn sift_r3_del_cdi_remap_load_try(
    rel: *mut HostRel,
    e: &CSiftPartitionEntry,
    tv: *const CPartTailViewBuf,
    ver: u64,
    out: &mut *mut CSiftCdRemapMap,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = cdi_remap_load_inner(rel, e, tv.cast::<CSiftPartTailView>(), ver);
        let (v, st) = res_to_status(res, err);
        if let Some(rm) = v {
            *out = rm;
        }
        st
    }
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
    let mut r = sift_pg_base::req!(DeleteMetadata; kind: 6, relation: rel.cast());
    unsafe { r.inspect(1) };
    let is_idx = r.mode != 0;
    *is_idx_out = is_idx;
    if is_idx {
        let mut ar =
            sift_pg_base::req!(DeleteMetadata; kind: 4, relation: rel.cast(), value: part_id);
        unsafe { ar.inspect(4) };
        *appends_out = ar.value;
    } else {
        *appends_out = 0;
    }
}
pub(crate) fn sift_r3_del_gate_try(which: c_int, err: &mut SiftErrBuf) -> SiftStatus {
    let mut r = WriteDeletes {
        kind: 16,
        mode: if which == 0 { 0 } else { 1 },
        ..Default::default()
    };
    unsafe { r.delete(err) }
}
pub(crate) unsafe fn sift_r3_del_derived_req_try(
    rel: *mut HostRel,
    is_compressed: bool,
    marks: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut r = sift_pg_base::req!(WriteDeletes; kind: 15, mode: i32::from(is_compressed), result_code: marks, relation: rel.cast());
    unsafe { r.delete(err) }
}
pub(crate) unsafe fn sift_r3_del_pend_settle_try(
    rel: *mut HostRel,
    part_id: u64,
    settled: u32,
    recs: *const CPendDelRec,
    n: c_int,
    out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe {
        res_to_status(
            write_chain_pages_inner(WriteChainPagesInnerArgs {
                rel,
                part_id,
                entry: ptr::null(),
                tv: ptr::null(),
                key_lo: ptr::null(),
                head: settled,
                pages: ptr::null_mut(),
                count_pages: false,
                flags: SIFT_PEND_DEL_SETTLED,
                recs,
                n,
                commit: false,
            }),
            err,
        )
    };
    if let Some(blk) = v {
        *out = blk;
    }
    st
}
pub(crate) struct SiftR3DelPendChainTryArgs<'a0, 'a1> {
    pub(crate) out: &'a0 mut u32,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
impl<'a0, 'a1> SiftR3DelPendChainTryArgs<'a0, 'a1> {
    #[inline(always)]
    pub(crate) fn new(out: &'a0 mut u32, err: &'a1 mut SiftErrBuf) -> Self {
        Self { out, err }
    }
}

pub(crate) unsafe fn sift_r3_del_pend_chain_try(
    rel: *mut HostRel,
    part_id: u64,
    below: u32,
    recs: *const CPendDelRec,
    n: c_int,
    waiting: u16,
    SiftR3DelPendChainTryArgs { out, err }: SiftR3DelPendChainTryArgs<'_, '_>,
) -> SiftStatus {
    let mut pages: c_int = 0;
    let (v, st) = unsafe {
        res_to_status(
            write_chain_pages_inner(WriteChainPagesInnerArgs {
                rel,
                part_id,
                entry: ptr::null(),
                tv: ptr::null(),
                key_lo: ptr::null(),
                head: below,
                pages: &mut pages,
                count_pages: true,
                flags: waiting,
                recs,
                n,
                commit: false,
            }),
            err,
        )
    };
    if let Some(blk) = v {
        *out = blk;
    }
    st
}
pub(crate) struct SiftR3DelPendReleaseTrimmedTryArgs<'a0> {
    pub(crate) rel: *mut HostRel,
    pub(crate) part_id: u64,
    pub(crate) key_lo: *const u8,
    pub(crate) settled: u32,
    pub(crate) pages: *const u32,
    pub(crate) n: c_int,
    pub(crate) quiet: bool,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_r3_del_pend_release_trimmed_try(
    SiftR3DelPendReleaseTrimmedTryArgs {
        rel,
        part_id,
        key_lo,
        settled,
        pages,
        n,
        quiet,
        err,
    }: SiftR3DelPendReleaseTrimmedTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        if settled == INVALID_BLOCK_NUMBER || n <= 0 {
            return SiftStatus::Ok;
        }
        let mut exts = Vec::with_capacity(n as usize);
        for i in 0..n as usize {
            exts.push(crate::f2::manifest::common::CSiftExtent {
                start: *pages.add(i),
                nblocks: 1,
            });
        }
        let mut edit = CSiftManifestEdit::default();
        edit.part_id = part_id;
        edit.key_lo = key_lo;
        edit.release = exts.as_ptr();
        edit.nrelease = n;
        let res = manifest_commit_inner(rel, &edit).map(|_| ());
        if quiet {
            SiftStatus::Ok
        } else {
            unit_to_status(res, err)
        }
    }
}
pub(crate) unsafe fn sift_r3_del_commit_edit_try(
    rel: *mut HostRel,
    entry: *const CSiftPartitionEntry,
    tv: *const CPartTailViewBuf,
    ed: *const CDelCommitEdit,
    committed_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ed_r = { &*ed };
        let mut committed = false;
        let mut e = CSiftManifestEdit::default();
        e.part_id = ed_r.part_id;
        e.key_lo = ed_r.key_lo;
        e.update_parts = ed_r.update_parts.cast();
        e.nupdate = ed_r.nupdate;
        e.release = ed_r.release;
        e.nrelease = ed_r.nrelease;
        e.set_pend_del = ed_r.set_pend_del;
        e.new_pend_del_blk = ed_r.new_pend_del_blk;
        e.new_pend_del_pages = ed_r.new_pend_del_pages;
        e.new_pend_del_recs = ed_r.new_pend_del_recs;
        e.committed = &mut committed;
        let res = if e.nupdate > 0 || e.nrelease > 0 {
            manifest_commit_inner(rel, &e).map(|_| ())
        } else if e.set_pend_del {
            part_tail_commit_heads_inner(rel, entry.cast(), tv.cast(), &e)
        } else {
            Ok(())
        };
        let is_committed = res.is_ok() || { ptr::read_volatile(&committed) };
        *committed_out = is_committed;
        let _ = err_from_buf;
        unit_to_status(res, err)
    }
}
