//! Flat `sift_store_pg_op` (ops 41..60) C-leaf wrappers for ColDelta,
//! sharing `CStorePgOp` and `SIFT_HOST_TRY` with `f2_store_tier_pg_a.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_fsm_manifest_ffi::col_delta_types::CSiftColDeltaStage;
use crate::f2_store::store::types::{CStorePgOp, sift_store_pg_op};
use crate::f2d_storage_ffi::abi_structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2d_storage_ffi::compact_core_ffi::pg_try::pg_try_into_err;
use crate::r3_f2_gp_ffi::l0_ffi::CStageBy;

use super::{CCdScanInfo, CF2KeyRange};

use crate::f2_store::abi::{sift_f2_pg_next_full_xid, sift_f2st_phase_visit};
use crate::r3_core_ffi::crt::cache_prog::sift_cache_create_context;
use crate::r3_core_ffi::crt::runtime::sift_horizon;

unsafe extern "C" {
    pub(crate) fn sift_cd_pg_mcxt_op(op: c_int, cx: *mut c_void) -> *mut c_void;
    fn GetMemoryChunkSpace(ptr: *mut c_void) -> usize;
    fn sift_f2_invalidator_register(cb: unsafe extern "C" fn(u32));

    fn sift_col_options_skip_index(rel: *mut c_void) -> *const c_char;
    fn sift_col_options_time_slice(rel: *mut c_void) -> *const c_char;

}

#[inline]
unsafe fn sift_col_rel_private(rel: *mut c_void, cx: *mut c_void) -> *const c_void {
    (unsafe { crate::r3_col_ffi::am_tramps_b::sift_col_rel_private(rel, cx) })
        .cast_const()
        .cast()
}

#[inline]
unsafe fn sift_col_track_on(rel: *mut c_void) -> bool {
    unsafe { crate::r3_f1_bm_ffi::root::rowkey::sift_col_track_on(rel) }
}

#[inline]
unsafe fn set_opt<T>(p: *mut T, v: T) {
    if !p.is_null() {
        unsafe { *p = v };
    }
}

#[inline]
unsafe fn cd_op(op: c_int, a: &mut CStorePgOp, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_store_pg_op(40 + op, a, err) }
}

#[inline]
unsafe fn cd_op_ign(op: c_int, a: &mut CStorePgOp) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { cd_op(op, a, &mut eb) };
}

pub(crate) unsafe fn sift_cd_pg_chunk_space(ptr: *mut c_void) -> usize {
    if ptr.is_null() {
        0
    } else {
        unsafe { GetMemoryChunkSpace(ptr) }
    }
}

pub(crate) unsafe fn sift_cd_pg_misc_hook(kind: c_int, tag: c_int, msg: *const c_char) {
    if kind == 0 {
        if (1..=5).contains(&tag) {
            unsafe { sift_f2st_phase_visit(90 + tag - 1) };
        }
    } else if kind == 1 {
        let mut a = CStorePgOp {
            n0: tag,
            ..Default::default()
        };
        let mut eb = SiftErrBuf::zeroed();
        let _ = unsafe { cd_op(19, &mut a, &mut eb) };
    } else if kind == 2 && !msg.is_null() {
        let s = unsafe { CStr::from_ptr(msg) }.to_string_lossy();
        let _ = crate::f2_store::tier::policy::pg_ereport(
            crate::f2_store::tier::policy::PG_DEBUG1,
            0,
            &s,
            None,
        );
    }
}

#[repr(transparent)]
struct SyncCacheKind(crate::r3_core_ffi::cachebudget::CCacheKind);
// SAFETY: `CCacheKind` holds only immutable static C string & fn pointers.
unsafe impl Sync for SyncCacheKind {}

static CD_REMAP_KIND: SyncCacheKind = SyncCacheKind(crate::r3_core_ffi::cachebudget::CCacheKind {
    name: c"f2_col_delta_remaps".as_ptr(),
    oldest: Some(super::remap::sift_rs_cd_remap_oldest_cb),
    evict_one: Some(super::remap::sift_rs_cd_remap_evict_one_cb),
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: Some(super::remap::sift_rs_cd_remap_bytes_cb),
    ctx: ptr::null_mut(),
});

