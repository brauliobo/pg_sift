use super::{CCdScanInfo, CF2KeyRange};
use crate::f2::manifest::col_delta_types::CSiftColDeltaStage;
use crate::f2::storage::abi::structs::{CSiftColSchema, CSiftF2Rel};
use crate::f2::storage::abi::{sift_f2_pg_next_full_xid, sift_f2st_phase_visit};
use crate::f2::storage::compact::runner::pg_try::pg_try_into_err;
use crate::f2::storage::l0::ops::CStageBy;
use crate::host::{sift_cache_create_context, sift_horizon};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::server::GetMemoryChunkSpace;
unsafe extern "C" {
    pub(crate) fn sift_cd_pg_l0_scan_try(
        index: *mut HostRel,
        part_id: u32,
        l0_head: u32,
        on_page: unsafe extern "C" fn(*mut c_void, u32, *const c_char),
        after_page: unsafe extern "C" fn(*mut c_void, u32),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
sift_pg_base::pg_extern! {
    pub(crate) fn sift_cd_pg_xid_status(xid: u32, is_cur: *mut bool, in_prog: *mut bool, did_commit: *mut bool, top_out: *mut u32, open_max_out: *mut c_int);
    pub(crate) fn sift_cd_pg_col_info(rel: *mut HostRel, r_in: *const sift_abi::handles::SiftColRel, attno: c_int, shred_out: *mut *mut c_void, schema_out: *mut *const CSiftColSchema, f_out: *mut *const CSiftF2Rel, json_out: *mut bool);
    pub(crate) fn sift_cd_pg_scan_info(s: *mut sift_abi::HostF2Scan, out: *mut CCdScanInfo);
    pub(crate) fn sift_cd_pg_scan_set_cd(s: *mut sift_abi::HostF2Scan, cd: *mut sift_abi::handles::SiftCdiScan);
    pub(crate) fn sift_cd_pg_stage_fields(st: *mut sift_abi::HostTransactionStage, set_cache: bool, new_cache: *mut c_void, cd_cache_out: *mut *mut c_void, host_stage_out: *mut *const CSiftColDeltaStage, routing_part_id_out: *mut u64);
    pub(crate) fn sift_cd_pg_validate_consts(max_heap_tuples_out: *mut u64, par_worker_out: *mut c_int, tid_kb_out: *mut usize);
    pub(crate) fn sift_cd_pg_diff_env_info(env: *const sift_abi::handles::SiftF2DiffEnv, index_out: *mut *mut sift_abi::HostRel, range_out: *mut *const CF2KeyRange) -> *const CSiftF2Rel;
    pub(crate) fn sift_cd_pg_locate_gate();
    pub(crate) fn sift_cd_pg_moved_gate();
    fn sift_col_options_skip_index(rel: *mut HostRel) -> *const c_char;
    fn sift_col_options_time_slice(rel: *mut HostRel) -> *const c_char;
}
#[inline]
pub unsafe fn sift_cd_pg_mcxt_op(
    op: c_int,
    cx: *mut sift_abi::HostMemCtx,
) -> *mut sift_abi::HostMemCtx {
    unsafe {
        match op {
            0 => sift_pg_base::pg::externs::CurrentMemoryContext,
            1 => sift_pg_base::pg::externs::TopTransactionContext,
            _ => sift_pg_base::pg::mcxt_switch(cx),
        }
    }
}
pub unsafe fn sift_cd_pg_rel_info(
    rel: *mut HostRel,
    loc: *mut CRelFileLocator,
    is_index: *mut bool,
    is_unique: *mut bool,
    nkey_atts: *mut c_int,
    natts: *mut c_int,
    rel_hash: *mut u32,
    in_recovery: *mut bool,
) {
    let layout = sift_pg_base::sys::pg_layout();
    unsafe {
        if !loc.is_null() {
            let base = rel.cast::<u8>();
            (*loc).spc_oid = base.byte_add(layout.relation_spc).cast::<u32>().read();
            (*loc).db_oid = base.byte_add(layout.relation_db).cast::<u32>().read();
            (*loc).rel_number = base.byte_add(layout.relation_number).cast::<u32>().read();
        }
        if !is_index.is_null() {
            *is_index = sift_pg_base::sys::pg_pg_class_relkind(
                sift_pg_base::sys::pg_relation_class(rel.cast()),
            ) == b'i';
        }
        let idx = sift_pg_base::sys::pg_relation_index(rel.cast());
        if !is_unique.is_null() {
            *is_unique = !idx.is_null() && sift_pg_base::sys::pg_pg_index_isunique(idx);
        }
        if !nkey_atts.is_null() {
            *nkey_atts = if idx.is_null() {
                0
            } else {
                c_int::from(sift_pg_base::sys::pg_pg_index_nkeyatts(idx))
            };
        }
        if !natts.is_null() {
            *natts = if idx.is_null() {
                0
            } else {
                c_int::from(sift_pg_base::sys::pg_pg_index_natts(idx))
            };
        }
        if !rel_hash.is_null() {
            *rel_hash = sift_pg_base::pg::externs::sift_f2_rel_hash(rel);
        }
        if !in_recovery.is_null() {
            *in_recovery = sift_pg_base::pg::externs::RecoveryInProgress();
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_cd_pg_top_xid() -> u64 {
    unsafe { sift_pg_base::pg::externs::GetTopFullTransactionIdIfAny() }
}
#[inline]
pub(crate) unsafe fn sift_cd_pg_rel_name(rel: *mut HostRel) -> *const c_char {
    unsafe {
        sift_pg_base::sys::pg_relation_class(rel.cast())
            .byte_add(sift_pg_base::sys::pg_layout().class_name)
            .cast::<c_char>()
    }
}
sift_pg_base::pg_status! {
    pub(crate) fn sift_cd_pg_restore_open_try(index: *mut HostRel, out: *mut *mut c_void);
    pub(crate) fn sift_cd_pg_restore_step_try(rc: *mut c_void, st_arg: *mut sift_abi::HostTransactionStage, new_tid: u64, old_tid: u64, has_old: bool, by: CStageBy);
    pub(crate) fn sift_cd_pg_restore_close_try(rc: *mut c_void);
    pub(crate) fn sift_cd_pg_stage_peek_route(rel: *mut HostRel, st_arg: *mut sift_abi::HostTransactionStage, key_lo: *const u8);
    pub(crate) fn sift_cd_pg_upd_tuple_info(env: *const c_void, oldt: *mut sift_abi::handles::HeapTupleData, newt: *mut sift_abi::handles::HeapTupleData, index_out: *mut *mut sift_abi::HostRel, new_tid_out: *mut u64, all_keys_out: *mut bool, xid_out: *mut u32, cmax_out: *mut u32, is_sub_out: *mut bool);
    pub(crate) fn sift_cd_pg_tmp_open(fd: *mut c_int);
    pub(crate) fn sift_cd_pg_tmp_close(fd: *mut c_int);
    pub(crate) fn sift_cd_pg_tmp_read(fd: c_int, buf: *mut u8, off: i64, nread: *mut i64);
    pub(crate) fn sift_cd_pg_tmp_write(fd: c_int, buf: *mut u8, off: i64);
    pub(crate) fn sift_cd_pg_corrupt_try(rel: *mut HostRel, msg: *const c_char, part_id: u64, has_part: bool);
}
use crate::pg::externs::sift_f2_invalidator_register;
#[inline]
unsafe fn sift_col_rel_private(rel: *mut HostRel, cx: *mut sift_abi::HostMemCtx) -> *const c_void {
    (unsafe { crate::host::sift_col_rel_private(rel, cx) })
        .cast_const()
        .cast()
}
pub use crate::host::sift_col_track_on;
pub(crate) unsafe fn sift_cd_pg_chunk_space(ptr: *mut u8) -> usize {
    if ptr.is_null() {
        0
    } else {
        unsafe { GetMemoryChunkSpace(ptr.cast()) }
    }
}
pub(crate) unsafe fn sift_cd_pg_misc_hook(kind: c_int, tag: c_int, msg: *const c_char) {
    unsafe {
        if kind == 0 {
            if (1..=5).contains(&tag) {
                sift_f2st_phase_visit(90 + tag - 1);
            }
        } else if kind == 1 {
            let mut eb = SiftErrBuf::default();
            pg_try_into_err(&mut eb, move || match tag {
                1 => sift_cd_pg_locate_gate(),
                2 => sift_cd_pg_moved_gate(),
                _ => {}
            });
        } else if kind == 2 && !msg.is_null() {
            let s = CStr::from_ptr(msg).to_string_lossy();
            let _ = crate::f2::storage::tier::policy::pg_ereport(
                crate::f2::storage::tier::policy::PG_DEBUG1,
                0,
                &s,
                None,
            );
        }
    }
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
unsafe extern "C" fn cd_xact_cb_rs(event: c_int, _arg: *mut c_void) {
    if matches!(event, 0..=4) {
        super::remap::sift_rs_cd_remap_xact_end_cb(event == 0 || event == 1);
    }
}
unsafe extern "C" fn cd_subxact_cb_rs(
    event: c_int,
    _my_subid: u32,
    _parent_subid: u32,
    _arg: *mut c_void,
) {
    if event == 2 {
        super::remap::sift_rs_cd_remap_sub_abort_cb();
    }
}
pub(crate) unsafe fn sift_cd_pg_remap_init_try(
    cx_out: *mut *mut sift_abi::HostMemCtx,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        pg_try_into_err(err, move || {
            *cx_out = sift_cache_create_context(c"sift cache f2 col delta remaps".as_ptr());
            crate::host::sift_cache_register(&CD_REMAP_KIND.0);
            sift_f2_invalidator_register(super::remap::sift_rs_cd_remap_inval_cb);
            let _ = crate::host::sift_xact_callback(Some(cd_xact_cb_rs), ptr::null_mut());
            crate::host::sift_subxact_callback(Some(cd_subxact_cb_rs), ptr::null_mut());
        })
    })
}

pub(crate) unsafe fn sift_cd_pg_host_load_info_try(
    rel: *mut HostRel,
    cx: *mut sift_abi::HostMemCtx,
    r_out: *mut *const c_void,
    f_out: *mut *const CSiftF2Rel,
    skip_out: *mut *const c_char,
    tslice_out: *mut *const c_char,
    track_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        pg_try_into_err(err, move || {
            *r_out = sift_col_rel_private(rel, cx);
            *f_out = crate::f2::storage::root::rel::rel::sift_f2_rel(rel);
            *skip_out = sift_col_options_skip_index(rel);
            *tslice_out = sift_col_options_time_slice(rel);
            *track_out = sift_col_track_on(rel);
        })
    })
}
pub(crate) unsafe fn sift_cd_pg_horizon_pinned_try(
    rel: *mut HostRel,
    pinned_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let xid = sift_cd_pg_top_xid();
        let target = if xid != 0 {
            xid
        } else {
            sift_f2_pg_next_full_xid()
        };
        pg_try_into_err(err, move || {
            *pinned_out = sift_horizon(rel).value < target;
        })
    })
}
pub(crate) unsafe fn sift_cd_pg_serial_err_try(
    rel: *mut HostRel,
    recycled: bool,
    part_id: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let rname = unsafe { CStr::from_ptr(sift_cd_pg_rel_name(rel)) }.to_string_lossy();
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
    let code = crate::f2::storage::tier::policy::pg_errcode(b"40001");
    let m = std::ffi::CString::new(msg).unwrap_or_default();
    let h = hint.map(|s| std::ffi::CString::new(s).unwrap_or_default());
    let mut top = sift_pg_base::req!(crate::f2::storage::tier::policy::CTierPgOp; n0: crate::f2::storage::tier::policy::PG_ERROR, n1: code, s0: m.as_ptr(), s1: h.as_ref().map_or(ptr::null(), |c| c.as_ptr()));
    unsafe { crate::f2::storage::tier::policy::sift_tier_pg_op_try(8, &mut top, err) }
}
