//! Hooks into `sift-ffi`: sys crt osa.

crate::agg_plan_hooks! {
    sys_crt_osa: SysCrtOsaHooks;
    [] safe fn osa_mode_canonical_f8(bits: u64) -> u64;
    [unsafe ] unsafe fn osa_mode_count_run(tbl: *mut core::ffi::c_void, ctx: *mut core::ffi::c_void, cb: sift_pg_core::sys::crt::host_cb::PgOpCb, sid: u32, value: u64, count: i64, kept_out: *mut bool, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [] safe fn osa_mode_countable(typid: u32, collid: u32, coll_deterministic: bool, sortop: u32, lt_opr: u32, gt_opr: u32) -> bool;
    [unsafe ] unsafe fn osa_mode_drop_inner(ptr: *mut core::ffi::c_void);
    [unsafe ] unsafe fn osa_mode_finish_run(tbl: *mut core::ffi::c_void, ctx: *mut core::ffi::c_void, cb: sift_pg_core::sys::crt::host_cb::PgOpCb, nsid: u32, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [] safe fn osa_mode_new_inner(mem_kb: core::ffi::c_int) -> *mut core::ffi::c_void;
    [unsafe ] unsafe fn osa_mode_spill_run(tbl: *mut core::ffi::c_void, ctx: *mut core::ffi::c_void, cb: sift_pg_core::sys::crt::host_cb::PgOpCb, err: *mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus;
    [unsafe ] unsafe fn osa_ship_drop_inner(ptr: *mut core::ffi::c_void);
    [] safe fn osa_ship_new_inner(nsid: u32) -> *mut core::ffi::c_void;
    [unsafe ] unsafe fn osa_ship_note_pair_inner(st: *mut core::ffi::c_void, sid: u32, need_tell_out: *mut bool);
    [unsafe ] unsafe fn osa_ship_pos_get_inner(st: *const core::ffi::c_void, sid: u32, file_out: *mut core::ffi::c_int, off_out: *mut i64, left_out: *mut u64) -> bool;
    [unsafe ] unsafe fn osa_ship_pos_set_inner(st: *mut core::ffi::c_void, sid: u32, file: core::ffi::c_int, off: i64, left: u64, update_left: bool);
    [unsafe ] unsafe fn osa_ship_take_hdr_inner(tail: *const u8, dst_io: *mut u64, nsid_io: *mut u32, sid_out: *mut u32) -> u32;
}