unsafe extern "C" fn cd_xact_cb_rs(event: c_int, _arg: *mut c_void) {
    if matches!(event, 0..=4) {
        unsafe { super::remap::sift_rs_cd_remap_xact_end_cb(event == 0 || event == 1) };
    }
}

unsafe extern "C" fn cd_subxact_cb_rs(
    event: c_int,
    _my_subid: u32,
    _parent_subid: u32,
    _arg: *mut c_void,
) {
    if event == 2 {
        unsafe { super::remap::sift_rs_cd_remap_sub_abort_cb() };
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_rel_info(
    rel: *mut c_void,
    loc: *mut CRelFileLocator,
    is_index: *mut bool,
    is_unique: *mut bool,
    nkey_atts: *mut c_int,
    natts: *mut c_int,
    rel_hash: *mut u32,
    in_recovery: *mut bool,
) {
    let mut a = CStorePgOp {
        p0: rel,
        p1: loc.cast(),
        ..Default::default()
    };
    unsafe {
        cd_op_ign(1, &mut a);
        set_opt(is_index, a.b0);
        set_opt(is_unique, a.b1);
        set_opt(in_recovery, a.b2);
        set_opt(nkey_atts, a.n0);
        set_opt(natts, a.n1);
        set_opt(rel_hash, a.u0 as u32);
    }
}

pub(crate) unsafe fn sift_cd_pg_xid_status(
    xid: u32,
    is_cur: *mut bool,
    in_prog: *mut bool,
    did_commit: *mut bool,
    top_out: *mut u32,
    open_max_out: *mut c_int,
) {
    let mut a = CStorePgOp {
        u0: u64::from(xid),
        ..Default::default()
    };
    unsafe {
        cd_op_ign(2, &mut a);
        set_opt(is_cur, a.b0);
        set_opt(in_prog, a.b1);
        set_opt(did_commit, a.b2);
        set_opt(top_out, a.u1 as u32);
        set_opt(open_max_out, a.n0);
    }
}

pub(crate) unsafe fn sift_cd_pg_remap_init_try(
    cx_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            *cx_out = sift_cache_create_context(c"sift cache f2 col delta remaps".as_ptr());
            crate::r3_core_ffi::cachebudget_evict::sift_cache_register(&CD_REMAP_KIND.0);
            sift_f2_invalidator_register(super::remap::sift_rs_cd_remap_inval_cb);
            let _ = crate::r3_core_ffi::dispatch::sift_xact_callback(
                Some(cd_xact_cb_rs),
                ptr::null_mut(),
            );
            crate::r3_core_ffi::dispatch::sift_subxact_callback(
                Some(cd_subxact_cb_rs),
                ptr::null_mut(),
            );
        })
    }
}

