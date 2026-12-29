use core::ffi::{c_char, c_int, c_void};
use sift_abi::{HostCallInfo, HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::{externs as pg_externs, server as pg_server};
use sift_pg_base::sys as pg_sys;
pub use sift_pg_core::pg::externs::{sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};

#[inline]
pub unsafe fn pg_try_eb<F: FnOnce()>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    type RawArg = core::ffi::c_void;
    unsafe extern "C" fn tramp<F: FnOnce()>(arg: *mut RawArg) {
        let slot = unsafe { &mut *arg.cast::<Option<F>>() };
        if let Some(func) = slot.take() {
            func();
        }
    }
    let mut slot = Some(f);
    unsafe { pg_externs::sift_host_try_thunk(tramp::<F>, (&raw mut slot).cast(), err) }
}

#[inline]
pub unsafe fn sift_cpg_mcxt_mem_alloc(cx: *mut HostMemCtx) -> usize {
    unsafe { pg_externs::MemoryContextMemAllocated(cx, false) }
}

#[inline]
pub unsafe fn sift_cpg_shared_blks_read() -> i64 {
    unsafe { pg_externs::pgBufferUsage.shared_blks_read }
}

#[inline]
pub unsafe fn sift_cpg_palloc(
    cx: *mut HostMemCtx,
    sz: usize,
    zero: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_eb(err, || {
            let target = if cx.is_null() {
                pg_externs::CurrentMemoryContext
            } else {
                cx
            };
            let bytes = sz.max(1);
            let p = if zero {
                pg_server::MemoryContextAllocZero(target, bytes)
            } else {
                pg_server::MemoryContextAlloc(target, bytes)
            };
            *out = p.cast();
        })
    }
}

#[inline]
pub unsafe fn sift_cpg_strinfo_init(
    s: *mut sift_abi::handles::StringInfoData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_try_eb(err, || pg_externs::initStringInfo(s)) }
}

#[inline]
pub unsafe fn sift_cpg_buffile_create(
    interxact: bool,
    out: *mut *mut sift_abi::HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_try_eb(err, || *out = pg_server::BufFileCreateTemp(interxact)) }
}

#[inline]
pub unsafe fn sift_cpg_buffile_close(
    f: *mut sift_abi::HostBufFile,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if f.is_null() {
        return SiftStatus::Ok;
    }
    unsafe { pg_try_eb(err, || pg_externs::BufFileClose(f)) }
}

#[inline]
pub unsafe fn sift_cpg_buffile_seek(
    f: *mut sift_abi::HostBufFile,
    fileno: c_int,
    off: i64,
    whence: c_int,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_eb(err, || {
            *rc_out = pg_server::BufFileSeek(f, fileno, off, whence);
        })
    }
}

#[inline]
pub unsafe fn sift_cpg_buffile_read_exact(
    f: *mut sift_abi::HostBufFile,
    dst: *mut u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_try_eb(err, || pg_server::BufFileReadExact(f, dst, len)) }
}

#[inline]
pub unsafe fn sift_cpg_rel_name(rel: *mut HostRel) -> *const c_char {
    unsafe {
        let cls = pg_sys::pg_relation_class(rel.cast());
        cls.byte_add(pg_sys::pg_layout().class_name).cast()
    }
}

#[inline]
pub unsafe fn sift_cpg_srf_init(
    fcinfo: *mut HostCallInfo,
    out: *mut *mut sift_abi::handles::ReturnSetInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_eb(err, || {
            pg_server::InitMaterializedSRF(fcinfo, 0);
            *out = pg_sys::pg_fcinfo_resultinfo(fcinfo.cast()).cast();
        })
    }
}

#[inline]
pub unsafe fn sift_cpg_cstr_to_text(
    s: *const c_char,
    len: c_int,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_eb(err, || {
            *out = pg_server::cstring_to_text_with_len(s, len) as usize;
        })
    }
}

#[inline]
pub unsafe fn sift_cpg_f8_datum(v: f64) -> usize {
    v.to_bits() as usize
}

#[inline]
pub unsafe fn sift_cpg_rel_open(
    oid: u32,
    mode: c_int,
    out: *mut *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_try_eb(err, || *out = pg_server::relation_open(oid, mode)) }
}

