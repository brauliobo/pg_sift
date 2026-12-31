use crate::am::relation_access::{
    EXCLUSIVE_LOCK, cm_rel_info, sift_cpg_pfree, sift_cpg_rel_name, sift_r3_raise_err_try,
};
use crate::host::f1::sift_rs_ks_finish_layout;
use crate::host::types::{CDICT_HEADER_U32S, CDictInfo, CDirSnapView, CKeystoreNeed, CSiftSegEntry, VRUN_HEAD_SIZE};
pub use crate::ks_catalog::{
    ks_dep_scan, sift_keystore_follow_names, sift_ks_collect_all_drop_heaps_try, sift_ks_drop_unused_for_heap_try,
    sift_ks_ensure_one_try, sift_ks_find_try, sift_ks_follow_names_try, sift_ks_follow_owner_try,
    sift_ks_init_store_if_exists_try,
};
use crate::pg_prim::{sift_cpg_check_interrupts, sift_cpg_dir_free, sift_cpg_unlock_page};
use crate::pg_rs_call;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::handles::{KsNeed, SiftCDict, SiftCcPolicy, SiftDirSnapshot};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{host_out, opt_slice};
use sift_pg_base::host_result;
use sift_pg_base::pg::{RelFields, guard};
use sift_pg_core::sys::root::extent::SiftExtent as CSiftExtent;
use sift_pg_sys::pg::CreateComments;

pub(super) const SIFT_KEYSTORE_MERGE_LOCK_BLKNO: u32 = 6;

#[repr(C)]
#[derive(Default, Debug)]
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
    pub fn sift_ks_cdict_info(dict: *const SiftCDict, out: *mut CDictInfo);
    pub fn sift_ks_member_hash_bits() -> i32;
    pub fn sift_ks_limit_dict_entry(def: i64) -> i64;
    pub fn sift_ks_limit_codes(def: i64) -> i64;
    pub fn sift_ks_drop_page_events() -> i32;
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
    #[cfg(feature = "testing")]
    pub fn sift_ks_wait_lock(eb: *mut SiftErrBuf) -> SiftStatus;
}

sift_pg_base::pg_status! {
    pub fn sift_ks_open_rel_try(store: u32, lock: i32, rel_out: *mut *mut HostRel, view_cx_out: *mut *mut HostMemCtx);
    pub fn sift_ks_close_rel_try(rel: *mut HostRel, view_cx: *mut HostMemCtx);
    pub fn sift_ks_rel_uninitialized_try(rel: *mut HostRel, uninitialized: *mut bool);
    pub fn sift_ks_empty_dir(snap: *mut *mut SiftDirSnapshot, segs: *mut *mut crate::host::types::agg::SiftSegEntry, nsegs: *mut i32, version: *mut u64);
    pub fn sift_ks_seg_extents_try(rel: *mut HostRel, e: *const CSiftSegEntry, ext_out: *mut CSiftExtent, n_out: *mut i32);
    pub fn sift_ks_cdict_create_try(name: *const c_char, cx: *mut *mut HostMemCtx, dict: *mut *mut SiftCDict);
    pub fn sift_ks_cdict_intern_try(dict: *mut SiftCDict, s: *const c_char, len: u32, code: *mut u32);
    pub fn sift_ks_write_segment(wt: *mut sift_abi::HostWriteTarget, dict: *mut SiftCDict, pol: *const SiftCcPolicy, head: *const u8, out: *mut sift_abi::ffi::CStringInfoData, bulk: bool, generation: u64, n: u32, flags: u32, blk: *mut u32);
    pub fn sift_ks_publish_segment(rel: *mut HostRel, release: *mut CSiftExtent, nrelease: i32, old: *const u64, nold: i32, generation: u64, blk: u32, format: u8, n: u32, lo: u32, bytes: u32);
    pub fn sift_ks_abort_segment(wt: *mut sift_abi::HostWriteTarget);
    pub fn sift_ks_lock_extend_try(rel: *mut HostRel);
    pub fn sift_ks_try_merge_lock_try(rel: *mut HostRel, got: *mut bool);
    pub fn sift_ks_test_intern_gate_try();
    pub fn sift_ks_repalloc_try(ptr_v: *mut c_void, bytes: usize, out: *mut *mut c_void);
    pub fn sift_ks_drop_file_open_try(fd: *mut i32);
    pub fn sift_ks_drop_file_write_try(fd: i32, data: *const u64, n: usize, offset_elems: u64);
    pub fn sift_ks_drop_file_read_try(fd: i32, data: *mut u64, n: usize, offset_elems: u64);
    pub fn sift_ks_note_drop_xid_try(xid: *mut u32);
    pub fn sift_ks_finish_drops_begin_try();
    pub fn sift_ks_finish_drops_end_try();
    pub fn sift_ks_scan_dependencies(cid: u32, oid: u32, rev: bool, deptype: u8, zsub: bool, zrsub: bool, arr: *mut *mut u32, n: *mut i32);
    pub fn sift_ks_drop_relation(oid: u32);
    pub fn sift_ks_depend(oid: u32, parent: u32, kind: u8);
    pub fn sift_ks_undepend(oid: u32, parent: u32, kind: u8);
    pub fn sift_ks_change_owner(oid: u32, owner: u32);
    pub fn sift_ks_lock_catalog(oid: u32);
    pub fn sift_ks_rel_finish_layout_try(rel: *mut HostRel, meta_flag: u32);
    pub fn sift_ks_append_need(needs: *mut sift_abi::PgList, need: *mut KsNeed, out: *mut *mut sift_abi::PgList);
    pub fn sift_ks_needs(needs: *mut sift_abi::PgList, out: *mut *mut CKeystoreNeed, len: *mut i32);
    pub fn sift_ks_candidate(heap: *mut HostRel, col: *const c_char, pass: i32, nsp: u32, name: *mut *mut c_char, oid: *mut u32);
    pub fn sift_ks_rename(store: u32, was: u32, nsp: u32, name: *const c_char);
    pub fn sift_ks_create(heap: *mut HostRel, col: *const c_char, index: *mut HostRel, out: *mut u32, pending: *mut bool);
    pub fn sift_ks_drop_candidates(stores: *mut *mut u32, n: *mut i32);
    pub(crate) fn sift_ks_relation(oid: u32, out: *mut KsRelation);
}