pub(crate) unsafe fn sift_cd_pg_restore_open_try(
    index: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CStorePgOp {
        p0: index,
        ..Default::default()
    };
    let st = unsafe { cd_op(4, &mut a, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = a.p1 };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_restore_step_try(
    rc: *mut c_void,
    st_arg: *mut c_void,
    new_tid: u64,
    old_tid: u64,
    has_old: bool,
    by: CStageBy,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CStorePgOp {
        p0: rc,
        p1: st_arg,
        p2: (&raw const by).cast_mut().cast(),
        u0: new_tid,
        u1: old_tid,
        b0: has_old,
        ..Default::default()
    };
    unsafe { cd_op(5, &mut a, err) }
}

pub(crate) unsafe fn sift_cd_pg_restore_close_try(
    rc: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CStorePgOp {
        p0: rc,
        ..Default::default()
    };
    unsafe { cd_op(6, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_host_load_info_try(
    rel: *mut c_void,
    cx: *mut c_void,
    r_out: *mut *const c_void,
    f_out: *mut *const CSiftF2Rel,
    skip_out: *mut *const c_char,
    tslice_out: *mut *const c_char,
    track_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_into_err(err, move || {
            *r_out = sift_col_rel_private(rel, cx);
            *f_out = crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_rel(rel).cast();
            *skip_out = sift_col_options_skip_index(rel);
            *tslice_out = sift_col_options_time_slice(rel);
            *track_out = sift_col_track_on(rel);
        })
    }
}

pub(crate) unsafe fn sift_cd_pg_col_info(
    rel: *mut c_void,
    r_in: *const c_void,
    attno: c_int,
    shred_out: *mut *mut c_void,
    schema_out: *mut *const CSiftColSchema,
    f_out: *mut *const CSiftF2Rel,
    json_out: *mut bool,
) {
    let mut a = CStorePgOp {
        p0: rel,
        p1: r_in.cast_mut(),
        n0: attno,
        ..Default::default()
    };
    unsafe {
        cd_op_ign(8, &mut a);
        set_opt(shred_out, a.p2);
        set_opt(schema_out, a.p3.cast());
        set_opt(f_out, a.p4.cast());
        set_opt(json_out, a.b0);
    }
}

pub(crate) unsafe fn sift_cd_pg_scan_info(s: *mut c_void, out: *mut CCdScanInfo) {
    let mut a = CStorePgOp {
        p0: s,
        p1: out.cast(),
        ..Default::default()
    };
    unsafe { cd_op_ign(9, &mut a) };
}

pub(crate) unsafe fn sift_cd_pg_scan_set_cd(s: *mut c_void, cd: *mut c_void) {
    let mut a = CStorePgOp {
        p0: s,
        p1: cd,
        ..Default::default()
    };
    unsafe { cd_op_ign(10, &mut a) };
}

pub(crate) unsafe fn sift_cd_pg_stage_fields(
    st: *mut c_void,
    set_cache: bool,
    new_cache: *mut c_void,
    cd_cache_out: *mut *mut c_void,
    host_stage_out: *mut *const CSiftColDeltaStage,
    routing_part_id_out: *mut u64,
) {
    let mut a = CStorePgOp {
        p0: st,
        p1: new_cache,
        b0: set_cache,
        ..Default::default()
    };
    unsafe {
        cd_op_ign(11, &mut a);
        set_opt(cd_cache_out, a.p2);
        set_opt(host_stage_out, a.p3.cast());
        set_opt(routing_part_id_out, a.u0);
    }
}

pub(crate) unsafe fn sift_cd_pg_stage_peek_route(
    rel: *mut c_void,
    st_arg: *mut c_void,
    key_lo: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CStorePgOp {
        p0: rel,
        p1: st_arg,
        p2: key_lo.cast_mut().cast(),
        ..Default::default()
    };
    unsafe { cd_op(12, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_upd_tuple_info(
    env: *const c_void,
    oldt: *mut c_void,
    newt: *mut c_void,
    index_out: *mut *mut c_void,
    new_tid_out: *mut u64,
    all_keys_out: *mut bool,
    xid_out: *mut u32,
    cmax_out: *mut u32,
    is_sub_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CStorePgOp {
        p0: env.cast_mut(),
        p1: oldt,
        p2: newt,
        ..Default::default()
    };
    let st = unsafe { cd_op(13, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    // SAFETY: caller provides writable out pointers for opcode 13 results.
    unsafe {
        *index_out = a.p3;
        *new_tid_out = a.u0;
        *all_keys_out = a.b0;
        *is_sub_out = a.b1;
        *xid_out = a.u1 as u32;
        *cmax_out = (a.u1 >> 32) as u32;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_cd_pg_horizon_pinned_try(
    rel: *mut c_void,
    pinned_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CStorePgOp {
        p0: rel,
        ..Default::default()
    };
    let st = unsafe { cd_op(14, &mut a, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let target = if a.u0 != 0 {
        a.u0
    } else {
        unsafe { sift_f2_pg_next_full_xid() }
    };
    unsafe {
        pg_try_into_err(err, move || {
            *pinned_out = sift_horizon(rel).value < target;
        })
    }
}

pub(crate) unsafe fn sift_cd_pg_tmp_io_try(
    op: c_int,
    file_io: *mut c_int,
    buf: *mut c_void,
    off: i64,
    nread_out: *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CStorePgOp {
        n0: op,
        p0: file_io.cast(),
        p1: buf,
        i0: off,
        ..Default::default()
    };
    let st = unsafe { cd_op(15, &mut a, err) };
    if st == SiftStatus::Ok && !nread_out.is_null() {
        unsafe { *nread_out = a.i0 };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cd_pg_l0_scan_try(
    index: *mut c_void,
    part_id: u32,
    l0_head: u32,
    on_page: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
    after_page: unsafe extern "C" fn(*mut c_void, u32),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CStorePgOp {
        p0: index,
        p1: on_page as *mut c_void,
        p2: after_page as *mut c_void,
        p3: arg,
        u0: u64::from(part_id),
        u1: u64::from(l0_head),
        ..Default::default()
    };
    unsafe { cd_op(16, &mut a, err) }
}

pub(crate) unsafe fn sift_cd_pg_validate_consts(
    max_heap_tuples_out: *mut u64,
    par_worker_out: *mut c_int,
    tid_kb_out: *mut usize,
) {
    let mut a = CStorePgOp::default();
    let mut eb = SiftErrBuf::zeroed();
    unsafe {
        let _ = cd_op(17, &mut a, &mut eb);
        *max_heap_tuples_out = a.u0;
        *par_worker_out = a.n0;
        *tid_kb_out = a.u1 as usize;
    }
}

pub(crate) unsafe fn sift_cd_pg_diff_env_info(
    env: *const c_void,
    index_out: *mut *mut c_void,
    range_out: *mut *const CF2KeyRange,
) -> *const CSiftF2Rel {
    let mut a = CStorePgOp {
        p0: env.cast_mut(),
        ..Default::default()
    };
    let mut eb = SiftErrBuf::zeroed();
    unsafe {
        let _ = cd_op(18, &mut a, &mut eb);
        *index_out = a.p1;
        *range_out = a.p2.cast();
        a.p3.cast()
    }
}

pub(crate) unsafe fn sift_cd_pg_serial_err_try(
    rel: *mut c_void,
    recycled: bool,
    part_id: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CStorePgOp {
        p0: rel,
        ..Default::default()
    };
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe { cd_op(1, &mut a, &mut eb) };
    let rname = if a.p2.is_null() {
        ""
    } else {
        unsafe { CStr::from_ptr(a.p2.cast()) }
            .to_str()
            .unwrap_or("")
    };
    let (msg, hint) = if recycled {
        (
            format!(
                "sift index \"{rname}\": a column delta page was recycled during the scan, retry"
            ),
            Some(
                "Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary.",
            ),
        )
    } else {
        (
            format!(
                "sift index \"{rname}\": column delta anchor of partition {part_id} moved during read, retry"
            ),
            None,
        )
    };
    let code = crate::f2_store::tier::policy::pg_errcode(b"40001");
    let m = std::ffi::CString::new(msg).unwrap_or_default();
    let h = hint.map(|s| std::ffi::CString::new(s).unwrap_or_default());
    let mut top = crate::f2_store::tier::policy::CTierPgOp {
        n0: crate::f2_store::tier::policy::PG_ERROR,
        n1: code,
        s0: m.as_ptr(),
        s1: h.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
        ..Default::default()
    };
    unsafe { crate::f2_store::tier::policy::sift_tier_pg_op_try(8, &mut top, err) }
}

pub(crate) unsafe fn sift_cd_pg_corrupt_try(
    rel: *mut c_void,
    msg: *const c_char,
    part_id: u64,
    has_part: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = CStorePgOp {
        p0: rel,
        p1: msg.cast_mut().cast(),
        u0: part_id,
        b0: has_part,
        ..Default::default()
    };
    unsafe { cd_op(20, &mut a, err) }
}
