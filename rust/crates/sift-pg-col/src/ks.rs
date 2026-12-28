use crate::am::relation_access::{
    EXCLUSIVE_LOCK, cm_rel_info, sift_cpg_mcxt_current, sift_cpg_palloc, sift_cpg_pfree,
    sift_cpg_rel_name, sift_cpg_rel_oid, sift_r3_raise_err_try,
};
use crate::host::f1::sift_rs_ks_finish_layout;
use crate::host::types::{
    CDICT_HEADER_U32S, CDictInfo, CDirSnapView, CKeystoreNeed, CSiftSegEntry, VRUN_HEAD_SIZE,
};
pub use crate::ks_catalog::{
    ks_dep_scan, sift_keystore_follow_names, sift_ks_collect_all_drop_heaps_try,
    sift_ks_drop_unused_for_heap_try, sift_ks_ensure_one_try, sift_ks_find_try,
    sift_ks_follow_names_try, sift_ks_follow_owner_try, sift_ks_init_store_if_exists_try,
};
use crate::pg_prim::{sift_cpg_check_interrupts, sift_cpg_dir_free, sift_cpg_unlock_page};
use crate::pg_rs_call;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_core::sys::root::extent::SiftExtent as CSiftExtent;
pub(super) const SIFT_KEYSTORE_MERGE_LOCK_BLKNO: u32 = 6;
#[repr(C)]
#[derive(Default)]
pub(crate) struct KsRelation {
    pub owner: u32,
    pub namespace_oid: u32,
    pub am: u32,
    pub kind: u8,
    pub is_store: bool,
    pub found: bool,
}
unsafe extern "C" {
    pub fn sift_ks_cache_register();
    pub fn sift_ks_cache_resync_commit(mcxt: *mut HostMemCtx) -> bool;
    pub fn sift_ks_visit(which: i32);
    pub fn sift_ks_open_rel_try(
        store: u32,
        lock: i32,
        rel_out: *mut *mut HostRel,
        view_cx_out: *mut *mut HostMemCtx,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_close_rel_try(
        rel: *mut HostRel,
        view_cx: *mut HostMemCtx,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_rel_uninitialized_try(
        rel: *mut HostRel,
        uninitialized: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_empty_dir(
        snap: *mut *mut c_void,
        segs: *mut *mut crate::host::types::agg::SiftSegEntry,
        nsegs: *mut i32,
        version: *mut u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_seg_extents_try(
        rel: *mut HostRel,
        e: *const CSiftSegEntry,
        ext_out: *mut CSiftExtent,
        n_out: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_cdict_info(dict: *const c_void, out: *mut CDictInfo);
    pub fn sift_ks_read_run_try(
        rel: *mut HostRel,
        e: *const CSiftSegEntry,
        view_cx: *mut HostMemCtx,
        head: *mut [u8; VRUN_HEAD_SIZE],
        header: *mut [u32; CDICT_HEADER_U32S],
        dict: *mut *mut c_void,
        info: *mut CDictInfo,
        admitted: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_cdict_create_try(
        name: *const c_char,
        cx: *mut *mut HostMemCtx,
        dict: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_cdict_intern_try(
        dict: *mut c_void,
        s: *const c_char,
        len: u32,
        code: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_write_segment(
        wt: *mut c_void,
        dict: *mut c_void,
        pol: *const c_void,
        head: *const u8,
        out: *mut c_void,
        bulk: bool,
        generation: u64,
        n: u32,
        flags: u32,
        blk: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_publish_segment(
        rel: *mut HostRel,
        release: *mut CSiftExtent,
        nrelease: i32,
        old: *const u64,
        nold: i32,
        generation: u64,
        blk: u32,
        format: u8,
        n: u32,
        lo: u32,
        bytes: u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_abort_segment(wt: *mut c_void, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_lock_extend_try(rel: *mut HostRel, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_try_merge_lock_try(
        rel: *mut HostRel,
        got: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_test_intern_gate_try(eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_member_hash_bits() -> i32;
    pub fn sift_ks_repalloc_try(
        ptr_v: *mut c_void,
        bytes: usize,
        out: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_limit_dict_entry(def: i64) -> i64;
    pub fn sift_ks_limit_codes(def: i64) -> i64;
    pub fn sift_ks_drop_page_events() -> i32;
    pub fn sift_ks_drop_file_open_try(fd: *mut i32, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_drop_file_write_try(
        fd: i32,
        data: *const u64,
        n: usize,
        offset_elems: u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_drop_file_read_try(
        fd: i32,
        data: *mut u64,
        n: usize,
        offset_elems: u64,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_drop_file_close(fd: i32);
    #[link_name = "TransactionIdIsCurrentTransactionId"]
    pub fn sift_ks_is_subxact_xid_current(xid: u32) -> bool;
    #[link_name = "GetCurrentSubTransactionId"]
    pub fn sift_ks_current_subxid() -> u32;
    #[link_name = "RecoveryInProgress"]
    pub fn sift_ks_recovery_in_progress() -> bool;
    pub fn sift_ks_top_xid_valid() -> bool;
    pub fn sift_ks_binary_upgrade() -> bool;
    pub fn sift_ks_xact_is_end(event: i32) -> bool;
    pub fn sift_ks_xact_is_pre_end(event: i32) -> bool;
    pub fn sift_ks_register_callbacks();
    pub fn sift_ks_note_drop_xid_try(xid: *mut u32, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_finish_drops_begin_try(eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_finish_drops_end_try(eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_scan_dependencies(
        cid: u32,
        oid: u32,
        rev: bool,
        deptype: u8,
        zsub: bool,
        zrsub: bool,
        arr: *mut *mut u32,
        n: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_drop_relation(oid: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_depend(oid: u32, parent: u32, kind: u8, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_undepend(oid: u32, parent: u32, kind: u8, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_change_owner(oid: u32, owner: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_lock_catalog(oid: u32, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_advance_command(eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_comment(oid: u32, text: *const c_char, eb: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_rel_finish_layout_try(
        rel: *mut HostRel,
        meta_flag: u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_append_need(
        needs: *mut c_void,
        need: *mut c_void,
        out: *mut *mut c_void,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_needs(
        needs: *mut c_void,
        out: *mut *mut CKeystoreNeed,
        len: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_candidate(
        heap: *mut HostRel,
        col: *const c_char,
        pass: i32,
        nsp: u32,
        name: *mut *mut c_char,
        oid: *mut u32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_rename(
        store: u32,
        was: u32,
        nsp: u32,
        name: *const c_char,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_create(
        heap: *mut HostRel,
        col: *const c_char,
        index: *mut HostRel,
        out: *mut u32,
        pending: *mut bool,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_ks_drop_candidates(
        stores: *mut *mut u32,
        n: *mut i32,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[cfg(feature = "testing")]
    pub fn sift_ks_wait_lock(eb: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_ks_relation(
        oid: u32,
        out: *mut KsRelation,
        eb: *mut SiftErrBuf,
    ) -> SiftStatus;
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
    unsafe { vs_refuse_rel(r.cast()) };
}
pub(super) unsafe extern "C" fn vs_refuse_6(
    r: *mut c_void,
    _a: *mut c_void,
    _b: u32,
    _c: u32,
    _d: *mut c_void,
    _e: u32,
) {
    unsafe { vs_refuse_rel(r.cast()) };
}
pub(super) unsafe extern "C" fn vs_refuse_4(r: *mut c_void, _a: *mut c_void, _b: u32, _c: bool) {
    unsafe { vs_refuse_rel(r.cast()) };
}
pub(super) unsafe extern "C" fn vs_refuse_6i(
    r: *mut c_void,
    _a: *mut c_void,
    _b: c_int,
    _c: u32,
    _d: u32,
    _e: *mut c_void,
) {
    unsafe { vs_refuse_rel(r.cast()) };
}
pub(super) unsafe extern "C" fn vs_refuse_1(r: *mut c_void) {
    unsafe { vs_refuse_rel(r.cast()) };
}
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
    unsafe { vs_refuse_rel(t.cast()) };
    0.0
}
pub unsafe fn sift_ks_own_view(
    cx: *mut HostMemCtx,
    ptr_v: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut slot = ptr::null_mut();
    unsafe { crate::pg_prim::sift_cpg_mcxt_register_drop(cx, ptr_v, drop_fn, &mut slot, err) }
}
pub unsafe fn sift_ks_rel_info(
    rel: *mut HostRel,
    oid_out: &mut u32,
    file_out: &mut u32,
    name_buf: *mut u8,
    name_cap: usize,
) {
    unsafe {
        let info = cm_rel_info(rel);
        *oid_out = sift_cpg_rel_oid(rel);
        *file_out = info.file_number;
        if name_cap > 0 {
            let nm = sift_cpg_rel_name(rel);
            let len = core::ffi::CStr::from_ptr(nm)
                .to_bytes()
                .len()
                .min(name_cap - 1);
            ptr::copy_nonoverlapping(nm.cast::<u8>(), name_buf, len);
            *name_buf.add(len) = 0;
        }
    }
}
pub unsafe fn sift_ks_finish_layout_try(rel: *mut HostRel) -> Result<(), sift_host::SiftError> {
    unsafe { sift_rs_ks_finish_layout(rel) }
}
pub unsafe fn sift_ks_dir_read_try(
    rel: *mut HostRel,
    empty: bool,
    out: &mut CDirSnapView,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
            (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
        let st = if empty {
            sift_ks_empty_dir(&mut snap, &mut segs, &mut nsegs, &mut ver, err)
        } else {
            crate::pg_prim::sift_cpg_dir_read(
                rel, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, err,
            )
        };
        if st == SiftStatus::Ok {
            *out = CDirSnapView {
                snap,
                segs: segs.cast(),
                nsegs,
                version: ver as u32,
            };
        }
        st
    }
}
pub unsafe fn sift_ks_dir_free(snap: *mut c_void) {
    if !snap.is_null() {
        unsafe { sift_cpg_dir_free(snap) };
    }
}
#[derive(Debug)]
pub struct SiftKsWriteRunTryArgs<'a0> {
    pub rel: *mut HostRel,
    pub dict: *mut c_void,
    pub pol: *const c_void,
    pub vhead_bytes: *const u8,
    pub bulk: bool,
    pub lo: u32,
    pub n: u32,
    pub old: *const CSiftSegEntry,
    pub nold: i32,
    pub format_minor: u8,
    pub meta_flag: u32,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_ks_write_run_try(
    SiftKsWriteRunTryArgs {
        rel,
        dict,
        pol,
        vhead_bytes,
        bulk,
        lo,
        n,
        old,
        nold,
        format_minor,
        meta_flag,
        err,
    }: SiftKsWriteRunTryArgs<'_>,
) -> SiftStatus {
    unsafe {
        let mut out = sift_pg_base::try_status!(value, crate::common::init_strinfo(err));
        let mut wt = ptr::null_mut();
        let st = crate::pg_prim::sift_cpg_wt_begin(rel, if bulk { 0 } else { 1 }, &mut wt, err);
        if st != SiftStatus::Ok {
            sift_cpg_pfree(out.data.cast());
            return st;
        }
        let mut gen_id = 1u64;
        if !bulk {
            let st = crate::pg_prim::sift_cpg_store_new_gen(rel, &mut gen_id, err);
            if st != SiftStatus::Ok {
                sift_cpg_pfree(out.data.cast());
                return st;
            }
        }
        let mut header_blk = 0;
        let st = sift_ks_write_segment(
            wt,
            dict,
            pol,
            vhead_bytes,
            (&raw mut out).cast(),
            bulk,
            gen_id,
            n,
            meta_flag,
            &mut header_blk,
            err,
        );
        if st != SiftStatus::Ok {
            sift_cpg_pfree(out.data.cast());
            return st;
        }
        let st = crate::pg_prim::sift_cpg_wt_finish(wt, err);
        if st != SiftStatus::Ok {
            sift_cpg_pfree(out.data.cast());
            return st;
        }
        let (mut rel_ext, mut nrel) = (ptr::null_mut(), 0i32);
        let mut old_gens = [0u64; 4];
        if nold > 0 {
            let sz = (nold as usize) * 33 * core::mem::size_of::<CSiftExtent>();
            let st = sift_cpg_palloc(sift_cpg_mcxt_current().cast(), sz, false, &mut rel_ext, err);
            if st != SiftStatus::Ok {
                sift_cpg_pfree(out.data.cast());
                return st;
            }
            for i in 0..nold as usize {
                old_gens[i] = (*old.add(i)).generation;
            }
            let st = crate::host::f1::sift_rs_ks_collect_old_extents(
                rel,
                old,
                nold,
                rel_ext.cast(),
                &mut nrel,
                err,
            );
            if st != SiftStatus::Ok {
                sift_cpg_pfree(out.data.cast());
                return st;
            }
        }
        let mut cur = true;
        if nold > 0 {
            let mut xid = 0u32;
            let st = crate::pg_prim::sift_cpg_cur_xid(&mut xid, err);
            if st != SiftStatus::Ok {
                sift_cpg_pfree(out.data.cast());
                return st;
            }
            let st = sift_ks_lock_extend_try(rel, err);
            if st != SiftStatus::Ok {
                sift_cpg_pfree(out.data.cast());
                return st;
            }
            let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
            let st = crate::pg_prim::sift_cpg_dir_read(
                rel, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta, err,
            );
            if st != SiftStatus::Ok {
                crate::host::sys::sift_extension_unlock(rel);
                sift_cpg_pfree(out.data.cast());
                return st;
            }
            cur = crate::host::f1::sift_rs_ks_merge_current_check(
                segs.cast(),
                nsegs,
                old_gens.as_ptr(),
                nold,
            );
            sift_cpg_dir_free(snap);
        }
        let st = if cur {
            sift_ks_publish_segment(
                rel,
                rel_ext.cast(),
                nrel,
                old_gens.as_ptr(),
                nold,
                gen_id,
                header_blk,
                format_minor,
                n,
                lo,
                out.len as u32,
                err,
            )
        } else {
            sift_ks_abort_segment(wt, err)
        };
        if nold > 0 {
            crate::host::sys::sift_extension_unlock(rel);
        }
        sift_cpg_pfree(out.data.cast());
        st
    }
}
pub unsafe fn sift_ks_unlock_merge_lock(rel: *mut HostRel) {
    unsafe { sift_cpg_unlock_page(rel, SIFT_KEYSTORE_MERGE_LOCK_BLKNO, EXCLUSIVE_LOCK) };
}
pub unsafe fn sift_ks_check_interrupts_try(err: &mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_cpg_check_interrupts(err) }
}
pub(super) unsafe fn vs_refuse_rel(rel: *mut HostRel) {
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
