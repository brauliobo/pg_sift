//! Host bridge and C-caller trampolines for `sift-keystore` (replaces `col_ks.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::flip7_core_root::extent::SiftExtent as CSiftExtent;
use crate::r3_col_ffi::am_host_a::{
    ACCESS_SHARE_LOCK, EXCLUSIVE_LOCK, NO_LOCK, cm_op, cm_rel_info, sift_cpg_mcxt_current,
    sift_cpg_palloc, sift_cpg_pfree, sift_cpg_rel_name, sift_cpg_rel_oid, sift_cpg_table_close,
    sift_cpg_table_open, sift_r3_raise_err_try,
};
use crate::r3_col_ffi::pg_prim::{
    CpgCall, sift_cpg_check_interrupts, sift_cpg_dir_free, sift_cpg_get_attname,
    sift_cpg_unlock_page,
};
use crate::r3_f1_ct_ffi::CSiftSegEntry;
use crate::r3_f1_ct_ffi::ks_rel::{
    CKeystoreNeed, sift_rs_ks_ensure_all, sift_rs_ks_find, sift_rs_ks_finish_drops,
    sift_rs_ks_finish_layout, sift_rs_ks_follow_names, sift_rs_ks_follow_owner,
    sift_rs_ks_note_drop,
};
use crate::r3_f1_ct_ffi::ks_run::{
    CDICT_HEADER_U32S, CDictInfo, CDirSnapView, VRUN_HEAD_SIZE, sift_rs_ks_close,
    sift_rs_ks_find_code, sift_rs_ks_open_epoch, sift_rs_ks_refresh, sift_rs_ks_string,
    sift_rs_ks_word_codes,
};
use crate::r3_f1_ct_ffi::ks_run_write::sift_rs_ks_intern;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

pub(crate) use super::ks_host_b::{
    ks_cat_act, ks_dep_scan, ks_init_store, sift_keystore_close, sift_keystore_ensure_all,
    sift_keystore_find, sift_keystore_find_code, sift_keystore_finish_drops,
    sift_keystore_finish_layout, sift_keystore_follow_names, sift_keystore_follow_owner,
    sift_keystore_intern, sift_keystore_is_store, sift_keystore_need, sift_keystore_note_drop,
    sift_keystore_open, sift_keystore_refresh, sift_keystore_string, sift_keystore_word_codes,
    sift_ks_collect_all_drop_heaps_try, sift_ks_drop_unused_for_heap_try, sift_ks_ensure_one_try,
    sift_ks_find_try, sift_ks_follow_names_try, sift_ks_follow_owner_try,
    sift_ks_init_store_if_exists_try, sift_ks_rel_finish_layout_try, sift_rs_ks_tam_fns,
};

pub(super) const SIFT_KEYSTORE_MERGE_LOCK_BLKNO: u32 = 6;