#[inline]
pub fn sift_ks_advance_command() -> Result<(), SiftError> {
    // SAFETY: `CommandCounterIncrement` is safe on the backend thread inside a PG guard.
    guard(|| unsafe { sift_pg_sys::pg::CommandCounterIncrement() }).map_err(Into::into)
}

#[inline]
pub(super) fn ks_comment(oid: u32, text: &CStr) -> Result<(), SiftError> {
    // SAFETY: `text` is a valid NUL-terminated C string; called inside a PG guard.
    guard(|| unsafe { CreateComments(oid, sift_pg_base::abi::consts::RELATION_RELATION_ID, 0, text.as_ptr()) })
        .map_err(Into::into)
}

#[inline]
pub(crate) fn ks_lock_catalog(oid: u32) -> Result<(), SiftError> {
    // SAFETY: `oid` is a plain relation OID.
    unsafe { host_result!(sift_ks_lock_catalog(oid)) }
}

#[inline]
pub(crate) fn ks_depend(oid: u32, parent: u32, kind: u8) -> Result<(), SiftError> {
    // SAFETY: `oid`, `parent`, and `kind` are plain values.
    unsafe { host_result!(sift_ks_depend(oid, parent, kind)) }
}

#[inline]
pub(crate) fn ks_drop_relation(oid: u32) -> Result<(), SiftError> {
    // SAFETY: `oid` is a plain relation OID.
    unsafe { host_result!(sift_ks_drop_relation(oid)) }
}

#[inline]
pub(crate) fn ks_change_owner(oid: u32, owner: u32) -> Result<(), SiftError> {
    // SAFETY: `oid` and `owner` are plain OIDs.
    unsafe { host_result!(sift_ks_change_owner(oid, owner)) }
}

