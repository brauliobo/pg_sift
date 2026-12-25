//! Host hook wrappers and `sift_pd_xlog_redo` export for `del_ops_ffi`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{BLCKSZ, INVALID_BLOCK_NUMBER};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::c_host::sift_host_free;
use crate::f2_fsm_manifest_ffi::mf_io::{CSiftManifestEdit, CSiftStructRead};
use crate::f2_fsm_manifest_ffi::mf_rt_aux::part_tail_commit_heads_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_read::{
    find_key_ver_inner, struct_read_end_inner, struct_read_push_inner,
};
use crate::f2_fsm_manifest_ffi::mf_rt_tail::part_tail_read_chain_at_inner;
use crate::f2_fsm_manifest_ffi::mf_rt_write::manifest_commit_inner;
use crate::f2_storage::col_delta::srv_scan::cdi_remap_load_inner;
use crate::f2d_storage_ffi::abi::CPendDelRec;
use crate::f2d_storage_ffi::abi_structs::{CSiftPartTailView, CSiftPartitionEntry};
use crate::f2d_storage_ffi::compact_core_ffi::vac_maint_api::{
    sift_maint_here_available, sift_maint_step_active,
};
use crate::guard::host_try;
use crate::r3_core_ffi::memtrack::{CMemTracker, sift_mem_end, sift_mem_used, sift_rs_r3_mem_init};
use crate::r3_f2_fm_ffi::col_delta_idx::CSiftCdRemapMap;
use crate::r3_f2_fm_ffi::col_delta_idx::remap::sift_cd_remap_free;
use crate::r3_f2_fm_ffi::fsm_release_guard::{
    CSiftUncommittedGuard, sift_uncommitted_guard_finish, sift_uncommitted_guard_init,
};
use crate::r3_f2_gp_ffi::del_ops_ffi::bulk_orch::ffi::CDelCommitEdit;
use crate::r3_f2_gp_ffi::del_ops_ffi::pend::CMetaNew;
use crate::r3_f2_gp_ffi::del_ops_ffi::pg_leaf::{
    MAX_GENERIC_XLOG_PAGES, SIFT_BUDGET_MAINT_MEM, WALK_MAX, meta_new_inner,
    meta_new_release_inner, pd_hdr, pend_del_append_inner, pend_del_can_place_inner,
    write_chain_pages_inner, write_new_pages_inner,
};
use crate::r3_f2_gp_ffi::del_ops_ffi::{
    CPartTailViewBuf, CPartitionEntryBuf, CXlPdAppend, SIFT_PEND_DEL_CAP, SIFT_PEND_DEL_SETTLED,
};
use crate::r3_f2_gp_ffi::du_pg::{
    SiftF2DuReq, du_fast, du_op, du_op_res, mf_find_entry_inner, mf_part_tail_read_res,
    part_change_lock_res, part_change_unlock, res_to_status, unit_to_status,
};
use crate::r3_f2_gp_ffi::granule_abi::sift_r3_mcxt_current;
use crate::r3_f2_gp_ffi::l0_ffi::sift_r3_l0_lock_range;
use crate::r3_f2_gp_ffi::{err_from_buf, scope_alloc};