unsafe extern "C" {
    pub(super) fn sift_cm_ks_q(op: i32, c: *mut CpgCall);
    pub(super) fn sift_cm_ks_op(op: i32, c: *mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus;
}

pub(super) unsafe extern "C" fn vs_noop_6(
    _a: *mut c_void,
    _b: *mut c_void,
    _c: bool,
    _d: bool,
    _e: bool,
    _f: bool,
) {
}
pub(super) unsafe extern "C" fn vs_noop_3(_a: *mut c_void, _b: *mut c_void, _c: *mut c_void) {}
pub(super) unsafe extern "C" fn vs_false_2(_a: *mut c_void, _b: *mut c_void) -> bool {
    false
}
pub(super) unsafe extern "C" fn vs_false_5(
    _a: *mut c_void,
    _b: *mut c_void,
    _c: *mut c_void,
    _d: *mut c_void,
    _e: *mut c_void,
) -> bool {
    false
}
pub(super) unsafe extern "C" fn vs_false_3(
    _a: *mut c_void,
    _b: *mut c_void,
    _c: *mut c_void,
) -> bool {
    false
}
pub(super) unsafe extern "C" fn vs_refuse_5(
    r: *mut c_void,
    _a: *mut c_void,
    _b: u32,
    _c: u32,
    _d: *mut c_void,
) {
    unsafe { vs_refuse_rel(r) };
}
pub(super) unsafe extern "C" fn vs_refuse_6(
    r: *mut c_void,
    _a: *mut c_void,
    _b: u32,
    _c: u32,
    _d: *mut c_void,
    _e: u32,
) {
    unsafe { vs_refuse_rel(r) };
}
pub(super) unsafe extern "C" fn vs_refuse_4(r: *mut c_void, _a: *mut c_void, _b: u32, _c: bool) {
    unsafe { vs_refuse_rel(r) };
}
pub(super) unsafe extern "C" fn vs_refuse_6i(
    r: *mut c_void,
    _a: *mut c_void,
    _b: c_int,
    _c: u32,
    _d: u32,
    _e: *mut c_void,
) {
    unsafe { vs_refuse_rel(r) };
}
pub(super) unsafe extern "C" fn vs_refuse_1(r: *mut c_void) {
    unsafe { vs_refuse_rel(r) };
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe extern "C" fn vs_refuse_ibld(
    t: *mut c_void,
    _i: *mut c_void,
    _ii: *mut c_void,
    _a: bool,
    _b: bool,
    _c: bool,
    _sb: u32,
    _nb: u32,
    _cb: *mut c_void,
    _cs: *mut c_void,
    _sc: *mut c_void,
) -> f64 {
    unsafe { vs_refuse_rel(t) };
    0.0
}

#[inline]
pub(crate) unsafe fn sift_cm_ks_q_pub(op: i32, c: &mut CpgCall) {
    unsafe { sift_cm_ks_q(op, c) };
}

#[inline]
pub(super) unsafe fn ks_q(op: i32, c: &mut CpgCall) {
    unsafe { sift_cm_ks_q(op, c) };
}

#[inline]
pub(crate) unsafe fn sift_cm_ks_op_pub(
    op: i32,
    c: *mut CpgCall,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_cm_ks_op(op, c, err) }
}

#[inline]
pub(super) unsafe fn ks_op(op: i32, c: &mut CpgCall, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_cm_ks_op(op, c, err) }
}

// ---- Host wrappers for ks_view.rs / ks_run.rs / ks_run_write.rs / ks_rel.rs ----

pub(crate) unsafe fn sift_ks_cache_register() {
    let mut c = CpgCall::default();
    unsafe { ks_q(1, &mut c) };
}

pub(crate) unsafe fn sift_ks_cache_resync_commit(mcxt: *mut HostMemCtx) -> bool {
    let mut c = CpgCall::default();
    c.p[0] = mcxt.cast();
    unsafe { ks_q(2, &mut c) };
    c.b[0]
}

pub(crate) unsafe fn sift_ks_visit(which: i32) {
    let mut c = CpgCall::default();
    c.i[0] = which as i64;
    unsafe { ks_q(3, &mut c) };
}

pub(crate) unsafe fn sift_ks_open_rel_try(
    store: u32,
    lock: i32,
    rel_out: *mut *mut c_void,
    view_cx_out: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().u(0, store as u64).i(0, lock as i64);
    let st = unsafe { ks_op(1, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *rel_out = c.p[0];
            *view_cx_out = c.p[1].cast();
        }
    }
    st
}

pub(crate) unsafe fn sift_ks_own_view(
    cx: *mut HostMemCtx,
    ptr_v: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut slot = ptr::null_mut();
    unsafe {
        crate::r3_col_ffi::pg_prim::sift_cpg_mcxt_register_drop(cx, ptr_v, drop_fn, &mut slot, err)
    }
}

pub(crate) unsafe fn sift_ks_close_rel_try(
    rel: *mut c_void,
    view_cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, rel).p(1, view_cx.cast());
    unsafe { ks_op(3, &mut c, err) }
}

pub(crate) unsafe fn sift_ks_rel_info(
    rel: *mut c_void,
    oid_out: *mut u32,
    file_out: *mut u32,
    name_buf: *mut u8,
    name_cap: usize,
) {
    let info = unsafe { cm_rel_info(rel) };
    unsafe {
        *oid_out = sift_cpg_rel_oid(rel);
        *file_out = info.u[3] as u32;
    }
    if name_cap > 0 {
        let nm = unsafe { sift_cpg_rel_name(rel) };
        let len = unsafe { core::ffi::CStr::from_ptr(nm) }
            .to_bytes()
            .len()
            .min(name_cap - 1);
        unsafe {
            ptr::copy_nonoverlapping(nm.cast::<u8>(), name_buf, len);
            *name_buf.add(len) = 0;
        }
    }
}

