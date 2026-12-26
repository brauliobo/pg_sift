//! Shared thin PostgreSQL C-API leaf primitives (`src/host_pg/col_pg_prim.c` + `primitives.c`).

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

/// Generic op-code call frame shared between Rust drivers and thin C `SIFT_HOST_TRY` leaf dispatchers.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CpgCall {
    pub p: [*mut c_void; 6],
    pub i: [i64; 6],
    pub u: [u64; 6],
    pub d: [f64; 2],
    pub b: [bool; 4],
}

impl Default for CpgCall {
    fn default() -> Self {
        Self {
            p: [core::ptr::null_mut(); 6],
            i: [0; 6],
            u: [0; 6],
            d: [0.0; 2],
            b: [false; 4],
        }
    }
}

impl CpgCall {
    #[inline]
    pub(crate) fn with_i0(w: i64) -> Self {
        let mut c = Self::default();
        c.i[0] = w;
        c
    }
    #[inline]
    pub(crate) fn p(mut self, idx: usize, v: *mut c_void) -> Self {
        self.p[idx] = v;
        self
    }
    #[inline]
    pub(crate) fn i(mut self, idx: usize, v: i64) -> Self {
        self.i[idx] = v;
        self
    }
    #[inline]
    pub(crate) fn u(mut self, idx: usize, v: u64) -> Self {
        self.u[idx] = v;
        self
    }
    #[inline]
    pub(crate) fn b(mut self, idx: usize, v: bool) -> Self {
        self.b[idx] = v;
        self
    }
    #[inline]
    pub(crate) unsafe fn call(
        mut self,
        f: unsafe extern "C" fn(i32, *mut CpgCall, *mut SiftErrBuf) -> SiftStatus,
        op: i32,
        err: *mut SiftErrBuf,
    ) -> Result<Self, SiftStatus> {
        let st = unsafe { f(op, &mut self, err) };
        if st == SiftStatus::Ok {
            Ok(self)
        } else {
            Err(st)
        }
    }
}

/// Invokes a C `SIFT_HOST_TRY` op-code dispatcher and propagates any PG error.
#[inline]
pub(crate) fn cpg_call(
    f: unsafe extern "C" fn(i32, *mut CpgCall, *mut SiftErrBuf) -> SiftStatus,
    op: i32,
    c: &mut CpgCall,
) -> Result<(), sift_host::SiftError> {
    crate::guard::host_try(|eb| unsafe { f(op, c, eb) })
}

