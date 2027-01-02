use crate::admin::NOTES_MAX;
use crate::host::types::{
    CArena, CArenaErr, CArenaScope, CAuxBudget, CCTest, CChunk, CChunkOpts, CColIn, CColPred, CColPromo, CGranuleDesc,
    CGranulePartDict, CGranuleView, CPartBuf, CPartDicts, CPromoPrefix, CR3ColDef, CSecInput, CSiftPart, CStrMemo,
    CTidHashBuild, CZone,
};
use crate::leaves::Handle;
use core::cell::Cell;
use core::ffi::{c_char, c_int};
use core::ptr;
#[cfg(feature = "testing")]
use core::sync::atomic::{AtomicU64, Ordering};
use sift_abi::handles::{SiftCc, SiftColStatsBuilder, SiftDictEnc, SiftFfiFrame, SiftFsst, SiftPart, ZstdDDict};
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::pg::shmem::SpinLock;
use sift_pg_core::abi::{CStringInfoData, SiftChunkRef as CChunkRef};
use sift_pg_core::sys::runtime::arena::{
    CSiftScope, SIFT_ERR_CORRUPT, SIFT_ERR_INVALID_PARAM, SIFT_ERR_LIMIT, SIFT_ERR_RANGE, SIFT_ERR_UNSUPPORTED,
    sift_util_scope_get,
};
use sift_pg_sys::pg;

type ConstHandle = *const core::ffi::c_void;

const NOTES_NAME: *const c_char = c"sift_shm_notes_1".as_ptr();
const DSM_NAME_LEN: usize = 40;
const NOTE_STRIDE: usize = DSM_NAME_LEN + 200;
const SIFT_SB_MIN: usize = 1024;
const SIFT_PAGE_DATA_OFFSET: usize = 24;
const SIFT_PT_DATA: c_int = 4;
const SIFT_F2_FMT_2_4: u64 = 4;
const SIFT_ZONE_NONE: u32 = 1;
const SIFT_MANIFEST_TIME_COLS: usize = 2;
const SIFT_PART_FLAG_HAS_TIME0: u32 = 128;
const SIFT_COLT_DATE: u8 = 5;
const GRAN_ERR_ARENA_FULL: c_int = 6;
const GRAN_ERR_SERIAL: c_int = 7;
const GRAN_ERR_WORK_MEM: c_int = 8;

#[repr(C)]
struct ShmNotesBody {
    n: c_int,
    note: [[u8; NOTE_STRIDE]; NOTES_MAX],
}
type ShmNotes = SpinLock<ShmNotesBody>;

#[repr(C)]
struct R3PgMemo {
    gone: pg::MemoryContextCallback,
    m: CStrMemo,
}

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_granule_dir_loads: AtomicU64 = AtomicU64::new(0);

#[cfg(feature = "testing")]
const CFSTAT_COUNT: usize = 9;
#[cfg(feature = "testing")]
#[repr(C)]
struct R3CfiltShm {
    v: [AtomicU64; CFSTAT_COUNT],
}

sift_pg_base::pg_backend_local! {
    static R3_MEMO_ACTIVE: Cell<*mut R3PgMemo> = const { Cell::new(ptr::null_mut()) };
    #[cfg(feature = "testing")]
    static R3_CFILT_SHM: Cell<*mut R3CfiltShm> = const { Cell::new(ptr::null_mut()) };
    #[cfg(feature = "testing")]
    static R3_CFILT_SHM_TRIED: Cell<bool> = const { Cell::new(false) };
}