pub(super) extern "C" fn vs_noop_6(_a: *mut c_void, _b: *mut c_void, _c: bool, _d: bool, _e: bool, _f: bool) {}
pub(super) extern "C" fn vs_noop_3(_a: *mut c_void, _b: *mut c_void, _c: *mut c_void) {}
pub(super) extern "C" fn vs_false_2(_a: *mut c_void, _b: *mut c_void) -> bool {
    false
}
pub(super) extern "C" fn vs_false_5(
    _a: *mut c_void,
    _b: *mut c_void,
    _c: *mut c_void,
    _d: *mut c_void,
    _e: *mut c_void,
) -> bool {
    false
}
pub(super) extern "C" fn vs_false_3(_a: *mut c_void, _b: *mut c_void, _c: *mut c_void) -> bool {
    false
}
pub(super) unsafe extern "C" fn vs_refuse_5(r: *mut c_void, _a: *mut c_void, _b: u32, _c: u32, _d: *mut c_void) {
    // SAFETY: PostgreSQL table AM callbacks pass a valid `Relation` with no Rust `Drop` frames on the stack.
    unsafe { vs_refuse_rel(&*r.cast::<HostRel>()) };
}
pub(super) unsafe extern "C" fn vs_refuse_6(
    r: *mut c_void,
    _a: *mut c_void,
    _b: u32,
    _c: u32,
    _d: *mut c_void,
    _e: u32,
) {
    // SAFETY: PostgreSQL table AM callbacks pass a valid `Relation` with no Rust `Drop` frames on the stack.
    unsafe { vs_refuse_rel(&*r.cast::<HostRel>()) };
}
pub(super) unsafe extern "C" fn vs_refuse_4(r: *mut c_void, _a: *mut c_void, _b: u32, _c: bool) {
    // SAFETY: PostgreSQL table AM callbacks pass a valid `Relation` with no Rust `Drop` frames on the stack.
    unsafe { vs_refuse_rel(&*r.cast::<HostRel>()) };
}
pub(super) unsafe extern "C" fn vs_refuse_6i(
    r: *mut c_void,
    _a: *mut c_void,
    _b: c_int,
    _c: u32,
    _d: u32,
    _e: *mut c_void,
) {
    // SAFETY: PostgreSQL table AM callbacks pass a valid `Relation` with no Rust `Drop` frames on the stack.
    unsafe { vs_refuse_rel(&*r.cast::<HostRel>()) };
}
pub(super) unsafe extern "C" fn vs_refuse_1(r: *mut c_void) {
    // SAFETY: PostgreSQL table AM callbacks pass a valid `Relation` with no Rust `Drop` frames on the stack.
    unsafe { vs_refuse_rel(&*r.cast::<HostRel>()) };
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
    // SAFETY: PostgreSQL table AM callbacks pass a valid `Relation` with no Rust `Drop` frames on the stack.
    unsafe { vs_refuse_rel(&*t.cast::<HostRel>()) };
    0.0
}

pub unsafe fn sift_ks_own_view(
    cx: *mut HostMemCtx,
    ptr_v: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let mut slot = ptr::null_mut();
    // SAFETY: caller guarantees `cx`, `ptr_v`, and `drop_fn` are valid.
    unsafe { crate::pg_prim::sift_cpg_mcxt_register_drop(cx, ptr_v, drop_fn, &mut slot, err) }
}

pub unsafe fn sift_ks_rel_info(
    rel: &HostRel,
    oid_out: &mut u32,
    file_out: &mut u32,
    name_buf: *mut u8,
    name_cap: usize,
) {
    // SAFETY: `rel` is an open relation; caller guarantees `name_buf` is writable for `name_cap` bytes.
    unsafe {
        let info = cm_rel_info(rel.as_ptr());
        *oid_out = rel.oid();
        *file_out = info.file_number;
        if name_cap > 0 {
            let src = sift_pg_base::cstr::cstr_bytes(sift_cpg_rel_name(rel.as_ptr()));
            let dst = sift_pg_base::guard::opt_slice_mut(name_buf, name_cap);
            let len = src.len().min(name_cap - 1);
            dst[..len].copy_from_slice(&src[..len]);
            dst[len] = 0;
        }
    }
}

pub fn sift_ks_finish_layout_try(rel: &HostRel) -> Result<(), SiftError> {
    // SAFETY: `rel` is a valid open relation.
    unsafe { sift_rs_ks_finish_layout(rel.as_ptr()) }
}