pub(crate) unsafe fn sift_ks_rel_uninitialized_try(
    rel: *mut c_void,
    out_uninit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = rel;
    let st = unsafe { ks_op(4, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out_uninit = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_ks_finish_layout_try(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_rs_ks_finish_layout(rel, err) }
}

pub(crate) unsafe fn sift_ks_dir_read_try(
    rel: *mut c_void,
    empty: bool,
    out: *mut CDirSnapView,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if empty {
        let mut c = CpgCall::default();
        c.b[0] = true;
        let st = unsafe { ks_op(5, &mut c, err) };
        if st == SiftStatus::Ok {
            unsafe {
                *out = CDirSnapView {
                    snap: c.p[1],
                    segs: c.p[2].cast(),
                    nsegs: c.i[0] as i32,
                    version: c.u[0] as u32,
                };
            }
        }
        return st;
    }
    let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
        (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
    let st = unsafe {
        crate::r3_col_ffi::pg_prim::sift_cpg_dir_read(
            rel, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe {
            *out = CDirSnapView {
                snap,
                segs: segs.cast(),
                nsegs,
                version: ver as u32,
            };
        }
    }
    st
}

pub(crate) unsafe fn sift_ks_dir_free(snap: *mut c_void) {
    if !snap.is_null() {
        unsafe { sift_cpg_dir_free(snap) };
    }
}

pub(crate) unsafe fn sift_ks_seg_extents_try(
    rel: *mut c_void,
    e: *const CSiftSegEntry,
    ext_out: *mut CSiftExtent,
    n_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, rel)
        .p(1, e as *mut c_void)
        .p(2, ext_out.cast());
    let st = unsafe { ks_op(6, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *n_out = c.i[0] as i32 };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_ks_read_run_try(
    rel: *mut c_void,
    entry: *const CSiftSegEntry,
    view_cx: *mut HostMemCtx,
    vhead_out: *mut [u8; VRUN_HEAD_SIZE],
    cdict_hdr_out: *mut [u32; CDICT_HEADER_U32S],
    dict_out: *mut *mut c_void,
    dict_info_out: *mut CDictInfo,
    admitted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, rel)
        .p(1, entry as *mut c_void)
        .p(2, view_cx.cast())
        .p(3, vhead_out.cast())
        .p(4, cdict_hdr_out.cast())
        .p(5, dict_info_out.cast());
    let st = unsafe { ks_op(7, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *dict_out = c.p[0];
            *admitted_out = c.b[0];
        }
    }
    st
}

pub(crate) unsafe fn sift_ks_cdict_info(dict: *const c_void, out: *mut CDictInfo) {
    let mut c = CpgCall::default()
        .p(0, dict as *mut c_void)
        .p(1, out.cast());
    unsafe { ks_q(4, &mut c) };
}

pub(crate) unsafe fn sift_ks_cdict_create_try(
    name: *const c_char,
    cx_out: *mut *mut HostMemCtx,
    dict_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = name as *mut c_void;
    let st = unsafe { ks_op(8, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *cx_out = c.p[1].cast();
            *dict_out = c.p[2];
        }
    }
    st
}

pub(crate) unsafe fn sift_ks_cdict_intern_try(
    dict: *mut c_void,
    s: *const c_char,
    len: u32,
    code_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .p(0, dict)
        .p(1, s as *mut c_void)
        .u(0, len as u64);
    let st = unsafe { ks_op(9, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *code_out = c.u[1] as u32 };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_ks_write_run_try(
    rel: *mut c_void,
    dict: *mut c_void,
    pol: *const c_void,
    vhead_bytes: *const u8,
    bulk: bool,
    lo: u32,
    n: u32,
    old: *const CSiftSegEntry,
    nold: i32,
    format_minor: u8,
    meta_flag: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut out = crate::f2d_storage_ffi::granule_abi::CStringInfoData {
        data: ptr::null_mut(),
        len: 0,
        maxlen: 0,
        cursor: 0,
        pad: 0,
    };
    let st =
        unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_strinfo_init((&raw mut out).cast(), err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut wt = ptr::null_mut();
    let st = unsafe {
        crate::r3_col_ffi::pg_prim::sift_cpg_wt_begin(rel, if bulk { 0 } else { 1 }, &mut wt, err)
    };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_pfree(out.data.cast()) };
        return st;
    }
    let mut gen_id = 1u64;
    if !bulk {
        let st =
            unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_store_new_gen(rel, &mut gen_id, err) };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_pfree(out.data.cast()) };
            return st;
        }
    }
    let mut wc = CpgCall::default()
        .i(0, 0)
        .p(0, wt)
        .p(1, dict)
        .p(2, pol as *mut c_void)
        .p(3, vhead_bytes as *mut c_void)
        .p(4, (&raw mut out).cast())
        .b(0, bulk)
        .u(0, gen_id)
        .u(1, u64::from(n))
        .u(3, u64::from(meta_flag));
    let st = unsafe { ks_op(10, &mut wc, err) };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_pfree(out.data.cast()) };
        return st;
    }
    let header_blk = wc.u[2] as u32;
    let st = unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_wt_finish(wt, err) };
    if st != SiftStatus::Ok {
        unsafe { sift_cpg_pfree(out.data.cast()) };
        return st;
    }
    let mut rel_ext: *mut c_void = ptr::null_mut();
    let mut nrel = 0i32;
    let mut old_gens = [0u64; 4];
    if nold > 0 {
        let sz = (nold as usize) * 33 * core::mem::size_of::<CSiftExtent>();
        let st = unsafe { sift_cpg_palloc(sift_cpg_mcxt_current(), sz, false, &mut rel_ext, err) };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_pfree(out.data.cast()) };
            return st;
        }
        for i in 0..nold as usize {
            old_gens[i] = unsafe { (*old.add(i)).generation };
        }
        let st = unsafe {
            crate::r3_f1_ct_ffi::ks_run_write::sift_rs_ks_collect_old_extents(
                rel,
                old,
                nold,
                rel_ext.cast(),
                &mut nrel,
                err,
            )
        };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_pfree(out.data.cast()) };
            return st;
        }
    }
    let mut cur = true;
    if nold > 0 {
        let mut xid = 0u32;
        let st = unsafe { crate::r3_col_ffi::pg_prim::sift_cpg_cur_xid(&mut xid, err) };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_pfree(out.data.cast()) };
            return st;
        }
        let st = unsafe { sift_ks_lock_extend_try(rel, err) };
        if st != SiftStatus::Ok {
            unsafe { sift_cpg_pfree(out.data.cast()) };
            return st;
        }
        let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
            (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
        let st = unsafe {
            crate::r3_col_ffi::pg_prim::sift_cpg_dir_read(
                rel, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, err,
            )
        };
        if st != SiftStatus::Ok {
            unsafe {
                crate::r3_core_ffi::errctx_extlock::sift_extension_unlock(rel);
                sift_cpg_pfree(out.data.cast());
            }
            return st;
        }
        cur = unsafe {
            crate::r3_f1_ct_ffi::ks_run_write::sift_rs_ks_merge_current_check(
                segs.cast(),
                nsegs,
                old_gens.as_ptr(),
                nold,
            )
        };
        unsafe { sift_cpg_dir_free(snap) };
    }
    let mut pc = CpgCall::default()
        .i(0, 1)
        .p(0, rel)
        .p(1, wt)
        .p(2, rel_ext)
        .p(3, old_gens.as_ptr().cast_mut().cast())
        .b(0, cur)
        .i(1, i64::from(nold))
        .i(2, i64::from(nrel))
        .u(0, gen_id)
        .u(1, u64::from(header_blk))
        .u(2, (u64::from(format_minor) << 32) | u64::from(n))
        .u(3, (u64::from(lo) << 32) | (out.len as u64));
    let st = unsafe { ks_op(10, &mut pc, err) };
    if nold > 0 {
        unsafe { crate::r3_core_ffi::errctx_extlock::sift_extension_unlock(rel) };
    }
    unsafe { sift_cpg_pfree(out.data.cast()) };
    st
}