/* ---- Direct C-ABI export replacing `sift_pd_xlog_redo` ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pd_xlog_redo(r_ptr: *mut c_void) {
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(ptr::null_mut(), |eb| {
            let res = pd_xlog_redo_inner(r_ptr);
            unit_to_status(res, eb)
        });
    }
}

unsafe fn pd_xlog_damage(msg: &str) -> Result<(), SiftError> {
    let mut cbuf = Vec::with_capacity(msg.len() + 1);
    cbuf.extend_from_slice(msg.as_bytes());
    cbuf.push(0);
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 9;
    r.p[0] = cbuf.as_ptr().cast_mut().cast();
    unsafe { du_op_res(2, &mut r) }
}

unsafe fn pd_xlog_redo_inner(r_ptr: *mut c_void) -> Result<(), SiftError> {
    let mut info = SiftF2DuReq::default();
    info.i32s[0] = 4;
    info.p[0] = r_ptr;
    unsafe { du_fast(8, &mut info) };
    let data = info.p[1].cast::<u8>();
    let len = info.u32s[0] as usize;
    if len < size_of::<CXlPdAppend>() {
        return unsafe { pd_xlog_damage(&format!("sift pend_del append record of {len} bytes")) };
    }
    let recs = data.cast::<CXlPdAppend>();
    let first_is_new = unsafe { (*recs).is_new };
    let npages = if first_is_new > 1 { first_is_new } else { 1 } as usize;
    if npages > MAX_GENERIC_XLOG_PAGES {
        return unsafe { pd_xlog_damage(&format!("sift pend_del append batch of {npages} pages")) };
    }
    let hdr_bytes = npages * size_of::<CXlPdAppend>();
    if len < hdr_bytes {
        return unsafe {
            pd_xlog_damage(&format!(
                "sift pend_del append batch short ({len} < {hdr_bytes})"
            ))
        };
    }
    let mut total_held: usize = 0;
    for i in 0..npages {
        let held = unsafe { (*recs.add(i)).held } as usize;
        if held > SIFT_PEND_DEL_CAP {
            return unsafe {
                pd_xlog_damage(&format!("sift pend_del append held {held} exceeds cap"))
            };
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
        return unsafe {
            pd_xlog_damage(&format!(
                "sift pend_del append record length {len} mismatches held {total_held}"
            ))
        };
    }
    let mut enc = unsafe { data.add(hdr_bytes).cast::<CPendDelRec>() };
    for i in 0..npages {
        let rec = unsafe { recs.add(i) };
        let mut br = SiftF2DuReq::default();
        br.i32s[0] = 8;
        br.i32s[1] = i32::from(legacy);
        br.u32s[0] = i as u32;
        br.p[0] = r_ptr;
        br.p[1] = rec.cast();
        br.p[2] = enc.cast();
        unsafe { du_op_res(2, &mut br)? };
        enc = unsafe { enc.add((*rec).held as usize) };
    }
    Ok(())
}

/* ---- Hook replacements matching `del_ops_ffi/{mod,pend,bulk_orch,slab_flush}` ---- */

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_del_write_new_pages_try(
    rel: *mut c_void,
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
    let mut h = unsafe { *head };
    let res = unsafe {
        write_new_pages_inner(
            rel,
            part_id,
            &mut h,
            pages,
            count_pages,
            flags,
            recs,
            n,
            guard,
        )
    };
    unsafe { *head = h };
    unsafe { unit_to_status(res, err) }
}

pub unsafe fn sift_r3_del_rel_index_invalid(rel: *mut c_void) -> bool {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 0;
    r.p[0] = rel;
    unsafe { du_fast(1, &mut r) };
    r.i32s[1] != 0
}

pub unsafe fn sift_r3_del_xid_in_progress(xid: u32) -> bool {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 1;
    r.u32s[0] = xid;
    unsafe { du_fast(1, &mut r) };
    r.i32s[1] != 0
}

pub unsafe fn sift_r3_del_global_vis_removable_fxid(fxid: u64) -> bool {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 2;
    r.u64s[0] = fxid;
    unsafe { du_fast(1, &mut r) };
    r.i32s[1] != 0
}

pub unsafe fn sift_r3_del_manifest_find_entry_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    out: *mut CPartitionEntryBuf,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(mf_find_entry_inner(rel, part_id, key_lo), err) };
    if let Some((found, _ver, ent)) = v {
        unsafe {
            ptr::copy_nonoverlapping((&raw const ent).cast::<u8>(), (*out).0.as_mut_ptr(), 192);
            *found_out = found;
        }
    }
    st
}

pub unsafe fn sift_r3_del_manifest_find_key_try(
    rel: *mut c_void,
    key_lo: *const u8,
    out: *mut CPartitionEntryBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let key = if key_lo.is_null() {
        None
    } else {
        Some(unsafe { &*key_lo.cast::<[u8; 40]>() })
    };
    let (v, st) = unsafe { res_to_status(find_key_ver_inner(rel, key, false), err) };
    if let Some((_ver, ent)) = v {
        unsafe {
            ptr::copy_nonoverlapping((&raw const ent).cast::<u8>(), (*out).0.as_mut_ptr(), 192);
        }
    }
    st
}