#[inline]
pub unsafe fn sift_cpg_table_open(
    oid: u32,
    mode: c_int,
    out: *mut *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_try_eb(err, || *out = pg_server::table_open(oid, mode)) }
}

#[inline]
pub unsafe fn sift_cpg_index_open(
    oid: u32,
    mode: c_int,
    out: *mut *mut HostRel,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_try_eb(err, || *out = pg_server::index_open(oid, mode)) }
}

#[inline]
pub unsafe fn sift_cpg_rel_indrelid(rel: *mut HostRel) -> u32 {
    unsafe { pg_sys::pg_pg_index_indrelid(pg_sys::pg_relation_index(rel.cast())) }
}

#[inline]
pub unsafe fn sift_cpg_rel_kind(rel: *mut HostRel) -> c_char {
    unsafe { pg_sys::pg_pg_class_relkind(pg_sys::pg_relation_class(rel.cast())) as c_char }
}

#[inline]
pub unsafe fn sift_cpg_rel_nblocks(
    rel: *mut HostRel,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_eb(err, || {
            *out = pg_server::RelationGetNumberOfBlocksInFork(rel, 0);
        })
    }
}

#[inline]
pub unsafe fn sift_cpg_active_snap(
    out: *mut *mut sift_abi::HostSnap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { pg_try_eb(err, || *out = pg_server::GetActiveSnapshot()) }
}

#[inline]
pub unsafe fn sift_cpg_cur_xid(out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg_try_eb(err, || *out = pg_externs::GetCurrentTransactionId()) }
}

#[inline]
pub unsafe fn sift_cpg_cur_cid(used: bool, out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { pg_try_eb(err, || *out = pg_externs::GetCurrentCommandId(used)) }
}

#[inline]
pub unsafe fn sift_cpg_nargs(fcinfo: *mut HostCallInfo) -> c_int {
    unsafe { pg_sys::pg_fcinfo_nargs(fcinfo.cast()) as c_int }
}

#[inline]
pub unsafe fn sift_cpg_fn_extra(fcinfo: *mut HostCallInfo) -> *mut c_void {
    unsafe { pg_sys::pg_fmgr_extra(pg_sys::pg_fcinfo_flinfo(fcinfo.cast())).cast() }
}

#[inline]
pub unsafe fn sift_cpg_set_fn_extra(fcinfo: *mut HostCallInfo, p: *mut c_void) {
    unsafe { pg_sys::pg_set_fmgr_extra(pg_sys::pg_fcinfo_flinfo(fcinfo.cast()), p.cast()) }
}

#[inline]
pub unsafe fn sift_cpg_fn_mcxt(fcinfo: *mut HostCallInfo) -> *mut HostMemCtx {
    unsafe { pg_sys::pg_fmgr_mcxt(pg_sys::pg_fcinfo_flinfo(fcinfo.cast())) }
}

#[inline]
pub unsafe fn sift_cpg_get_atttype(relid: u32, att: i16) -> u32 {
    unsafe { pg_externs::get_atttype(relid, att) }
}

#[inline]
pub unsafe fn sift_cpg_get_attnum(relid: u32, name: *const c_char) -> i16 {
    unsafe { pg_externs::get_attnum(relid, name) }
}

#[inline]
pub unsafe fn sift_cpg_slot_create(
    heap: *mut HostRel,
    out: *mut *mut sift_abi::HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_try_eb(err, || {
            *out = pg_server::table_slot_create(heap, core::ptr::null_mut());
        })
    }
}