/// Allocates `n` elements of `T` in `CurrentMemoryContext` via `sift_cpg_palloc`.
#[inline]
pub(crate) unsafe fn palloc_cur<T>(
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

/// Allocates `bytes` in `CurrentMemoryContext` via `sift_cpg_palloc`.
#[inline]
pub(crate) unsafe fn palloc_bytes_cur(
    bytes: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut ptr = core::ptr::null_mut();
    let st = unsafe { sift_cpg_palloc(sift_cpg_mcxt_current(), bytes, zero, &mut ptr, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(ptr)
    }
}

/// Opens a relation via `sift_cpg_table_open`, returning `Result<*mut c_void, SiftStatus>`.
#[inline]
pub(crate) unsafe fn table_open_st(
    oid: u32,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut rel = core::ptr::null_mut();
    let st = unsafe { sift_cpg_table_open(oid, mode, &mut rel, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(rel)
    }
}

/// Converts a NUL-terminated C string into a PostgreSQL `text` Datum via `sift_cpg_cstr_to_text`.
#[inline]
pub(crate) unsafe fn cstr_to_text_z(
    s: *const c_char,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let len = if s.is_null() {
        0
    } else {
        unsafe { core::ffi::CStr::from_ptr(s) }.to_bytes().len() as c_int
    };
    unsafe { sift_cpg_cstr_to_text(if s.is_null() { c"".as_ptr() } else { s }, len, out, err) }
}

/// Opens an index via `sift_cpg_index_open`, returning `Result<*mut c_void, SiftStatus>`.
#[inline]
pub(crate) unsafe fn index_open_st(
    oid: u32,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut c_void, SiftStatus> {
    let mut rel = core::ptr::null_mut();
    let st = unsafe { sift_cpg_index_open(oid, mode, &mut rel, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(rel)
    }
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    pub(crate) fn sift_col_test_inval(idx: *mut c_void);
}

#[allow(dead_code)]
unsafe extern "C" {
    pub fn sift_host_pg_mcxt_reset(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_host_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_host_pg_buffile_write(
        f: *mut c_void,
        data: *const c_void,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_host_pg_buffile_read(
        f: *mut c_void,
        dst: *mut c_void,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_cpg_mcxt_create(
        parent: *mut HostMemCtx,
        name: *const c_char,
        small: bool,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx;
    pub fn sift_cpg_mcxt_current() -> *mut HostMemCtx;
    pub fn sift_cpg_mcxt_mem_alloc(cx: *mut HostMemCtx) -> usize;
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
        index: *mut c_void,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_store_imm_extents(
        index: *mut c_void,
        e: *const crate::flip1_bm25::SiftSegEntry,
        next_out: *mut c_int,
        out: *mut *mut crate::flip7_core_root::extent::SiftExtent,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_wt_release(
        wt: *mut c_void,
        rel: *const crate::flip7_core_root::extent::SiftExtent,
        nrel: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_shared_blks_read() -> i64;
    pub fn sift_cpg_palloc(
        cx: *mut HostMemCtx,
        sz: usize,
        zero: bool,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_pfree(p: *mut c_void);
    pub fn sift_cpg_strinfo_init(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_strinfo_enlarge(
        s: *mut c_void,
        needed: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;

    pub fn sift_cpg_buffile_create(
        interxact: bool,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_buffile_close(f: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_buffile_tell(f: *mut c_void, fileno: *mut c_int, off: *mut i64);
    pub fn sift_cpg_buffile_seek(
        f: *mut c_void,
        fileno: c_int,
        off: i64,
        whence: c_int,
        rc_out: *mut c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_buffile_read_exact(
        f: *mut c_void,
        dst: *mut c_void,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_buffile_read_maybe_eof(
        f: *mut c_void,
        dst: *mut c_void,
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
    pub fn sift_cpg_mcxt_disarm_drop(slot: *mut c_void);

    pub fn sift_cpg_rel_oid(rel: *mut c_void) -> u32;
    pub fn sift_cpg_rel_name(rel: *mut c_void) -> *const c_char;
    pub fn sift_cpg_check_interrupts(err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_lock_page(
        rel: *mut c_void,
        blk: u32,
        mode: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_unlock_page(rel: *mut c_void, blk: u32, mode: c_int);

    pub fn sift_cpg_srf_init(
        fcinfo: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_srf_put(
        rsi: *mut c_void,
        vals: *const usize,
        nulls: *const bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_cstr_to_text(
        s: *const c_char,
        len: c_int,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_tuple_form_datum(
        fcinfo: *mut c_void,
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
    pub fn sift_cpg_f8_datum(v: f64) -> usize;
    pub fn sift_cpg_arg_isnull(fcinfo: *mut c_void, i: c_int) -> bool;
    pub fn sift_cpg_arg_oid(fcinfo: *mut c_void, i: c_int) -> u32;
    pub fn sift_cpg_arg_i32(fcinfo: *mut c_void, i: c_int) -> i32;
    pub fn sift_cpg_arg_i64(fcinfo: *mut c_void, i: c_int) -> i64;
    pub fn sift_cpg_arg_bool(fcinfo: *mut c_void, i: c_int) -> bool;
    pub fn sift_cpg_arg_f64(fcinfo: *mut c_void, i: c_int) -> f64;
    pub fn sift_cpg_arg_cstr(
        fcinfo: *mut c_void,
        i: c_int,
        out: *mut *mut c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_arg_text(
        fcinfo: *mut c_void,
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
    pub fn sift_cpg_rel_open(
        oid: u32,
        mode: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_rel_close(rel: *mut c_void, mode: c_int);
    pub fn sift_cpg_table_open(
        oid: u32,
        mode: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_table_close(rel: *mut c_void, mode: c_int);
    pub fn sift_cpg_index_open(
        oid: u32,
        mode: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_index_close(rel: *mut c_void, mode: c_int);
    pub fn sift_cpg_rel_must_exist(oid: u32, out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_col_open_index(
        oid: u32,
        mode: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_rel_indrelid(rel: *mut c_void) -> u32;
    pub fn sift_cpg_rel_kind(rel: *mut c_void) -> c_char;
    pub fn sift_cpg_rel_nblocks(
        rel: *mut c_void,
        out: *mut u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_maint_lock(rel: *mut c_void, excl: bool, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_maint_unlock(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_active_snap(out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_xact_snap(out: *mut *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_now_ts() -> i64;
    pub fn sift_cpg_cur_xid(out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_cur_cid(used: bool, out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_dir_read(
        rel: *mut c_void,
        snap_out: *mut *mut c_void,
        segs_out: *mut *mut crate::flip1_bm25::SiftSegEntry,
        nsegs_out: *mut c_int,
        ver_out: *mut u64,
        meta_out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_dir_free(snap: *mut c_void);
    pub fn sift_cpg_result_row(
        fcinfo: *mut c_void,
        vals: *const usize,
        nulls: *const bool,
        out: *mut usize,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_arg_xid(fcinfo: *mut c_void, i: c_int) -> u32;
    pub fn sift_cpg_arg_tid(fcinfo: *mut c_void, i: c_int, blk: *mut u32, off: *mut u16);
    pub fn sift_cpg_arg_type(fcinfo: *mut c_void, i: c_int) -> u32;
    pub fn sift_cpg_nargs(fcinfo: *mut c_void) -> c_int;
    pub fn sift_cpg_fn_extra(fcinfo: *mut c_void) -> *mut c_void;
    pub fn sift_cpg_set_fn_extra(fcinfo: *mut c_void, p: *mut c_void);
    pub fn sift_cpg_fn_mcxt(fcinfo: *mut c_void) -> *mut HostMemCtx;
    pub fn sift_cpg_arg_i64_array(
        fcinfo: *mut c_void,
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
    pub fn sift_cpg_get_attnum(relid: u32, name: *const c_char) -> i16;
    pub fn sift_cpg_slot_create(
        heap: *mut c_void,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_slot_drop(slot: *mut c_void);
    pub fn sift_cpg_mem_budget(kind: c_int, npart: c_int, div: c_int) -> usize;
    pub fn sift_cpg_wt_begin(
        index: *mut c_void,
        mode: c_int,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_wt_expect(wt: *mut c_void, bytes: u64);
    pub fn sift_cpg_wt_finish(wt: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
    pub fn sift_cpg_log_maint(
        index: *mut c_void,
        what: *const c_char,
        start: i64,
        rows: i64,
        bytes: i64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_xid_state(xid: u32) -> c_int;
    pub fn sift_cpg_tomb_find_seg(snap: *const c_void) -> *const crate::flip1_bm25::SiftSegEntry;
    pub fn sift_cpg_tomb_append(
        rel: *mut c_void,
        log: *mut c_void,
        key: u64,
        xid: u32,
        cid: u32,
        kind: u8,
        flags: u16,
        val: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub fn sift_cpg_tomb_set_chan(
        rel: *mut c_void,
        log: *mut c_void,
        ch: *const c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Registers a Rust `Box::into_raw` pointer for cleanup when `cx` resets/deletes.
///
/// # Safety
/// `cx` must be a valid PG `MemoryContext` (or null for `CurrentMemoryContext`),
/// `raw` must come from `Box::into_raw`, and `drop_fn` must free it via `Box::from_raw`.
pub unsafe fn register_box_drop<T>(
    cx: *mut HostMemCtx,
    raw: *mut T,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut c_void, sift_host::SiftError> {
    let mut slot: *mut c_void = core::ptr::null_mut();
    let res = crate::guard::host_try(|eb| unsafe {
        sift_cpg_mcxt_register_drop(cx, raw.cast(), drop_fn, &mut slot, eb)
    });
    if res.is_err() {
        // SAFETY: registration failed so PG will never invoke `drop_fn`; reclaim box now.
        unsafe { drop(Box::from_raw(raw)) };
    }
    res.map(|()| slot)
}
