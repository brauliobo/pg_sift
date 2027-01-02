use super::{CCdScanInfo, CF2KeyRange};
pub(super) use crate::f2::storage::abi::sift_f2st_phase_visit as cd_phase;
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2::storage::l0::ops::CStageBy;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::xact;
sift_pg_base::pg_extern! {
    pub(crate) fn sift_cd_pg_xid_status(xid: u32, is_cur: *mut bool, in_prog: *mut bool, did_commit: *mut bool, top_out: *mut u32, open_max_out: *mut c_int);
    pub(crate) fn sift_cd_pg_scan_info(s: *mut sift_abi::HostF2Scan, out: *mut CCdScanInfo);
    pub(crate) fn sift_cd_pg_scan_set_cd(s: *mut sift_abi::HostF2Scan, cd: *mut sift_abi::handles::SiftCdiScan);
    pub(crate) fn sift_cd_pg_validate_consts(max_heap_tuples_out: *mut u64, par_worker_out: *mut c_int, tid_kb_out: *mut usize);
    pub(crate) fn sift_cd_pg_diff_env_info(env: *const sift_abi::handles::SiftF2DiffEnv, index_out: *mut *mut sift_abi::HostRel, range_out: *mut *const CF2KeyRange) -> *const CSiftF2Rel;
    pub(crate) fn sift_cd_pg_locate_gate();
    pub(crate) fn sift_cd_pg_moved_gate();
    pub(super) fn sift_col_options_skip_index(rel: *mut HostRel) -> *const c_char;
    pub(super) fn sift_col_options_time_slice(rel: *mut HostRel) -> *const c_char;
}
use sift_pg_sys::pg::GetTopFullTransactionIdIfAny;
sift_pg_base::pg_status! {
    pub(crate) fn sift_cd_pg_restore_open_try(index: *mut HostRel, out: *mut *mut c_void);
    pub(crate) fn sift_cd_pg_restore_step_try(rc: *mut c_void, st_arg: *mut sift_abi::handles::SiftTxnStage, new_tid: u64, old_tid: u64, has_old: bool, by: CStageBy);
    pub(crate) fn sift_cd_pg_restore_close_try(rc: *mut c_void);
    pub(crate) fn sift_cd_pg_stage_peek_route(rel: *mut HostRel, st_arg: *mut sift_abi::handles::SiftTxnStage, key_lo: *const u8);
    pub(crate) fn sift_cd_pg_upd_tuple_info(oldt: *mut sift_pg_sys::pg::HeapTupleData, newt: *mut sift_pg_sys::pg::HeapTupleData, new_tid_out: *mut u64, xid_out: *mut u32, cmax_out: *mut u32, is_sub_out: *mut bool);
    pub(crate) fn sift_cd_pg_tmp_open(fd: *mut c_int);
    pub(crate) fn sift_cd_pg_tmp_close(fd: *mut c_int);
    pub(crate) fn sift_cd_pg_tmp_read(fd: c_int, buf: *mut u8, off: i64, nread: *mut i64);
    pub(crate) fn sift_cd_pg_tmp_write(fd: c_int, buf: *mut u8, off: i64);
    pub(crate) fn sift_cd_pg_corrupt_try(rel: *mut HostRel, msg: *const c_char, part_id: u64, has_part: bool);
}
use crate::pg::externs::sift_f2_invalidator_register;
pub(crate) unsafe fn sift_cd_pg_col_info(
    rel: *mut HostRel,
    r_in: *const sift_abi::handles::SiftColRel,
    attno: c_int,
    shred_out: *mut *mut c_void,
    schema_out: *mut *const CSiftColSchema,
    f_out: *mut *const CSiftF2Rel,
    json_out: *mut bool,
) {
    unsafe {
        let r: *const sift_pg_col::am::index_options::CSiftColRel = if !r_in.is_null() {
            r_in.cast()
        } else if !rel.is_null() {
            sift_pg_col::am::index_api::sift_col_rel(rel).cast()
        } else {
            core::ptr::null()
        };
        if !shred_out.is_null() {
            *shred_out = if r.is_null() { core::ptr::null_mut() } else { (*r).shred };
        }
        if !schema_out.is_null() {
            *schema_out = if r.is_null() { core::ptr::null() } else { (*r).schema.cast() };
        }
        if !f_out.is_null() {
            *f_out =
                if rel.is_null() { core::ptr::null() } else { crate::storage::root::rel::rel::sift_f2_rel(rel).cast() };
        }
        if !json_out.is_null() {
            *json_out = !r.is_null() && !(*r).json.is_null() && *(*r).json.add(attno as usize);
        }
    }
}
pub(super) fn cd_gate(gate: unsafe extern "C" fn()) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(move || gate()) }
}
pub(super) fn cd_debug(msg: &CStr) {
    crate::storage::common::or_raise(crate::f2::storage::tier::policy::pg_ereport(
        crate::f2::storage::tier::policy::PG_DEBUG1,
        0,
        &msg.to_string_lossy(),
        None,
    ));
}
use sift_pg_table::common::SyncCacheKind;
static CD_REMAP_KIND: SyncCacheKind = SyncCacheKind(crate::host::CCacheKind {
    name: c"f2_col_delta_remaps".as_ptr(),
    oldest: Some(super::remap::sift_rs_cd_remap_oldest_cb),
    evict_one: Some(super::remap::sift_rs_cd_remap_evict_one_cb),
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: Some(super::remap::sift_rs_cd_remap_bytes_cb),
    ctx: ptr::null_mut(),
});
extern "C" fn cd_xact_cb_rs(event: c_int, _arg: *mut c_void) {
    if matches!(event, 0..=4) {
        super::remap::sift_rs_cd_remap_xact_end_cb(event == 0 || event == 1);
    }
}
extern "C" fn cd_subxact_cb_rs(event: c_int, _my_subid: u32, _parent_subid: u32, _arg: *mut c_void) {
    if event == 2 {
        super::remap::sift_rs_cd_remap_sub_abort_cb();
    }
}
pub(crate) fn sift_cd_pg_remap_init_try() -> Result<&'static sift_abi::HostMemCtx, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(move || {
            let cx =
                (crate::host::bindings().crt.sift_cache_create_context)(c"sift cache f2 col delta remaps".as_ptr());
            (crate::host::bindings().crt.sift_cache_register)(&CD_REMAP_KIND.0);
            sift_f2_invalidator_register(super::remap::sift_rs_cd_remap_inval_cb);
            let _ = (crate::host::bindings().crt.sift_xact_callback)(Some(cd_xact_cb_rs), ptr::null_mut());
            (crate::host::bindings().crt.sift_subxact_callback)(Some(cd_subxact_cb_rs), ptr::null_mut());
            &*cx
        })
    }
}
pub(crate) fn horizon_pinned(rel: &HostRel) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let xid = GetTopFullTransactionIdIfAny().value;
        let target = if xid != 0 { xid } else { xact::next_full_xid() };
        sift_pg_base::pg::pg_try_call(move || (crate::host::bindings().crt.sift_horizon)(rel.as_ptr()).value < target)
    }
}
pub(crate) fn sift_cd_pg_serial_err_try(
    rel: &HostRel,
    recycled: bool,
    part_id: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let rname = rel.name();
    let (msg, hint) = if recycled {
        (
            format!("sift index \"{rname}\": a column delta page was recycled during the scan, retry"),
            Some("Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary."),
        )
    } else {
        (format!("sift index \"{rname}\": column delta anchor of partition {part_id} moved during read, retry"), None)
    };
    let code = crate::f2::storage::tier::policy::pg_errcode(b"40001");
    let m = std::ffi::CString::new(msg).unwrap_or_default();
    let h = hint.map(|s| std::ffi::CString::new(s).unwrap_or_default());
    let mut top = crate::f2::storage::tier::policy::CTierPgOp {
        n0: crate::f2::storage::tier::policy::PG_ERROR,
        n1: code,
        s0: m.as_ptr(),
        s1: h.as_ref().map_or(ptr::null(), |c| c.as_ptr()),
        ..Default::default()
    };
    unsafe { crate::f2::storage::tier::policy::sift_tier_pg_op_try(8, &mut top, err) }
}