#[repr(C)]
struct SiftBlockReqC {
    blkno: pg::BlockNumber,
    logical_page: u32,
    slice_first: u32,
    slice_count: u16,
    tag: u16,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SiftCopySliceC {
    page_off: u16,
    len: u16,
    dst_off: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct SiftIoBufMetaC {
    req_idx: u32,
    blkno: pg::BlockNumber,
}

#[repr(C)]
struct R3VisitStreamCtx {
    reqs: *const SiftBlockReqC,
    nreqs: u32,
    cursor: u32,
}

unsafe extern "C" {
    fn sift_gran_try_call(thunk: sift_pg_base::callback::HostCallback, arg: Handle, err: *mut SiftErrBuf)
    -> SiftStatus;
    fn sift_dsm_try(name: *const c_char, size: usize, init: Option<unsafe extern "C" fn(Handle, Handle)>) -> Handle;
    fn sift_throw(code: c_int, hint: *const c_char, fmt: *const c_char, ...) -> !;
    fn sift_page_expect(rel: *mut HostRel, page: ConstHandle, blkno: u32, pt: c_int, part_gen: u64, part_id: u32);
    fn sift_fsst_encode_table(t: *const SiftFsst, out: *mut u8, cap: u32) -> u32;
    fn sift_aux_charge(b: *mut CAuxBudget, bytes: u64) -> bool;
    fn sift_cc_encode_strs(raw: Handle, off: Handle, bytes: Handle, cnt: u32, pol: Handle, ddict: ConstHandle);
    fn sift_col_meta_preagg_extrema(rel: *mut HostRel) -> bool;
    fn sift_col_stats_begin(nc: u16) -> *mut SiftColStatsBuilder;
    fn sift_daymask_add_granule(dm: Handle, col: *const CColIn, cnt: c_int);
    fn sift_derived_list_add(
        dl: Handle,
        g: c_int,
        gcols: *const CColIn,
        cnt: c_int,
        dicts: *const ConstHandle,
        gran_len: u64,
        out: Handle,
    );
    fn sift_derived_list_begin(
        rel: *mut HostRel,
        nc: c_int,
        decl: ConstHandle,
        derived: Handle,
        share: Handle,
        rows: ConstHandle,
    ) -> Handle;
    fn sift_derived_list_finish(dl: Handle, ng: c_int, out_extra: Handle, len_out: *mut u64) -> Handle;
    fn sift_f2_col_stats_finish(cs: Handle, nc: c_int, dicts: ConstHandle, ng: c_int, len_out: *mut u64) -> Handle;
    fn sift_f2_col_stats_granule(
        cs: *mut SiftColStatsBuilder,
        col_idx: c_int,
        col: *const CColIn,
        nv: c_int,
        nnull: u32,
        cref: *const CChunkRef,
        dict: *const SiftDictEnc,
    );
    fn sift_f2_mstats_granule(ms: Handle, gcols: *const CColIn, nc: c_int, cnt: c_int);
    fn sift_meta_resolve_minor(rel: *mut HostRel) -> u16;
    fn sift_mstats_begin(nc: u16) -> Handle;
    fn sift_mstats_finish(ms: Handle, ng: u32, nrows: u64, len_out: *mut u64) -> Handle;
    fn sift_part_agg_totals_add_granule(at: Handle, g: u32, cnt: c_int, nc: c_int, gcols: *const CColIn);
    fn sift_part_agg_totals_begin(nc: c_int, cols: *const CColIn, flags: u32) -> Handle;
    fn sift_part_agg_totals_finish(at: Handle, ng: u32, len_out: *mut u64) -> Handle;
    fn sift_preagg_v2_add_granule(
        pa: Handle,
        g: c_int,
        cols: Handle,
        nrows: c_int,
        dicts: Handle,
        gran_len: u64,
    ) -> bool;
    fn sift_preagg_v2_begin(plan: ConstHandle, ng: c_int, budget: Handle) -> Handle;
    fn sift_preagg_v2_plan(
        rows: ConstHandle,
        dicts: *const ConstHandle,
        gstart: *const c_int,
        ng: c_int,
        plan: Handle,
    ) -> bool;
    fn sift_promo_infer(col: *const CColIn, nrows: c_int, dict: *const SiftDictEnc, out: *mut CColPromo) -> bool;
    fn sift_promo_zone(promo: *const CColPromo, col: *const CColIn, cnt: c_int, z: *mut CZone);
    fn sift_range_zone_types(rel: *mut HostRel, rows: ConstHandle) -> *const u32;
    fn sift_xid_to_fxid(xid: u32) -> pg::FullTransactionId;
    #[cfg(feature = "testing")]
    static sift_test_io_read_stream: bool;
    #[cfg(feature = "testing")]
    static mut sift_exec_dict_stats: sift_host::agg_abi_types::CSiftExecDictStats;
    static mut sift_scope: *mut CSiftScope;
    static sift_vtbl_core_host: [ConstHandle; 127];
    static sift_vtbl_colz: [ConstHandle; 5];
    static sift_vtbl_runtime_host: [ConstHandle; 64];
    static sift_vtbl_runtime_csys: [ConstHandle; 8];
    static sift_vtbl_runtime_runtime: [ConstHandle; 8];
    static sift_vtbl_f1_host: [ConstHandle; 16];
    static sift_vtbl_f2_agg_host: [ConstHandle; 40];
    static sift_vtbl_f2_storage_host: [ConstHandle; 15];
    static sift_vtbl_f2_storage_host_pg: [ConstHandle; 300];
    static sift_vtbl_f2_storage_storage_root: [ConstHandle; 14];
    static sift_vtbl_f2_storage_storage_root_rel: [ConstHandle; 21];
    #[cfg(feature = "testing")]
    static sift_vtbl_f2_storage_host_pg_testing: [ConstHandle; 8];
}

#[inline]
unsafe fn vtbl_fn<F: Copy>(tbl: *const ConstHandle, idx: usize) -> F {
    // SAFETY: `idx` is a verified index into the C-ABI `FnTable` static.
    unsafe { *tbl.add(idx).cast::<F>() }
}

#[inline]
fn read_u32_ne(b: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
fn read_i64_ne(b: &[u8], off: usize) -> i64 {
    i64::from_ne_bytes([b[off], b[off + 1], b[off + 2], b[off + 3], b[off + 4], b[off + 5], b[off + 6], b[off + 7]])
}

macro_rules! vtbl_call {
    ($tbl:ident, $idx:expr, ($($arg:expr => $ty:ty),* $(,)?) -> $ret:ty) => {{
        let f: extern "C" fn($($ty),*) -> $ret = vtbl_fn($tbl.as_ptr(), $idx);
        f($($arg),*)
    }};
    ($tbl:ident, $idx:expr, ($($arg:expr => $ty:ty),* $(,)?)) => {{
        let f: extern "C" fn($($ty),*) = vtbl_fn($tbl.as_ptr(), $idx);
        f($($arg),*)
    }};
}

macro_rules! extern_c_fns {
    ($(
        $(#[$meta:meta])*
        $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;
    )*) => {
        $(
            $(#[$meta])*
            $vis extern "C" fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: C-ABI callback/export; caller guarantees pointer validity per contract.
                unsafe { $body }
            }
        )*
    };
}

#[inline]
unsafe fn gran_try_eb<F: FnOnce()>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    // SAFETY: `sift_gran_try_call` runs the trampoline once inside `SiftScope` or `PG_TRY`.
    unsafe { sift_pg_base::guard::try_in_frame(sift_gran_try_call, err, f, |st| st) }.err().unwrap_or(SiftStatus::Ok)
}

macro_rules! gran_try_fns {
    ($($vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) => $body:expr;)*) => {
        $(
            #[inline]
            #[allow(unused_braces)]
            $vis unsafe fn $name($($arg: $ty,)* err: *mut SiftErrBuf) -> SiftStatus {
                unsafe { gran_try_eb(err, || { $body; }) }
            }
        )*
    };
}

macro_rules! extern_c_unwind_fns {
    ($(
        $vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;
    )*) => {
        $(
            #[allow(unused_unsafe)]
            $vis unsafe extern "C-unwind" fn $name($($arg: $ty),*) -> $ret {
                unsafe { $body }
            }
        )*
    };
}

extern_c_unwind_fns! {
    r3_memo_gone(arg: Handle) -> () => {
        if R3_MEMO_ACTIVE.with(Cell::get) == arg.cast() {
            R3_MEMO_ACTIVE.with(|c| c.set(ptr::null_mut()));
        }
    };
    r3_visit_stream_cb(_s: *mut pg::ReadStream, d: Handle, p: Handle) -> pg::BlockNumber => {
        let st = &mut *d.cast::<R3VisitStreamCtx>();
        if st.cursor >= st.nreqs {
            return pg::InvalidBlockNumber;
        }
        let blkno = (*st.reqs.add(st.cursor as usize)).blkno;
        p.cast::<SiftIoBufMetaC>().write(SiftIoBufMetaC { req_idx: st.cursor, blkno });
        st.cursor += 1;
        blkno
    };
}

extern_c_fns! {
    notes_init(ptr: Handle, _arg: Handle) -> () => {
        opt_slice_mut(ptr.cast::<u8>(), size_of::<ShmNotes>()).fill(0);
        SpinLock::init(ptr.cast::<ShmNotes>(), |_| {});
    };
    #[unsafe(no_mangle)]
    pub sift_shm_first(name: *const c_char, reason: *const c_char) -> bool => {
        let s = sift_dsm_try(NOTES_NAME, size_of::<ShmNotes>(), Some(notes_init)).cast::<ShmNotes>();
        let Some(notes) = s.as_ref() else { return true };
        let mut guard = notes.lock();
        let n = guard.n.max(0) as usize;
        let mut i = 0;
        while i < n && !cstr_eq_slice(&guard.note[i][..DSM_NAME_LEN], name) {
            i += 1;
        }
        let first = i >= n || !cstr_eq_slice(&guard.note[i][DSM_NAME_LEN..], reason);
        if i < NOTES_MAX {
            copy_cstr_trunc(&mut guard.note[i][..DSM_NAME_LEN], name);
            copy_cstr_trunc(&mut guard.note[i][DSM_NAME_LEN..], reason);
            if i + 1 > n {
                guard.n = (i + 1) as c_int;
            }
        }
        first
    };
    #[unsafe(no_mangle)]
    pub sift_shm_notes_snapshot(dst: Handle) -> c_int => {
        let s = vtbl_call!(sift_vtbl_runtime_csys, 2, (NOTES_NAME => *const c_char, ptr::null_mut() => *mut usize) -> Handle).cast::<ShmNotes>();
        let Some(notes) = s.as_ref() else { return 0 };
        let guard = notes.lock();
        let n = guard.n;
        if n > 0 {
            copy_opt(guard.note.as_ptr().cast::<u8>(), dst.cast::<u8>(), (n as usize) * NOTE_STRIDE);
        }
        n
    };
    #[unsafe(no_mangle)]
    pub sift_r3_mcxt_current() -> *mut HostMemCtx => sift_pg_base::pg::externs::CurrentMemoryContext;
    #[unsafe(no_mangle)]
    pub sift_cfstr_memo_open(cx: *mut HostMemCtx) -> bool => {
        let pm = pg::MemoryContextAllocExtended(
            cx.cast(),
            size_of::<R3PgMemo>(),
            pg::MCXT_ALLOC_ZERO | pg::MCXT_ALLOC_NO_OOM,
        ).cast::<R3PgMemo>();
        if pm.is_null() {
            return false;
        }
        (*pm).m.cx = cx;
        (*pm).gone = pg::MemoryContextCallback { func: Some(r3_memo_gone), arg: pm.cast(), next: ptr::null_mut() };
        pg::MemoryContextRegisterResetCallback(cx.cast(), &raw mut (*pm).gone);
        R3_MEMO_ACTIVE.with(|c| c.set(pm));
        true
    };
    #[unsafe(no_mangle)]
    pub sift_cfstr_memo_active() -> *mut CStrMemo => {
        let pm = R3_MEMO_ACTIVE.with(Cell::get);
        if pm.is_null() { ptr::null_mut() } else { &raw mut (*pm).m }
    };
    #[cfg(feature = "testing")]
    r3_cfilt_shm_init(ptr: Handle, _arg: Handle) -> () => {
        for a in &(*ptr.cast::<R3CfiltShm>()).v {
            a.store(0, Ordering::Relaxed);
        }
    };
    #[cfg(feature = "testing")]
    r3_cfilt_shm_hook(id: c_int, d: u64) -> () => {
        let shm = R3_CFILT_SHM.with(Cell::get);
        if !shm.is_null() && (id as usize) < CFSTAT_COUNT {
            (*shm).v[id as usize].fetch_add(d, Ordering::Relaxed);
        }
    };
    #[cfg(feature = "testing")]
    #[unsafe(no_mangle)]
    pub sift_cfilt_shm_ensure() -> () => {
        if !R3_CFILT_SHM.with(Cell::get).is_null() || R3_CFILT_SHM_TRIED.with(Cell::get) || sift_gran_is_scoped() {
            return;
        }
        R3_CFILT_SHM_TRIED.with(|c| c.set(true));
        let shm = sift_dsm_try(c"sift_cfilt_test_1".as_ptr(), size_of::<R3CfiltShm>(), Some(r3_cfilt_shm_init))
            .cast::<R3CfiltShm>();
        R3_CFILT_SHM.with(|c| c.set(shm));
        if !shm.is_null() {
            vtbl_call!(sift_vtbl_f2_storage_host_pg_testing, 4, (r3_cfilt_shm_hook => extern "C" fn(c_int, u64)));
        }
    };
    pub(crate) r3_join_fill_cb(arg: Handle, off: u64, n: u64, out: *mut c_char) -> () => {
        let rel = *arg.cast::<*mut HostRel>();
        crate::gran::tramps::gran_call(rel.as_ref(), |eb| {
            vtbl_call!(sift_vtbl_f2_storage_host_pg, 214, (arg => Handle, off => u64, n => u64, out => *mut c_char, eb => *mut SiftErrBuf) -> SiftStatus)
        });
    };
}

sift_pg_base::pg_plain_fns! {
    copy_cstr_trunc(dst: &mut [u8], src: *const c_char) -> () => {
        let bytes = sift_pg_base::cstr::cstr_bytes(src);
        let n = bytes.len().min(dst.len().saturating_sub(1));
        dst[..n].copy_from_slice(&bytes[..n]);
        dst[n] = 0;
    };
    cstr_eq_slice(buf: &[u8], src: *const c_char) -> bool => {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        &buf[..end] == sift_pg_base::cstr::cstr_bytes(src)
    };
    gran_status_to_arena(st: SiftStatus, eb: *const SiftErrBuf) -> c_int => {
        match st {
            SiftStatus::ErrUnsupported => SIFT_ERR_UNSUPPORTED as c_int,
            SiftStatus::ErrRange => SIFT_ERR_RANGE as c_int,
            SiftStatus::ErrInvalidParam => SIFT_ERR_INVALID_PARAM as c_int,
            SiftStatus::ErrLimit => SIFT_ERR_LIMIT as c_int,
            SiftStatus::ErrArenaFull | SiftStatus::ErrOom => GRAN_ERR_ARENA_FULL,
            SiftStatus::ErrSerialFallback => GRAN_ERR_SERIAL,
            SiftStatus::ErrWorkMem => GRAN_ERR_WORK_MEM,
            _ => {
                if !eb.is_null() {
                    let p = (*eb).text_prefixes()[0];
                    let msg = opt_slice(p.as_ptr().cast::<u8>(), p.len());
                    if msg.windows(23).any(|w| w == b"scratch arena exhausted") {
                        return GRAN_ERR_ARENA_FULL;
                    }
                }
                SIFT_ERR_CORRUPT as c_int
            }
        }
    };
    pub sift_gran_is_scoped() -> bool => !sift_util_scope_get().is_null();
}

sift_pg_base::pg_plain_fns! {
    sb_need(s: *mut CStringInfoData, n: c_int) -> () => {
        if !sift_gran_is_scoped() {
            pg::enlargeStringInfo(s.cast(), n);
        } else if (*s).len + n >= (*s).maxlen {
            let cap = (2 * (*s).maxlen).max((*s).len + n + 1) as usize;
            let grown = vtbl_call!(sift_vtbl_core_host, 0, (cap => usize) -> Handle).cast::<c_char>();
            copy_opt((*s).data.cast::<u8>(), grown.cast::<u8>(), ((*s).len + 1) as usize);
            (*s).data = grown;
            (*s).maxlen = cap as c_int;
        }
    };
    sb_init(s: *mut CStringInfoData) -> () => {
        if !sift_gran_is_scoped() {
            pg::initStringInfo(s.cast());
            return;
        }
        (*s).data = vtbl_call!(sift_vtbl_core_host, 0, (SIFT_SB_MIN => usize) -> Handle).cast::<c_char>();
        (*s).maxlen = SIFT_SB_MIN as c_int;
        (*s).len = 0;
        (*s).cursor = 0;
        *(*s).data = 0;
    };
    sb_append(s: *mut CStringInfoData, src: *const u8, n: c_int) -> () => {
        sb_need(s, n);
        if n > 0 {
            copy_opt(src, (*s).data.add((*s).len as usize).cast::<u8>(), n as usize);
        }
        (*s).len += n;
        *(*s).data.add((*s).len as usize) = 0;
    };
    part_buf_reserve(b: *mut CPartBuf, extra: u64) -> () => {
        if (*b).len + extra > (*b).cap {
            let cap = (*b).cap;
            let grown = if cap <= (1u64 << 20) { (cap * 2).max(1024) } else { cap.saturating_add(cap / 2) };
            (*b).cap = grown.max((*b).len + extra);
            (*b).data = if !(*b).data.is_null() {
                pg::repalloc_huge((*b).data.cast(), (*b).cap as usize).cast()
            } else {
                pg::MemoryContextAllocExtended(
                    sift_pg_base::pg::externs::CurrentMemoryContext.cast(),
                    (*b).cap as usize,
                    pg::MCXT_ALLOC_HUGE,
                ).cast()
            };
        }
    };
    pub sift_gran_raise(rel: *mut HostRel, frame: *mut SiftFfiFrame, st: SiftStatus, eb: *const SiftErrBuf) -> ! => {
        let sc = sift_util_scope_get();
        if !sc.is_null() {
            let e = &*eb;
            if e.arg0 != 0 || e.arg1 != 0 {
                (*(*sc).err).arg0 = e.arg0;
                (*(*sc).err).arg1 = e.arg1;
            }
            let p = e.text_prefixes()[0];
            let msg = if !p.is_empty() { p.as_ptr().cast::<c_char>() } else { c"granule error".as_ptr() };
            sift_throw(gran_status_to_arena(st, eb), ptr::null(), c"%s".as_ptr(), msg);
        }
        let st = if rel.is_null() && st == SiftStatus::ErrCorruptIndex { SiftStatus::ErrCorruptData } else { st };
        sift_pg_base::pg::externs::sift_pg_raise_status(frame, st, eb);
    };
    pub sift_f2d_scope_alloc(bytes: usize, zero: bool, err: *mut SiftErrBuf) -> Handle => {
        let n = bytes.max(1);
        if !sift_gran_is_scoped() {
            return sift_pg_core::c::sift_host_alloc(ptr::null_mut(), ptr::null_mut(), n, 8, zero, err).cast();
        }
        let mut p = ptr::null_mut();
        let _ = gran_try_eb(err, || {
            p = if zero {
                vtbl_call!(sift_vtbl_core_host, 1, (n => usize) -> Handle)
            } else {
                vtbl_call!(sift_vtbl_core_host, 0, (n => usize) -> Handle)
            };
        });
        p
    };
    pub sift_f2d_scope_alloc_huge(bytes: usize, err: *mut SiftErrBuf) -> Handle => {
        let n = bytes.max(1);
        if sift_gran_is_scoped() {
            return sift_f2d_scope_alloc(n, false, err);
        }
        let mut p = ptr::null_mut();
        let st = sift_pg_base::pg::pg_try_eb(err, || {
            p = pg::MemoryContextAllocExtended(
                sift_pg_base::pg::externs::CurrentMemoryContext.cast(),
                n,
                pg::MCXT_ALLOC_HUGE,
            );
        });
        if st == SiftStatus::Ok { p } else { ptr::null_mut() }
    };
    pub sift_f2d_scope_free(ptr: Handle) -> () => {
        if !ptr.is_null() { vtbl_call!(sift_vtbl_core_host, 43, (ptr => Handle)); }
    };
    pub sift_cm_gp_visit_read_ranges(rel: Handle, part: Handle, reqs: Handle, nreqs: u64, slices: Handle, dst_base: Handle, eb: *mut SiftErrBuf) -> SiftStatus => {
        #[cfg(feature = "testing")]
        let use_stream = sift_test_io_read_stream;
        #[cfg(not(feature = "testing"))]
        let use_stream = true;
        let maint = sift_pg_base::pg::externs::sift_maint_ring;
        let mut bas = maint;
        let mut rs: *mut pg::ReadStream = ptr::null_mut();
        let mut locked_buf: pg::Buffer = 0;
        let mut holdoff: u32 = 0;
        let mut ctx = R3VisitStreamCtx { reqs: reqs.cast(), nreqs: nreqs as u32, cursor: 0 };
        let reqs_p = reqs.cast::<SiftBlockReqC>();
        let slices_p = slices.cast::<SiftCopySliceC>();
        let dst = dst_base.cast::<u8>();
        let hdr = (*part.cast::<CSiftPart>()).hdr();
        let (part_gen, part_id) = (hdr.part_gen, hdr.part_id);
        let st = gran_try_eb(eb, || {
            if bas.is_null() {
                bas = pg::GetAccessStrategyWithSize(pg::BufferAccessStrategyType::BAS_BULKREAD, 2048);
            }
            if use_stream {
                let flags = pg::READ_STREAM_FULL
                    | pg::READ_STREAM_MAINTENANCE
                    | pg::READ_STREAM_SEQUENTIAL
                    | pg::READ_STREAM_USE_BATCHING;
                rs = pg::read_stream_begin_relation(
                    flags as c_int,
                    bas,
                    rel.cast(),
                    pg::ForkNumber::MAIN_FORKNUM,
                    Some(r3_visit_stream_cb),
                    (&raw mut ctx).cast(),
                    size_of::<SiftIoBufMetaC>(),
                );
            }
            loop {
                let mut pb = ptr::null_mut();
                let buf = if !rs.is_null() {
                    pg::read_stream_next_buffer(rs, &mut pb)
                } else if ctx.cursor < ctx.nreqs {
                    pg::ReadBufferExtended(
                        rel.cast(),
                        pg::ForkNumber::MAIN_FORKNUM,
                        (*reqs_p.add(ctx.cursor as usize)).blkno,
                        pg::ReadBufferMode::RBM_NORMAL,
                        bas,
                    )
                } else {
                    0
                };
                if buf == 0 { break; }
                let m = if !rs.is_null() {
                    *pb.cast::<SiftIoBufMetaC>()
                } else {
                    let idx = ctx.cursor;
                    ctx.cursor += 1;
                    SiftIoBufMetaC { req_idx: idx, blkno: (*reqs_p.add(idx as usize)).blkno }
                };
                (&raw mut holdoff).write_volatile((&raw const pg::InterruptHoldoffCount).read_volatile());
                pg::LockBuffer(buf, pg::BufferLockMode(pg::BUFFER_LOCK_SHARE as c_int));
                (&raw mut locked_buf).write_volatile(buf);
                let page = pg::BufferGetPage(buf).cast::<u8>();
                sift_page_expect(rel.cast(), page.cast(), m.blkno, SIFT_PT_DATA, part_gen, part_id);
                let r = &*reqs_p.add(m.req_idx as usize);
                for s in r.slice_first..(r.slice_first + u32::from(r.slice_count)) {
                    let sl = *slices_p.add(s as usize);
                    copy_opt(
                        page.add(SIFT_PAGE_DATA_OFFSET + usize::from(sl.page_off)),
                        dst.add(sl.dst_off as usize),
                        usize::from(sl.len),
                    );
                }
                (&raw mut locked_buf).write_volatile(0);
                pg::UnlockReleaseBuffer(buf);
            }
        });
        let lb = (&raw const locked_buf).read_volatile();
        if st != SiftStatus::Ok && lb != 0 {
            if lb > 0 { (&raw mut pg::InterruptHoldoffCount).write_volatile((&raw const holdoff).read_volatile() + 1); }
            pg::UnlockReleaseBuffer(lb);
        }
        if !rs.is_null() { pg::read_stream_end(rs); }
        if !bas.is_null() && bas != maint { pg::FreeAccessStrategy(bas); }
        st
    };
    pub sift_r3_arena_enter(sc: *mut CArenaScope, a: *mut CArena, err: *mut CArenaErr) -> () => {
        let sc = sc.cast::<CSiftScope>();
        (*sc).arena = a.cast();
        (*sc).err = err.cast();
        (*sc).jmp = ptr::null_mut();
        (*sc).prev = sift_scope;
        sift_scope = sc;
    };
    pub sift_r3_arena_fill_err(err: *mut CArenaErr, st: SiftStatus, eb: *const SiftErrBuf) -> () => {
        let err = &mut *err;
        let eb_ref = &*eb;
        let p = eb_ref.text_prefixes()[0];
        let n = p.len().min(err.msg.len() - 1);
        err.code = gran_status_to_arena(st, eb);
        if eb_ref.arg0 != 0 || eb_ref.arg1 != 0 {
            err.arg0 = eb_ref.arg0;
            err.arg1 = eb_ref.arg1;
        }
        err.hint = ptr::null();
        copy_opt(p.as_ptr().cast::<u8>(), err.msg.as_mut_ptr().cast::<u8>(), n);
        err.msg[n] = 0;
    };
    pub sift_r3_arena_leave(sc: *mut CArenaScope) -> () => {
        sift_scope = (*sc.cast::<CSiftScope>()).prev;
    };
    pub sift_r3_arena_scoped() -> bool => sift_gran_is_scoped();
    pub sift_r3_cfilt_shm_ensure() -> () => {
        #[cfg(feature = "testing")]
        sift_cfilt_shm_ensure();
    };
    pub sift_r3_cfilt_stat_add(_id: c_int, _delta: u64) -> () => {
        #[cfg(feature = "testing")]
        vtbl_call!(sift_vtbl_f2_storage_host_pg_testing, 0, (_id => c_int, _delta => u64));
    };
    #[cfg(feature = "testing")]
    pub sift_cm_filter_counts(p0: Handle, b0: bool) -> () => {
        let out = p0.cast::<u64>();
        sift_cfilt_shm_ensure();
        vtbl_call!(sift_vtbl_f2_storage_host_pg_testing, 3, (out => *mut u64, b0 => bool));
        let shm = R3_CFILT_SHM.with(Cell::get);
        if !shm.is_null() {
            for i in 0..CFSTAT_COUNT {
                let d = if b0 { (*shm).v[i].swap(0, Ordering::Relaxed) } else { (*shm).v[i].load(Ordering::Relaxed) };
                *out.add(i) += d;
            }
        }
    };
    pub sift_r3_gp_cache_stats_dict(hit: bool) -> () => crate::leaves::values::cache_stats_note_dict(hit);
    pub sift_r3_gp_count_gdir_load() -> () => {
        #[cfg(feature = "testing")]
        sift_test_granule_dir_loads.fetch_add(1, Ordering::Relaxed);
    };
    pub sift_cm_gp_phase_visit(_i0: i64) -> () => {
        #[cfg(feature = "testing")]
        {
            let rid = if _i0 != 0 { 504usize } else { 505usize };
            sift_pg_base::pg::bounds::sift_backend_visits[rid] =
                sift_pg_base::pg::bounds::sift_backend_visits[rid].wrapping_add(1);
        }
    };
    pub sift_cm_gpw_phase_visit(_i0: i64) -> () => {
        #[cfg(feature = "testing")]
        {
            let rid = if _i0 != 0 { 271usize } else { 272usize };
            sift_pg_base::pg::bounds::sift_backend_visits[rid] =
                sift_pg_base::pg::bounds::sift_backend_visits[rid].wrapping_add(1);
        }
    };
    pub sift_r3_gpw_aux_kll_explicit_k(aux: *const CAuxBudget, k: u16) -> u16 => {
        let level = ((*aux).raw[5] & 0xffff_ffff) as u32;
        if level == 0 { 0 } else { k }
    };
    pub sift_r3_gpw_f2_granule_rows() -> c_int =>
        sift_pg_base::c::sift_host_limit_get(c"f2_granule_rows".as_ptr(), 8192) as c_int;
    pub sift_r3_gpw_granule_tid_end(rec: *const c_char) -> u32 => {
        let tid = &*rec.cast::<u8>().add(16).cast::<CChunkRef>();
        tid.off + tid.len
    };
    pub sift_r3_gpw_part_zones_time_bounds(zones: *const CZone, ng: c_int, stride: c_int, step: c_int, time_cols: *const c_int, tmin: *mut i64, tmax: *mut i64) -> u32 => {
        let mut flags = 0u32;
        for s in 0..SIFT_MANIFEST_TIME_COLS {
            let tc = *time_cols.add(s);
            if tc <= 0 { continue; }
            let (mut lo, mut hi) = (i64::MAX, i64::MIN);
            for g in 0..(ng.max(0) as usize) {
                let z = &*zones.add(((tc - 1) as usize) * (stride as usize) + g * (step as usize));
                if (z.flags & SIFT_ZONE_NONE) == 0 {
                    lo = lo.min(z.min);
                    hi = hi.max(z.max);
                }
            }
            *tmin.add(s) = lo;
            *tmax.add(s) = hi;
            flags |= SIFT_PART_FLAG_HAS_TIME0 << s;
        }
        flags
    };
    pub sift_r3_gpw_tstride_check(pts: *const c_char, len: u64, ng: u32) -> *const c_char => {
        if len < 8 {
            return c"the time strides are shorter than their header".as_ptr();
        }
        let buf = opt_slice(pts.cast::<u8>(), len as usize);
        let (h_ng, total) = (read_u32_ne(buf, 0), read_u32_ne(buf, 4));
        let off_bytes = (8u64 + (u64::from(h_ng) + 1) * 4 + 7) & !7;
        if h_ng != ng || len != off_bytes + u64::from(total) * 16 {
            return c"the time strides are not of the granules of the part".as_ptr();
        }
        let mut prev = 0u32;
        for g in 0..=u64::from(h_ng) {
            let off = read_u32_ne(buf, 8 + (g as usize) * 4);
            if off < prev || off > total || (g == 0 && off != 0) || (g == u64::from(h_ng) && off != total) {
                return c"the time strides of the granules do not ascend from 0 to their total".as_ptr();
            }
            prev = off;
        }
        ptr::null()
    };
    pub sift_f2d_gran_cc_min_max(cc: *const SiftCc, min_out: *mut i64, max_out: *mut i64) -> () => {
        *min_out = vtbl_call!(sift_vtbl_runtime_host, 28, (cc => *const SiftCc) -> i64);
        *max_out = vtbl_call!(sift_vtbl_runtime_host, 27, (cc => *const SiftCc) -> i64);
    };
    pub sift_f2d_gran_cfilt_blocks_skipped() -> () => {
        #[cfg(feature = "testing")]
        vtbl_call!(sift_vtbl_f2_storage_host_pg_testing, 0, (4 => c_int, 1 => u64));
    };
    pub sift_f2d_gran_cfilt_framed_begin() -> () => {
        #[cfg(feature = "testing")]
        vtbl_call!(sift_vtbl_f2_storage_host_pg_testing, 1, ());
    };
    pub sift_f2d_gran_cfilt_framed_end() -> () => {
        #[cfg(feature = "testing")]
        vtbl_call!(sift_vtbl_f2_storage_host_pg_testing, 2, ());
    };
    pub sift_f2d_gran_dict_stat_code_u32() -> () => {
        #[cfg(feature = "testing")]
        AtomicU64::from_ptr(&raw mut sift_exec_dict_stats.code_u32_decodes).fetch_add(1, Ordering::Relaxed);
    };
    pub sift_f2d_gran_double_shortest(v: f64, out: *mut c_char) -> c_int => pg::double_to_shortest_decimal_bufn(v, out);
    pub sift_f2d_gran_part_desc_crc(rec: *const u8, len: usize) -> u32 => sift_pg_base::pg::externs::sift_crc32c(rec, len);
}
macro_rules! safe_pg_fns {
    ($($vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $(
            #[inline]
            $vis fn $name($($arg: $ty),*) -> $ret {
                // SAFETY: caller upholds the PostgreSQL backend/pointer invariants for this helper.
                unsafe { $body }
            }
        )*
    };
}

safe_pg_fns! {
    pub(crate) part_dict_load_fn() -> crate::host::types::CLoadDictFn => {
        let p = crate::gran::chunk_api::sift_part_dict_load as *const ();
        Some(*(&raw const p).cast())
    };
    pub(crate) part_buf_append_bytes(b: &mut CPartBuf, data: ConstHandle, len: u64, err: &mut SiftErrBuf) -> SiftStatus =>
        sift_cm_part_buf_append(ptr::from_mut(b).cast(), data.cast_mut(), len, err);
    pub(crate) alloc_aligned_or_null(bytes: usize, align: usize, err: &mut SiftErrBuf) -> Handle => {
        let mut c_res = ptr::null_mut();
        if sift_cm_alloc_aligned(bytes as u64, align as u64, &mut c_res, err) == SiftStatus::Ok { c_res } else { ptr::null_mut() }
    };
    pub(crate) meta_minor_try(rel: &HostRel, out: &mut u16, err: &mut SiftErrBuf) -> SiftStatus => {
        let (mut c_b1, mut c_u0) = (false, 0u64);
        let st = sift_cm_gpw_meta_minor(false, rel.as_ptr().cast(), &mut c_b1, &mut c_u0, err);
        if st == SiftStatus::Ok { *out = c_u0 as u16; }
        st
    };
    pub(crate) allow_compact_vers_try(rel: Option<&HostRel>, out: &mut bool, err: &mut SiftErrBuf) -> SiftStatus => {
        let (mut c_b1, mut c_u0) = (false, 0u64);
        let st = sift_cm_gpw_meta_minor(true, rel.map_or(ptr::null_mut(), HostRel::as_ptr).cast(), &mut c_b1, &mut c_u0, err);
        if st == SiftStatus::Ok { *out = c_b1; }
        st
    };
    pub(crate) cc_decode_strs_dict(blob: &[u8], count: i64, off: *mut *mut u32, bytes: *mut *mut c_char, dict: Option<&ZstdDDict>, err: &mut SiftErrBuf) -> SiftStatus =>
        sift_cm_gran_cc_decode_strs_dict(blob.as_ptr(), blob.len() as u64, count, off, bytes, dict.map_or(ptr::null(), ptr::from_ref), err);
}

sift_pg_base::pg_plain_fns! {
    pub sift_f2d_gran_part_dicts_of(part: *const SiftPart) -> *const CPartDicts => (*part.cast::<CSiftPart>()).dicts.cast();
    pub sift_cm_gran_xid_to_fxid(b0: bool, u0: u64) -> u64 => {
        if b0 {
            sift_xid_to_fxid(u0 as u32).value
        } else {
            let xid = u0 as u32;
            if xid >= 3 {
                let next = pg::ReadNextFullTransactionId().value;
                let mut epoch = (next >> 32) as u32;
                if xid > (next as u32) { epoch = epoch.wrapping_sub(1); }
                (u64::from(epoch) << 32) | u64::from(xid)
            } else {
                2
            }
        }
    };
    pub sift_r3_memo_owns(m: *const CStrMemo, p: ConstHandle) -> bool => {
        let cx = (*m).cx;
        cx.is_null() || pg::GetMemoryChunkContext(p.cast_mut()).cast::<HostMemCtx>() == cx
    };
}

gran_try_fns! {
    pub sift_cm_alloc_aligned(bytes: u64, align: u64, out: *mut Handle) =>
        *out = vtbl_call!(sift_vtbl_core_host, 2, (bytes as usize => usize, align as usize => usize) -> Handle);
    pub sift_r3_cc_open_rows_try(blob: *const u8, len: usize, nrows: u32, out_cc: *mut *mut SiftCc) =>
        *out_cc = vtbl_call!(sift_vtbl_runtime_host, 31, (ptr::null_mut() => Handle, blob => *const u8, len => usize, false => bool, nrows => u32) -> *mut SiftCc);
    pub sift_r3_ctest_make_try(def: *const CR3ColDef, p: *const CColPred, out: *mut CCTest) =>
        vtbl_call!(sift_vtbl_f1_host, 7, (def => *const CR3ColDef, ptr::null_mut() => Handle, p => *const CColPred, out => *mut CCTest));
    pub sift_r3_ctype_is_c(collid: u32, out: *mut bool) => *out = sift_pg_sys::version::ctype_is_c(collid);
    pub sift_r3_f2_iin_dict_try(p: *const CColPred, n: u32, off: *const u32, bytes: *const u8, bits: *mut u64, maybe_bits: *mut u64) => {
        let _ = vtbl_call!(sift_vtbl_f2_agg_host, 30, (p => *const CColPred, n => u32, off => *const u32, bytes => *const u8, bits => *mut u64, maybe_bits => *mut u64) -> u32);
    };
    pub sift_r3_fsst_put_table_try(s: *mut CStringInfoData, t: *const SiftFsst) => {
        let mut buf = [0u8; 4 + 255 + 255 * 8 + 8];
        let n = sift_fsst_encode_table(t, buf.as_mut_ptr(), buf.len() as u32);
        sb_append(s, buf.as_ptr(), n as c_int);
    };
    pub sift_r3_gp_zstd_create_ddict_try(cx: *mut HostMemCtx, bytes: *const c_char, len: u64, out: *mut *mut ZstdDDict) =>
        *out = vtbl_call!(sift_vtbl_colz, 1, (cx => *mut HostMemCtx, bytes => *const c_char, len as usize => usize) -> *mut ZstdDDict);
    pub sift_r3_gpw_agg_totals_add_try(at: Handle, g: u32, cnt: c_int, nc: c_int, gcols: *const CColIn) =>
        sift_part_agg_totals_add_granule(at, g, cnt, nc, gcols);
    pub sift_r3_gpw_agg_totals_begin_try(nc: c_int, cols: *const CColIn, out: *mut Handle) =>
        *out = sift_part_agg_totals_begin(nc, cols, 0);
    pub sift_r3_gpw_agg_totals_finish_try(at: Handle, ng: u32, len_out: *mut u64, out: *mut Handle) =>
        *out = sift_part_agg_totals_finish(at, ng, len_out);
    pub sift_r3_gpw_buf_reserve_try(b: *mut CPartBuf, cap: u64) => part_buf_reserve(b, cap);
    pub sift_r3_gpw_col_stats_begin_try(nc: u16, out: *mut *mut SiftColStatsBuilder) => *out = sift_col_stats_begin(nc);
    pub sift_cm_gpw_col_stats_finish(p0: Handle, i0: i64, p1: *const Option<&SiftDictEnc>, i1: i64, out_p2: *mut Handle, out_u0: *mut u64) =>
        *out_p2 = sift_f2_col_stats_finish(p0, i0 as c_int, p1.cast(), i1 as c_int, out_u0);
    pub sift_r3_gpw_col_stats_granule_try(cs: *mut SiftColStatsBuilder, col_idx: c_int, col: *const CColIn, nv: c_int, nnull: u32, cref: *const CChunkRef, dict: *const SiftDictEnc) =>
        sift_f2_col_stats_granule(cs, col_idx, col, nv, nnull, cref, dict);
    pub sift_r3_gpw_daymask_add_try(dm: Handle, col: *const CColIn, cnt: c_int) => sift_daymask_add_granule(dm, col, cnt);
    pub sift_r3_gpw_daymask_begin_try(rel: *mut HostRel, tcol0: c_int, out: *mut Handle) => {
        let tcol = tcol0 - 1;
        let is_index = (*(*rel.cast::<pg::RelationData>()).rd_rel).relkind == b'i' as c_char;
        let is_usec = if is_index {
            let f2 = vtbl_call!(sift_vtbl_f2_storage_storage_root_rel, 16, (rel => *mut HostRel) -> *const u8);
            read_i64_ne(opt_slice(f2, 112), 104) == 1
        } else {
            let st = vtbl_call!(sift_vtbl_f2_storage_host_pg, 119, (rel => *mut HostRel) -> *const u8);
            let schema = *st.add(136).cast::<*const u8>();
            let cols = *schema.add(16).cast::<*const u8>();
            *cols.add((tcol as usize) * 40 + 10) != SIFT_COLT_DATE
        };
        *out = vtbl_call!(sift_vtbl_f2_storage_host, 2, (tcol as u16 => u16, is_usec => bool) -> Handle);
    };
    pub sift_r3_gpw_derived_add_try(dl: Handle, g: c_int, gcols: *const CColIn, cnt: c_int, dicts: *const ConstHandle, gran_len: u64) =>
        sift_derived_list_add(dl, g, gcols, cnt, dicts, gran_len, ptr::null_mut());
    pub sift_r3_gpw_derived_begin_try(rel: *mut HostRel, nc: c_int, rows: ConstHandle, out: *mut Handle) => {
        let r = rows.cast::<u8>();
        let preagg_decl = *r.add(96).cast::<ConstHandle>();
        let derived = *r.add(104).cast::<Handle>();
        *out = sift_derived_list_begin(rel, nc, preagg_decl, derived, ptr::null_mut(), rows);
    };
    pub sift_r3_gpw_derived_finish_try(dl: Handle, ng: c_int, len_out: *mut u64, out: *mut Handle) =>
        *out = sift_derived_list_finish(dl, ng, ptr::null_mut(), len_out);
    pub sift_r3_gpw_key_marks_add_try(m: Handle, gcols: *const CColIn, cnt: c_int) =>
        vtbl_call!(sift_vtbl_f2_storage_host_pg, 83, (m => Handle, gcols => *const CColIn, cnt => c_int));
    pub sift_r3_gpw_key_marks_begin_try(cols: *const CColIn, sc: *const u16, sf: *const u8, ns: c_int, rel: *mut HostRel, in_mem: bool, tcol0: c_int, out: *mut Handle) => {
        let m = vtbl_call!(sift_vtbl_f2_storage_host_pg, 84, (cols => *const CColIn, sc => *const u16, sf => *const u8, ns => c_int) -> Handle);
        if !m.is_null() && !rel.is_null() && !in_mem && u64::from(sift_meta_resolve_minor(rel)) >= SIFT_F2_FMT_2_4 {
            vtbl_call!(sift_vtbl_f2_storage_host_pg, 86, (m => Handle, tcol0 as u16 => u16));
        }
        *out = m;
    };
    pub sift_r3_gpw_key_marks_finish_try(m: Handle, cap_bytes: u64, ng: c_int, len_out: *mut u64, out: *mut Handle) => {
        vtbl_call!(sift_vtbl_f2_storage_host_pg, 85, (m => Handle, cap_bytes => u64));
        *out = vtbl_call!(sift_vtbl_f2_storage_host_pg, 87, (m => Handle, ng => c_int, len_out => *mut u64) -> Handle);
    };
    pub sift_r3_gpw_kll_build_sec_try(cx: *mut HostMemCtx, rows: ConstHandle, seed: u64, aux: *mut CAuxBudget, secs: *mut CSecInput, nsec: *mut c_int) => {
        let r = rows.cast::<u8>();
        let nrows = *r.cast::<c_int>() as u32;
        let cols = *r.add(32).cast::<*const u8>();
        let kll_src = *r.add(168).cast::<*const u8>();
        let mut kcols = [0u8; 2052];
        copy_opt(kll_src, kcols.as_mut_ptr(), 2052);
        let n = (read_u32_ne(&kcols, 0) as c_int).max(0) as usize;
        let k_arr = kcols.as_mut_ptr().add(516).cast::<u16>();
        let col_arr = kcols.as_ptr().add(4).cast::<u16>();
        for s in 0..n {
            let cur = *k_arr.add(s);
            *k_arr.add(s) = cur.min(sift_r3_gpw_aux_kll_explicit_k(aux, cur));
        }
        let before = *nsec;
        let kll = crate::f2::kll::sift_f2_kll_begin(cx, kcols.as_ptr().cast(), seed);
        for s in 0..n {
            let cidx = usize::from(*col_arr.add(s));
            crate::f2::kll::sift_f2_kll_add_col(kll, s as c_int, cols.add(cidx * 120).cast(), nrows);
        }
        crate::f2::kll::sift_f2_kll_add_section(kll, secs.cast(), nsec);
        if *nsec > before {
            let last_len = (*secs.add((*nsec - 1) as usize)).len;
            let _ = sift_aux_charge(aux, last_len);
        }
    };
    pub sift_cm_gpw_meta_minor(b0: bool, rel: Handle, out_b1: *mut bool, out_u0: *mut u64) => {
        if b0 {
            let m = if !rel.is_null() { u64::from(sift_meta_resolve_minor(rel.cast())) } else { sift_pg_base::pg::externs::sift_format_version as u64 };
            *out_b1 = m >= SIFT_F2_FMT_2_4;
        } else {
            *out_u0 = u64::from(sift_meta_resolve_minor(rel.cast()));
        }
    };
    pub sift_r3_gpw_mstats_begin_try(nc: u16, out: *mut Handle) => *out = sift_mstats_begin(nc);
    pub sift_cm_gpw_mstats_finish(p0: Handle, ng: u64, nrows: u64, out_p2: *mut Handle, out_u2: *mut u64) =>
        *out_p2 = sift_mstats_finish(p0, ng as u32, nrows, out_u2);
    pub sift_r3_gpw_mstats_granule_try(ms: Handle, gcols: *const CColIn, nc: c_int, cnt: c_int) =>
        sift_f2_mstats_granule(ms, gcols, nc, cnt);
    pub sift_cm_gpw_preagg_add(p0: Handle, i0: i64, p1: Handle, i1: i64, p2: Handle, gran_len: u64, out: *mut bool) =>
        *out = sift_preagg_v2_add_granule(p0, i0 as c_int, p1, i1 as c_int, p2, gran_len);
    pub sift_r3_gpw_preagg_begin_for_rows_try(rel: *mut HostRel, rows: ConstHandle, dicts: *const ConstHandle, gstart: *const c_int, ng: c_int, out: *mut Handle) => {
        let mut plan = [0u64; 13472 / 8];
        *out = ptr::null_mut();
        if sift_preagg_v2_plan(rows, dicts, gstart, ng, plan.as_mut_ptr().cast()) {
            *plan.as_mut_ptr().cast::<u8>().add(1) = u8::from(sift_col_meta_preagg_extrema(rel));
            let share = *rows.cast::<u8>().add(112).cast::<*mut u8>();
            let budget = if share.is_null() { ptr::null_mut() } else { share.add(13480).cast() };
            *out = sift_preagg_v2_begin(plan.as_ptr().cast(), ng, budget);
        }
    };
    pub sift_r3_gpw_preagg_finish_try(pa: Handle, len_out: *mut u64, out: *mut Handle) =>
        *out = vtbl_call!(sift_vtbl_f2_storage_host_pg, 201, (pa => Handle, len_out => *mut u64) -> Handle);
    pub sift_r3_gpw_promo_infer_try(col: *const CColIn, nrows: c_int, dict: *const SiftDictEnc, out: *mut CColPromo, matched: *mut bool) =>
        *matched = sift_promo_infer(col, nrows, dict, out);
    pub sift_r3_gpw_promo_zone_try(promo: *const CColPromo, col: *const CColIn, cnt: c_int, z: *mut CZone) =>
        sift_promo_zone(promo, col, cnt, z);
    pub sift_cm_gpw_put_str_dict_chunk(raw: Handle, off: Handle, bytes: Handle, cnt: u64, pol: Handle) =>
        sift_cc_encode_strs(raw, off, bytes, cnt as u32, pol, ptr::null());
    pub sift_r3_gpw_range_zone_types_try(rel: *mut HostRel, rows: ConstHandle, out: *mut *const u32) =>
        *out = sift_range_zone_types(rel, rows);
    pub sift_r3_gpw_skip_join_try(rel: *mut HostRel, src: *const Handle, n: c_int, aux: *mut CAuxBudget, out_buf: *mut CPartBuf, ok: *mut bool) =>
        *ok = vtbl_call!(sift_vtbl_f2_storage_storage_root, 7, (rel => *mut HostRel, src => *const Handle, n => c_int, aux => *mut CAuxBudget, out_buf => *mut CPartBuf) -> bool);
    pub sift_r3_gpw_vers_maybe_compact_try(allow: bool, vers: *mut CPartBuf, fmt21_flags: *mut u32) => {
        let _ = vtbl_call!(sift_vtbl_f2_storage_host_pg, 71, (allow => bool, vers => *mut CPartBuf, fmt21_flags => *mut u32) -> bool);
    };
    pub sift_f2d_gran_cc_decode_try(cc: *const SiftCc, out: *mut i64) =>
        vtbl_call!(sift_vtbl_runtime_host, 1, (cc => *const SiftCc, out => *mut i64));
    pub sift_f2d_gran_cc_decode_range_try(cc: *const SiftCc, from: u32, cnt: u32, out: *mut i64) =>
        vtbl_call!(sift_vtbl_runtime_host, 11, (cc => *const SiftCc, from => u32, cnt => u32, out => *mut i64));
    pub sift_f2d_gran_cc_decode_sel_try(cc: *const SiftCc, idx: *const u32, m: u32, out: *mut i64) =>
        vtbl_call!(sift_vtbl_runtime_host, 12, (cc => *const SiftCc, idx => *const u32, m => u32, out => *mut i64));
    pub sift_cm_gran_cc_decode_strs_dict(blob: *const u8, len: u64, cnt: i64, off: *mut *mut u32, bytes: *mut *mut c_char, ddict: *const ZstdDDict) =>
        vtbl_call!(sift_vtbl_runtime_runtime, 0, (ptr::null_mut() => Handle, blob => *const u8, len as usize => usize, cnt as u32 => u32, cnt as u32 => u32, 0usize => usize, off => *mut *mut u32, bytes => *mut *mut c_char, ddict => *const ZstdDDict));
    pub sift_f2d_gran_cc_decode_strs_into_try(blob: *const u8, len: u32, cnt: c_int, off: *mut u32, dst: *mut c_char, cap: u64) =>
        vtbl_call!(sift_vtbl_runtime_runtime, 1, (blob => *const u8, len as usize => usize, cnt as u32 => u32, off => *mut u32, dst => *mut c_char, cap as usize => usize));
    pub sift_f2d_gran_cc_decode_u32_try(cc: *const SiftCc, out: *mut u32) =>
        vtbl_call!(sift_vtbl_runtime_host, 16, (cc => *const SiftCc, out => *mut u32));
    pub sift_f2d_gran_cc_strs_bytes_try(blob: *const u8, len: u32, cnt: c_int, out_bytes: *mut u64) =>
        *out_bytes = u64::from(vtbl_call!(sift_vtbl_runtime_runtime, 2, (blob => *const u8, len as usize => usize, cnt as u32 => u32) -> u32));
    pub sift_f2d_gran_chunk_put_tids_try(body: *mut CStringInfoData, tids: *const u64, n: c_int, ref_: *mut CChunkRef, opt: *const CChunkOpts) =>
        vtbl_call!(sift_vtbl_f2_storage_storage_root, 3, (body => *mut CStringInfoData, tids => *const u64, n => c_int, ref_ => *mut CChunkRef, opt => *const CChunkOpts));
    pub sift_f2d_gran_chunk_tids_head_try(ck: *const CChunk, nrows: c_int, w: c_int, out: *mut u64) =>
        vtbl_call!(sift_vtbl_f2_storage_storage_root, 4, (ck => *const CChunk, nrows => c_int, w => c_int, out => *mut u64));
    pub sift_cm_gran_part_buf_pad8(p0: Handle) => {
        let b = p0.cast::<CPartBuf>();
        let pad = (8 - ((*b).len & 7)) & 7;
        if pad != 0 {
            part_buf_reserve(b, pad);
            opt_slice_mut((*b).data.add((*b).len as usize), pad as usize).fill(0);
            (*b).len += pad;
        }
    };
    pub sift_cm_gran_part_buf_zero(p0: Handle, len: u64) => {
        if len != 0 {
            let b = p0.cast::<CPartBuf>();
            part_buf_reserve(b, len);
            opt_slice_mut((*b).data.add((*b).len as usize), len as usize).fill(0);
            (*b).len += len;
        }
    };
    pub sift_f2d_gran_prefix_get_head_try(b: *const c_char, end: *const c_char, px: *mut CPromoPrefix, consumed: *mut usize) =>
        *consumed = vtbl_call!(sift_vtbl_f2_storage_storage_root, 5, (b => *const c_char, end => *const c_char, px => *mut CPromoPrefix) -> usize);
    pub sift_f2d_gran_prefix_put_head_try(s: *mut CStringInfoData, px: *const CPromoPrefix) =>
        vtbl_call!(sift_vtbl_f2_storage_storage_root, 6, (s => *mut CStringInfoData, px => *const CPromoPrefix));
    pub sift_f2d_gran_sb_append(s: *mut CStringInfoData, data: *const u8, len: usize) => sb_append(s, data, len as c_int);
    pub sift_f2d_gran_sb_init(s: *mut CStringInfoData) => sb_init(s);
    pub sift_f2d_gran_sb_pad8(s: *mut CStringInfoData) => {
        let rem = (*s).len & 7;
        if rem != 0 {
            let zeros = [0u8; 8];
            sb_append(s, zeros.as_ptr(), 8 - rem);
        }
    };
    pub sift_f2d_gran_sb_spaces(s: *mut CStringInfoData, n: c_int) => {
        sb_need(s, n);
        opt_slice_mut((*s).data.add((*s).len as usize).cast::<u8>(), n.max(0) as usize).fill(b' ');
        (*s).len += n;
        *(*s).data.add((*s).len as usize) = 0;
    };
    pub sift_r3_granule_part_dict_try(v: *const CGranuleView, col: c_int, kind: c_int, out_pd: *mut *const CGranulePartDict) =>
        *out_pd = vtbl_call!(sift_vtbl_f2_storage_host_pg, 154, (v => *const CGranuleView, col => c_int, kind => c_int) -> *const CGranulePartDict);
    pub sift_cm_part_buf_append(p0: Handle, p1: Handle, len: u64) => {
        if len != 0 {
            let b = p0.cast::<CPartBuf>();
            part_buf_reserve(b, len);
            copy_opt(p1.cast::<u8>(), (*b).data.add((*b).len as usize), len as usize);
            (*b).len += len;
        }
    };
    pub sift_r3_sb_char(s: *mut CStringInfoData, ch: c_char) => {
        let b = ch as u8;
        sb_append(s, &raw const b, 1);
    };
    pub sift_r3_gpw_tid_hash_add_try(b: *mut CTidHashBuild, tids: *const u64, nrows: u16) =>
        vtbl_call!(sift_vtbl_f2_storage_host_pg, 263, (b => *mut CTidHashBuild, tids => *const u64, u32::from(nrows) => u32));
    pub sift_r3_gpw_tid_hash_begin_try(b: *mut CTidHashBuild, nrows: u64, ng: u32, len_out: *mut u64) =>
        vtbl_call!(sift_vtbl_f2_storage_host_pg, 264, (b => *mut CTidHashBuild, nrows => u64, ng => u32, len_out => *mut u64));
    pub sift_r3_gpw_tid_hash_build_try(rows: ConstHandle, level: u16, gstart: *const c_int, ng: c_int, has_rpack: bool, len_out: *mut u64, out: *mut *mut c_char) =>
        *out = vtbl_call!(sift_vtbl_f2_storage_host_pg, 262, (rows => ConstHandle, level => u16, gstart => *const c_int, ng => c_int, has_rpack => bool, len_out => *mut u64) -> *mut c_char);
    pub sift_r3_gpw_tid_hash_end_try(b: *mut CTidHashBuild, dir: *const CGranuleDesc, ng: u32, out: *mut *mut c_char) =>
        *out = vtbl_call!(sift_vtbl_f2_storage_host_pg, 265, (b => *mut CTidHashBuild, dir => *const CGranuleDesc, ng => u32) -> *mut c_char);
}