#[inline]
pub unsafe fn sift_cpg_slot_drop(slot: *mut sift_abi::HostSlot) {
    if !slot.is_null() {
        unsafe { pg_server::ExecDropSingleTupleTableSlot(slot) };
    }
}
#[inline]
pub unsafe fn palloc_cur<T>(
    n: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut T, SiftStatus> {
    let mut ptr = core::ptr::null_mut();
    let st = unsafe {
        sift_cpg_palloc(
            sift_cpg_mcxt_current(),
            n * core::mem::size_of::<T>(),
            zero,
            &mut ptr,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(ptr.cast())
    }
}
#[inline]
pub unsafe fn cstr_to_text_z(
    s: *const c_char,
    out: *mut usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let len = if s.is_null() {
            0
        } else {
            core::ffi::CStr::from_ptr(s).to_bytes().len() as i32
        };
        sift_cpg_cstr_to_text(if s.is_null() { c"".as_ptr() } else { s }, len, out, err)
    }
}
#[cfg(feature = "testing")]
unsafe extern "C" {
    pub fn sift_col_test_inval(idx: *mut HostRel);
}
pub use sift_pg_base::pg::mcxt::{
    mcxt_current as sift_cpg_mcxt_current, mcxt_switch as sift_cpg_mcxt_switch,
};
unsafe extern "C" {
    pub fn sift_cpg_mcxt_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        small: bool,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "MemoryContextMemAllocated"]
    pub fn sift_cpg_mcxt_mem_alloc_rec(cx: *mut HostMemCtx, recurse: bool) -> usize;
    pub fn sift_cpg_mem_assert(
        tag: *const c_char,
        cx: *mut HostMemCtx,
        budget: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_ereport_msg(
        elevel: c_int,
        msg: *const c_char,
        detail: *const c_char,
        hint: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_store_new_gen(
        index: *mut HostRel,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_store_imm_extents(
        index: *mut HostRel,
        e: *const crate::host::types::agg::SiftSegEntry,
        next_out: *mut c_int,
        out: *mut *mut sift_pg_core::sys::root::extent::SiftExtent,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_wt_release(
        wt: *mut c_void,
        rel: *const sift_pg_core::sys::root::extent::SiftExtent,
        nrel: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "sift_pg_pfree_if"]
    pub fn sift_cpg_pfree(p: *mut c_void);
    pub fn sift_cpg_strinfo_enlarge(
        s: *mut sift_abi::handles::StringInfoData,
        needed: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_buffile_tell(f: *mut sift_abi::HostBufFile, fileno: *mut c_int, off: *mut i64);
    pub fn sift_cpg_buffile_read_maybe_eof(
        f: *mut sift_abi::HostBufFile,
        dst: *mut u8,
        len: usize,
        eof_ok: bool,
        got_out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_mcxt_register_drop(
        cx: *mut HostMemCtx,
        ptr: *mut c_void,
        drop_fn: unsafe extern "C" fn(*mut c_void),
        slot_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_mcxt_disarm_drop(slot: *mut sift_abi::HostSlot);
    pub fn sift_cpg_rel_oid(rel: *mut HostRel) -> u32;
    #[link_name = "sift_pg_check_interrupts"]
    pub fn sift_cpg_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_lock_page(
        rel: *mut HostRel,
        blk: u32,
        mode: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "UnlockPage"]
    pub fn sift_cpg_unlock_page(rel: *mut HostRel, blk: u32, mode: c_int);
    pub fn sift_cpg_srf_put(
        rsi: *mut sift_abi::handles::ReturnSetInfo,
        vals: *const usize,
        nulls: *const bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_tuple_form_datum(
        fcinfo: *mut HostCallInfo,
        vals: *const usize,
        nulls: *const bool,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_tid_datum(
        blk: u32,
        off: u16,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_int4_array_datum(
        vals: *const i32,
        n: c_int,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_arg_isnull(fcinfo: *mut HostCallInfo, i: c_int) -> bool;
    pub fn sift_cpg_arg_oid(fcinfo: *mut HostCallInfo, i: c_int) -> u32;
    pub fn sift_cpg_arg_i32(fcinfo: *mut HostCallInfo, i: c_int) -> i32;
    pub fn sift_cpg_arg_i64(fcinfo: *mut HostCallInfo, i: c_int) -> i64;
    pub fn sift_cpg_arg_bool(fcinfo: *mut HostCallInfo, i: c_int) -> bool;
    pub fn sift_cpg_arg_f64(fcinfo: *mut HostCallInfo, i: c_int) -> f64;
    pub fn sift_cpg_arg_cstr(
        fcinfo: *mut HostCallInfo,
        i: c_int,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_arg_text(
        fcinfo: *mut HostCallInfo,
        i: c_int,
        ptr_out: *mut *const c_char,
        len_out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_get_attname(
        relid: u32,
        att: i16,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "relation_close"]
    pub fn sift_cpg_rel_close(rel: *mut HostRel, mode: c_int);
    #[link_name = "table_close"]
    pub fn sift_cpg_table_close(rel: *mut HostRel, mode: c_int);
    #[link_name = "index_close"]
    pub fn sift_cpg_index_close(rel: *mut HostRel, mode: c_int);
    pub fn sift_cpg_rel_must_exist(oid: u32, out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_col_open_index(
        oid: u32,
        mode: c_int,
        out: *mut *mut HostRel,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_maint_lock(
        rel: *mut HostRel,
        wait: bool,
        out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_maint_unlock(rel: *mut HostRel, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_xact_snap(
        out: *mut *mut sift_abi::HostSnap,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    #[link_name = "GetCurrentTimestamp"]
    pub fn sift_cpg_now_ts() -> i64;
    pub fn sift_cpg_dir_read(
        rel: *mut HostRel,
        snap_out: *mut *mut sift_abi::handles::SiftDirSnapshot,
        segs_out: *mut *mut crate::host::types::agg::SiftSegEntry,
        nsegs_out: *mut c_int,
        ver_out: *mut u64,
        meta_out: *mut *mut sift_abi::handles::SiftMetaPageData,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_dir_free(snap: *mut sift_abi::handles::SiftDirSnapshot);
    pub fn sift_cpg_result_row(
        fcinfo: *mut HostCallInfo,
        vals: *const usize,
        nulls: *const bool,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_arg_xid(fcinfo: *mut HostCallInfo, i: c_int) -> u32;
    pub fn sift_cpg_arg_tid(fcinfo: *mut HostCallInfo, i: c_int, blk: *mut u32, off: *mut u16);
    pub fn sift_cpg_arg_type(fcinfo: *mut HostCallInfo, i: c_int) -> u32;
    pub fn sift_cpg_arg_i64_array(
        fcinfo: *mut HostCallInfo,
        i: c_int,
        vals_out: *mut *mut usize,
        nulls_out: *mut *mut bool,
        n_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_int8_array_datum(
        vals: *const i64,
        n: c_int,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_mem_budget(kind: c_int, npart: c_int, div: c_int) -> usize;
    pub fn sift_cpg_wt_begin(
        index: *mut HostRel,
        mode: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_wt_expect(wt: *mut c_void, bytes: u64);
    pub fn sift_cpg_wt_finish(wt: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_log_maint(
        index: *mut HostRel,
        what: *const c_char,
        start: i64,
        rows: i64,
        bytes: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_xid_state(xid: u32) -> c_int;
    pub fn sift_cpg_tomb_find_seg(
        snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    ) -> *const crate::host::types::agg::SiftSegEntry;
    pub fn sift_cpg_tomb_append(
        rel: *mut HostRel,
        log: *mut sift_abi::handles::SiftTombLog,
        key: u64,
        xid: u32,
        cid: u32,
        kind: u8,
        flags: u16,
        val: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_tomb_set_chan(
        rel: *mut HostRel,
        log: *mut sift_abi::handles::SiftTombLog,
        ch: *const sift_abi::handles::SiftTombChan,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub use crate::pg::externs::{sift_host_buffile_read_exact, sift_host_buffile_write};
pub unsafe fn register_box_drop<T>(
    cx: *mut HostMemCtx,
    raw: *mut T,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut c_void, sift_host::SiftError> {
    unsafe {
        let mut slot = core::ptr::null_mut();
        let res = sift_pg_base::host_result!(sift_cpg_mcxt_register_drop(
            cx,
            raw.cast(),
            drop_fn,
            &mut slot
        ));
        if res.is_err() {
            drop(Box::from_raw(raw));
        }
        res.map(|()| slot)
    }
}
pub(crate) unsafe fn init_srf(
    fcinfo: *mut HostCallInfo,
) -> Result<*mut sift_abi::handles::ReturnSetInfo, sift_host::SiftError> {
    sift_pg_base::guard::host_out(core::ptr::null_mut(), |output, eb| unsafe {
        sift_cpg_srf_init(fcinfo, output, eb)
    })
}