pub fn sift_ks_dir_read_try(rel: &HostRel, empty: bool, out: &mut CDirSnapView, err: &mut SiftErrBuf) -> SiftStatus {
    let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
        (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
    // SAFETY: `rel` is a valid open relation and all out-pointers are valid locals.
    let st = unsafe {
        if empty {
            sift_ks_empty_dir(&mut snap, &mut segs, &mut nsegs, &mut ver, err)
        } else {
            crate::pg_prim::sift_cpg_dir_read(
                rel.as_ptr(),
                (&raw mut snap).cast(),
                &mut segs,
                &mut nsegs,
                &mut ver,
                &mut meta,
                err,
            )
        }
    };
    if st == SiftStatus::Ok {
        *out = CDirSnapView { snap: snap.cast(), segs: segs.cast(), nsegs, version: ver as u32 };
    }
    st
}

pub unsafe fn sift_ks_dir_free(snap: *mut sift_abi::HostSnap) {
    if !snap.is_null() {
        // SAFETY: caller transfers ownership of `snap` returned by `sift_ks_dir_read_try`.
        unsafe { sift_cpg_dir_free(snap.cast()) };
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

pub unsafe fn sift_ks_write_run_try(args: SiftKsWriteRunTryArgs<'_>) -> SiftStatus {
    let err = args.err as *mut SiftErrBuf;
    // SAFETY: caller guarantees all pointers in `args` are valid for this call.
    unsafe { crate::guard::run_ffi(err, || ks_write_run_inner(args)) }
}

unsafe fn ks_write_run_inner(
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
        err: _,
    }: SiftKsWriteRunTryArgs<'_>,
) -> Result<(), SiftError> {
    // SAFETY: caller guarantees `rel`, `dict`, `pol`, `vhead_bytes`, and `old[..nold]` are valid.
    unsafe {
        let mut out = crate::common::init_strinfo()?;
        let res = (|| -> Result<(), SiftError> {
            let wt = host_out(ptr::null_mut(), |o, eb| {
                crate::pg_prim::sift_cpg_wt_begin(rel, if bulk { 0 } else { 1 }, o, eb)
            })?;
            let gen_id =
                if bulk { 1u64 } else { host_out(1u64, |o, eb| crate::pg_prim::sift_cpg_store_new_gen(rel, o, eb))? };
            let header_blk = host_out(0u32, |o, eb| {
                sift_ks_write_segment(
                    wt.cast(),
                    dict.cast(),
                    pol.cast(),
                    vhead_bytes,
                    (&raw mut out).cast(),
                    bulk,
                    gen_id,
                    n,
                    meta_flag,
                    o,
                    eb,
                )
            })?;
            host_result!(crate::pg_prim::sift_cpg_wt_finish(wt))?;
            let (mut ext_buf, mut nrel, mut old_gens) = (Vec::new(), 0i32, [0u64; 4]);
            let mut cur = true;
            if nold > 0 {
                ext_buf.resize((nold as usize) * 33, CSiftExtent { start: 0, nblocks: 0 });
                for (dst, entry) in old_gens.iter_mut().zip(opt_slice(old, nold as usize)) {
                    *dst = entry.generation;
                }
                host_result!(crate::host::f1::sift_rs_ks_collect_old_extents(
                    rel,
                    old,
                    nold,
                    ext_buf.as_mut_ptr().cast(),
                    &mut nrel,
                ))?;
                let _xid = host_out(0u32, |o, eb| crate::pg_prim::sift_cpg_cur_xid(o, eb))?;
                host_result!(sift_ks_lock_extend_try(rel))?;
                let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
                    (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
                if let Err(e) = host_result!(crate::pg_prim::sift_cpg_dir_read(
                    rel, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta,
                )) {
                    crate::host::sys::sift_extension_unlock(rel);
                    return Err(e);
                }
                cur = crate::host::f1::sift_rs_ks_merge_current_check(segs.cast(), nsegs, old_gens.as_ptr(), nold);
                sift_cpg_dir_free(snap.cast());
            }
            let pub_res = if cur {
                host_result!(sift_ks_publish_segment(
                    rel,
                    if ext_buf.is_empty() { ptr::null_mut() } else { ext_buf.as_mut_ptr() },
                    nrel,
                    old_gens.as_ptr(),
                    nold,
                    gen_id,
                    header_blk,
                    format_minor,
                    n,
                    lo,
                    out.len as u32,
                ))
            } else {
                host_result!(sift_ks_abort_segment(wt.cast()))
            };
            if nold > 0 {
                crate::host::sys::sift_extension_unlock(rel);
            }
            pub_res
        })();
        sift_cpg_pfree(out.data.cast());
        res
    }
}

pub fn sift_ks_unlock_merge_lock(rel: &HostRel) {
    // SAFETY: `rel` is a valid open relation.
    unsafe { sift_cpg_unlock_page(rel.as_ptr(), SIFT_KEYSTORE_MERGE_LOCK_BLKNO, EXCLUSIVE_LOCK) };
}

pub fn sift_ks_check_interrupts_try(err: &mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `err` is a valid `SiftErrBuf`.
    unsafe { sift_cpg_check_interrupts(err) }
}

pub(super) unsafe fn vs_refuse_rel(rel: &HostRel) {
    // SAFETY: called only from PostgreSQL table AM callbacks with no Rust `Drop` frames on the stack.
    unsafe {
        pg_rs_call(rel.as_ptr(), |eb| {
            let nm = rel.name();
            let msg = sift_pg_base::cstr::cstring_lossy(std::format!("\"{nm}\" is a scope key store, managed by sift"));
            let hint = c"Create or drop the scope indexes of its table instead.";
            sift_r3_raise_err_try(2, msg.as_ptr(), ptr::null(), hint.as_ptr(), eb)
        });
    }
}

sift_pg_base::pg_extern! {
    pub fn sift_ks_read_run_try(rel: *mut HostRel, e: *const CSiftSegEntry, view_cx: *mut HostMemCtx, head: *mut [u8; VRUN_HEAD_SIZE], header: *mut [u32; CDICT_HEADER_U32S], dict: *mut *mut SiftCDict, info: *mut CDictInfo, admitted: *mut bool, err: *mut SiftErrBuf) -> SiftStatus;
}