pub unsafe fn sift_r3_del_part_tail_read_try(
    rel: *mut c_void,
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
    rel: *mut c_void,
    blk: u32,
    part_id: u32,
    out_page: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 1;
    r.p[0] = rel;
    r.p[1] = out_page.cast();
    r.u32s[0] = blk;
    r.u32s[1] = part_id;
    unsafe { du_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_del_maint_here_available() -> bool {
    unsafe { sift_maint_here_available() }
}

pub unsafe fn sift_r3_del_maint_request_fold_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    wake: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 10;
    r.i32s[2] = i32::from(wake);
    r.p[0] = rel;
    r.p[1] = key_lo.cast_mut().cast();
    r.u64s[0] = part_id;
    let st = unsafe { du_op(2, &mut r, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = r.i32s[1] != 0 };
    }
    st
}

pub unsafe fn sift_r3_del_maint_note_parts_try(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 11;
    r.p[0] = rel;
    r.p[1] = e.cast_mut().cast();
    unsafe { du_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_del_note_flushes_try(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 12;
    r.p[0] = rel;
    r.p[1] = e.cast_mut().cast();
    unsafe { du_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_del_grace_visit() {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 4;
    unsafe { du_fast(2, &mut r) };
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_r3_del_pd_append_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    recs: *const CPendDelRec,
    n: c_int,
    waiting: u16,
    out_pages: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe {
        res_to_status(
            pend_del_append_inner(rel, part_id, key_lo, recs, n, waiting),
            err,
        )
    };
    if let Some(p) = v {
        unsafe { *out_pages = p };
    }
    st
}

pub unsafe fn sift_r3_del_gate_finish_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 16;
    r.i32s[1] = 2;
    unsafe { du_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_pend_count_read() {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 1;
    unsafe { du_fast(3, &mut r) };
}

pub unsafe fn sift_r3_pend_global_vis_removable_xid(xid: u32) -> bool {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 3;
    r.u32s[0] = xid;
    unsafe { du_fast(1, &mut r) };
    r.i32s[1] != 0
}

pub unsafe fn sift_r3_pend_wal_conflict_try(
    rel: *mut c_void,
    fxid: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 7;
    r.p[0] = rel;
    r.u32s[0] = INVALID_BLOCK_NUMBER;
    r.u64s[0] = fxid;
    unsafe { du_op(1, &mut r, err) }
}

pub unsafe fn sift_r3_pend_clear_prev_try(
    rel: *mut c_void,
    part_id: u32,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 3;
    r.p[0] = rel;
    r.u32s[0] = blk;
    r.u32s[1] = part_id;
    unsafe { du_op(2, &mut r, err) }
}

pub unsafe fn sift_r3_pend_meta_new_try(
    rel: *mut c_void,
    guard: *mut c_void,
    out: *mut CMetaNew,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(meta_new_inner(rel, guard), err) };
    if let Some(m) = v {
        unsafe { *out = m };
    }
    st
}

pub unsafe fn sift_r3_pend_meta_release_try(
    rel: *mut c_void,
    blk: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { unit_to_status(meta_new_release_inner(rel, blk), err) }
}

pub unsafe fn sift_r3_pend_can_place_try(
    rel: *mut c_void,
    e: *const CPartitionEntryBuf,
    tv: *const CPartTailViewBuf,
    recs: *const CPendDelRec,
    n: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe { res_to_status(pend_del_can_place_inner(rel, e, tv, recs, n), err) };
    if let Some(ok) = v {
        unsafe { *out = ok };
    }
    st
}

pub unsafe fn sift_r3_pend_release_until_quiet(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    stop: u32,
) {
    let mut blks: Vec<u32> = Vec::new();
    let mut blk = head;
    let mut steps: u32 = 0;
    let mut page = [0u8; BLCKSZ];
    let mut eb = SiftErrBuf::zeroed();
    let mut orphan = false;
    while blk != stop && blk != INVALID_BLOCK_NUMBER {
        steps += 1;
        if steps > WALK_MAX {
            orphan = true;
            break;
        }
        let st = unsafe {
            sift_r3_del_pd_read_page_try(rel, blk, part_id as u32, page.as_mut_ptr(), &mut eb)
        };
        if st != SiftStatus::Ok {
            orphan = true;
            break;
        }
        let next = unsafe { pd_hdr(page.as_ptr()).next_or_prev_blk };
        blks.push(blk);
        blk = next;
    }
    if !blks.is_empty() || orphan {
        let mut r = SiftF2DuReq::default();
        r.i32s[0] = 5;
        r.i32s[1] = if orphan { 0 } else { blks.len() as i32 };
        r.i32s[2] = i32::from(orphan);
        r.p[0] = rel;
        r.p[1] = blks.as_ptr().cast_mut().cast();
        unsafe { du_fast(4, &mut r) };
    }
}

/* ---- bulk_orch/ffi.rs replacements ---- */

pub(crate) unsafe fn sift_r3_del_mem_begin_try(
    name: *const c_char,
    mem_out: *mut *mut c_void,
    root_cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(*mut c_void, *mut c_void), SiftError> {
        let m = scope_alloc(size_of::<CMemTracker>(), true)?.cast::<CMemTracker>();
        let st = host_try(|eb| unsafe {
            sift_rs_r3_mem_init(
                m,
                name,
                sift_r3_mcxt_current(),
                true,
                SIFT_BUDGET_MAINT_MEM,
                1,
                1,
                eb,
            )
        });
        if let Err(e) = st {
            unsafe { sift_host_free(m.cast()) };
            return Err(e);
        }
        Ok((m.cast(), unsafe { (*m).root_cx }))
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some((m, cx)) = v {
        unsafe {
            *mem_out = m;
            *root_cx_out = cx;
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_del_mem_used(mem: *mut c_void) {
    unsafe {
        let _ = sift_mem_used(mem.cast());
    }
}

pub(crate) unsafe fn sift_r3_del_mem_end(mem: *mut c_void) {
    unsafe {
        sift_mem_end(mem.cast());
        sift_host_free(mem);
    }
}

pub(crate) unsafe fn sift_r3_del_maint_step_active() -> bool {
    unsafe { sift_maint_step_active() }
}

pub(crate) unsafe fn sift_r3_del_guard_new_try(
    rel: *mut c_void,
    guard_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<*mut c_void, SiftError> {
        let g =
            scope_alloc(size_of::<CSiftUncommittedGuard>(), true)?.cast::<CSiftUncommittedGuard>();
        unsafe { sift_uncommitted_guard_init(g, rel) };
        Ok(g.cast())
    })();
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(g) = v {
        unsafe { *guard_out = g };
    }
    st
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
    rel: *mut c_void,
    part_id: u64,
    acquire: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if acquire {
        unsafe { unit_to_status(part_change_lock_res(rel, part_id), err) }
    } else {
        unsafe { part_change_unlock(rel, part_id) };
        SiftStatus::Ok
    }
}

pub(crate) unsafe fn sift_r3_del_l0_lock_range_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    key_hi: *const u8,
    entry_out: *mut CSiftPartitionEntry,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_r3_l0_lock_range(rel, part_id, key_lo, key_hi, entry_out.cast(), ok_out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_del_lf_snapshot_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    entry_out: *mut CSiftPartitionEntry,
    tv_out: *mut CPartTailViewBuf,
    ver_out: *mut u64,
    cd_appends_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *ok_out = false };
    let res = (|| -> Result<(), SiftError> {
        let mut read = unsafe { core::mem::zeroed::<CSiftStructRead>() };
        struct_read_push_inner(rel, &mut read, false)?;
        struct EndGuard(*mut CSiftStructRead);
        impl Drop for EndGuard {
            fn drop(&mut self) {
                let _ = struct_read_end_inner(unsafe { &mut *self.0 });
            }
        }
        let _eg = EndGuard(&mut read);
        let mut is_idx = false;
        let mut appends: u64 = 0;
        unsafe { sift_r3_del_rel_is_index_appends(rel, part_id, &mut is_idx, &mut appends) };
        unsafe { *cd_appends_out = appends };
        let (found, ver, mut ent) = unsafe { mf_find_entry_inner(rel, part_id, key_lo)? };
        unsafe {
            *ver_out = ver;
            ptr::copy_nonoverlapping((&raw const ent).cast::<u8>(), entry_out.cast::<u8>(), 192);
        }
        if !found {
            return Ok(());
        }
        let tv_ref = unsafe {
            &mut *(*tv_out)
                .0
                .as_mut_ptr()
                .cast::<crate::f2_fsm_manifest_ffi::CSiftPartTailView>()
        };
        let ok = part_tail_read_chain_at_inner(&read, &mut ent, ver, u64::MAX, tv_ref)?;
        unsafe {
            ptr::copy_nonoverlapping((&raw const ent).cast::<u8>(), entry_out.cast::<u8>(), 192);
            *ok_out = ok;
        }
        Ok(())
    })();
    unsafe { unit_to_status(res, err) }
}

pub(crate) unsafe fn sift_r3_del_cdi_remap_load_try(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    tv: *const CPartTailViewBuf,
    ver: u64,
    out: *mut *mut CSiftCdRemapMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = unsafe { cdi_remap_load_inner(rel, e, tv.cast::<CSiftPartTailView>(), ver) };
    let (v, st) = unsafe { res_to_status(res, err) };
    if let Some(rm) = v {
        unsafe { *out = rm };
    }
    st
}

pub(crate) unsafe fn sift_r3_del_cdi_remap_free(rm: *mut CSiftCdRemapMap) {
    unsafe { sift_cd_remap_free(rm) };
}

pub(crate) unsafe fn sift_r3_del_rel_is_index_appends(
    rel: *mut c_void,
    part_id: u64,
    is_idx_out: *mut bool,
    appends_out: *mut u64,
) {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 6;
    r.p[0] = rel;
    unsafe { du_fast(1, &mut r) };
    let is_idx = r.i32s[1] != 0;
    unsafe { *is_idx_out = is_idx };
    if is_idx {
        let mut ar = SiftF2DuReq::default();
        ar.i32s[0] = 4;
        ar.p[0] = rel;
        ar.u64s[0] = part_id;
        unsafe { du_fast(4, &mut ar) };
        unsafe { *appends_out = ar.u64s[0] };
    } else {
        unsafe { *appends_out = 0 };
    }
}

pub(crate) unsafe fn sift_r3_del_gate_try(which: c_int, err: *mut SiftErrBuf) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 16;
    r.i32s[1] = if which == 0 { 0 } else { 1 };
    unsafe { du_op(1, &mut r, err) }
}

pub(crate) unsafe fn sift_r3_del_derived_req_try(
    rel: *mut c_void,
    is_compressed: bool,
    marks: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF2DuReq::default();
    r.i32s[0] = 15;
    r.i32s[1] = i32::from(is_compressed);
    r.i32s[2] = marks;
    r.p[0] = rel;
    unsafe { du_op(1, &mut r, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_del_pend_settle_try(
    rel: *mut c_void,
    part_id: u64,
    settled: u32,
    recs: *const CPendDelRec,
    n: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (v, st) = unsafe {
        res_to_status(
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
            ),
            err,
        )
    };
    if let Some(blk) = v {
        unsafe { *out = blk };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_del_pend_chain_try(
    rel: *mut c_void,
    part_id: u64,
    below: u32,
    recs: *const CPendDelRec,
    n: c_int,
    waiting: u16,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pages: c_int = 0;
    let (v, st) = unsafe {
        res_to_status(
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
            ),
            err,
        )
    };
    if let Some(blk) = v {
        unsafe { *out = blk };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_del_pend_release_trimmed_try(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    settled: u32,
    pages: *const u32,
    n: c_int,
    quiet: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if settled == INVALID_BLOCK_NUMBER || n <= 0 {
        return SiftStatus::Ok;
    }
    let mut exts = Vec::with_capacity(n as usize);
    for i in 0..n as usize {
        exts.push(crate::f2_fsm_manifest_ffi::CSiftExtent {
            start: unsafe { *pages.add(i) },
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
        unsafe { unit_to_status(res, err) }
    }
}

pub(crate) unsafe fn sift_r3_del_commit_edit_try(
    rel: *mut c_void,
    entry: *const CSiftPartitionEntry,
    tv: *const CPartTailViewBuf,
    ed: *const CDelCommitEdit,
    committed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ed_r = unsafe { &*ed };
    let mut committed = false;
    let mut e = CSiftManifestEdit::default();
    e.part_id = ed_r.part_id;
    e.key_lo = ed_r.key_lo;
    e.update_parts = ed_r.update_parts.cast();
    e.nupdate = ed_r.nupdate;
    e.release = ed_r.release.cast();
    e.nrelease = ed_r.nrelease;
    e.set_pend_del = ed_r.set_pend_del;
    e.new_pend_del_blk = ed_r.new_pend_del_blk;
    e.new_pend_del_pages = ed_r.new_pend_del_pages;
    e.new_pend_del_recs = ed_r.new_pend_del_recs;
    e.committed = &mut committed;
    let res = if e.nupdate > 0 || e.nrelease > 0 {
        manifest_commit_inner(rel, &e).map(|_| ())
    } else if e.set_pend_del {
        unsafe { part_tail_commit_heads_inner(rel, entry.cast(), tv.cast(), &e) }
    } else {
        Ok(())
    };
    let is_committed = res.is_ok() || unsafe { ptr::read_volatile(&committed) };
    unsafe { *committed_out = is_committed };
    let _ = err_from_buf;
    unsafe { unit_to_status(res, err) }
}