pub(crate) unsafe fn sift_ks_lock_extend_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = rel;
    unsafe { ks_op(11, &mut c, err) }
}

pub(crate) unsafe fn sift_ks_try_merge_lock_try(
    rel: *mut c_void,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = rel;
    let st = unsafe { ks_op(12, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *got_out = c.b[0] };
    }
    st
}

pub(crate) unsafe fn sift_ks_unlock_merge_lock(rel: *mut c_void) {
    unsafe { sift_cpg_unlock_page(rel, SIFT_KEYSTORE_MERGE_LOCK_BLKNO, EXCLUSIVE_LOCK as c_int) };
}

pub(crate) unsafe fn sift_ks_test_intern_gate_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    unsafe { ks_op(13, &mut c, err) }
}

pub(crate) unsafe fn sift_ks_member_hash_bits() -> i32 {
    let mut c = CpgCall::default();
    unsafe { ks_q(5, &mut c) };
    c.i[0] as i32
}

pub(crate) unsafe fn sift_ks_repalloc_try(
    ptr_v: *mut c_void,
    bytes: usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default().p(0, ptr_v).u(0, bytes as u64);
    let st = unsafe { ks_op(14, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1] };
    }
    st
}

pub(crate) unsafe fn sift_ks_limit_dict_entry(def: i64) -> i64 {
    let mut c = CpgCall::default().i(0, 0).i(1, def);
    unsafe { ks_q(6, &mut c) };
    c.i[2]
}

pub(crate) unsafe fn sift_ks_limit_codes(def: i64) -> i64 {
    let mut c = CpgCall::default().i(0, 1).i(1, def);
    unsafe { ks_q(6, &mut c) };
    c.i[2]
}

pub(crate) unsafe fn sift_ks_drop_page_events() -> i32 {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    unsafe { ks_q(6, &mut c) };
    c.i[2] as i32
}

pub(crate) unsafe fn sift_ks_drop_file_open_try(
    fd_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    let st = unsafe { ks_op(15, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *fd_out = c.i[1] as i32 };
    }
    st
}

pub(crate) unsafe fn sift_ks_drop_file_write_try(
    fd: i32,
    data: *const u64,
    n: usize,
    offset_elems: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 1)
        .i(1, fd as i64)
        .p(0, data as *mut c_void)
        .u(0, n as u64)
        .u(1, offset_elems);
    unsafe { ks_op(15, &mut c, err) }
}

pub(crate) unsafe fn sift_ks_drop_file_read_try(
    fd: i32,
    data: *mut u64,
    n: usize,
    offset_elems: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default()
        .i(0, 2)
        .i(1, fd as i64)
        .p(0, data.cast())
        .u(0, n as u64)
        .u(1, offset_elems);
    unsafe { ks_op(15, &mut c, err) }
}

pub(crate) unsafe fn sift_ks_drop_file_close(fd: i32) {
    let mut c = CpgCall::default();
    c.i[0] = fd as i64;
    unsafe { ks_q(7, &mut c) };
}

pub(crate) unsafe fn sift_ks_check_interrupts_try(err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_cpg_check_interrupts(err) }
}

pub(crate) unsafe fn sift_ks_is_subxact_xid_current(xid: u32) -> bool {
    let mut c = CpgCall::default();
    c.u[0] = xid as u64;
    unsafe { ks_q(8, &mut c) };
    c.b[0]
}

pub(crate) unsafe fn sift_ks_current_subxid() -> u32 {
    let mut c = CpgCall::default();
    unsafe { ks_q(8, &mut c) };
    c.u[1] as u32
}

pub(crate) unsafe fn sift_ks_recovery_in_progress() -> bool {
    let mut c = CpgCall::default();
    unsafe { ks_q(8, &mut c) };
    c.b[1]
}

pub(crate) unsafe fn sift_ks_xact_is_end(event: i32) -> bool {
    let mut c = CpgCall::default();
    c.i[0] = event as i64;
    unsafe { ks_q(9, &mut c) };
    c.b[0]
}

pub(crate) unsafe fn sift_ks_xact_is_pre_end(event: i32) -> bool {
    let mut c = CpgCall::default();
    c.i[0] = event as i64;
    unsafe { ks_q(9, &mut c) };
    c.b[1]
}

pub(crate) unsafe fn sift_ks_register_callbacks() {
    let mut c = CpgCall::default();
    unsafe { ks_q(10, &mut c) };
}

pub(crate) unsafe fn sift_ks_note_drop_xid_try(
    xid_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    let st = unsafe { ks_op(16, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *xid_out = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn sift_ks_finish_drops_begin_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    unsafe { ks_op(16, &mut c, err) }
}

pub(crate) unsafe fn sift_ks_finish_drops_end_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    unsafe { ks_op(16, &mut c, err) }
}
pub(super) unsafe fn vs_refuse_rel(rel: *mut c_void) {
    unsafe {
        pg_rs_call(rel, |eb| {
            let nm = core::ffi::CStr::from_ptr(sift_cpg_rel_name(rel)).to_string_lossy();
            let msg = std::ffi::CString::new(std::format!(
                "\"{nm}\" is a scope key store, managed by sift"
            ))
            .unwrap();
            let hint = c"Create or drop the scope indexes of its table instead.";
            sift_r3_raise_err_try(2, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb)
        });
    }
}
