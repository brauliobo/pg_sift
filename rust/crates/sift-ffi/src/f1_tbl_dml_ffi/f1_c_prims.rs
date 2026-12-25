//! Shared flat Format 1 PG/C-storage leaf primitives (`op 300..304`),
//! verified C-ABI field helpers, and direct Rust imports for all `f1_*_exec` modules.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::r3_tbl2_ffi::tbl_leaf::{SiftTblLeafArgs, tbl_call};

pub(crate) const OP_F1_PG_BUF: u32 = 300;
pub(crate) const OP_F1_PG_XACT: u32 = 301;
pub(crate) const OP_F1_PG_TUP: u32 = 302;
pub(crate) const OP_F1_STOR_A: u32 = 303;
pub(crate) const OP_F1_STOR_B: u32 = 304;

unsafe extern "C" {
    pub(crate) fn sift_host_pg_mcxt_create_small(
        parent: *mut HostMemCtx,
        name: *const c_char,
        out: *mut *mut HostMemCtx,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_host_pg_mcxt_reset(cx: *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_host_pg_mcxt_delete(cx: *mut HostMemCtx, err: *mut SiftErrBuf)
    -> SiftStatus;
    pub(crate) fn sift_host_mcxt_register_cb(
        cx: *mut HostMemCtx,
        func: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    static mut CurrentMemoryContext: *mut c_void;
    static XactIsoLevel: c_int;
    pub(crate) fn MemoryContextMemAllocated(context: *mut c_void, recurse: bool) -> usize;
    pub(crate) fn UnlockReleaseBuffer(buffer: c_int);
    pub(crate) fn sift_dir_version(rel: *mut c_void) -> u32;
}

#[inline]
#[allow(non_snake_case)]
pub(crate) unsafe fn MemoryContextSwitchTo(context: *mut c_void) -> *mut c_void {
    unsafe {
        let old = CurrentMemoryContext;
        CurrentMemoryContext = context;
        old
    }
}

#[inline]
#[allow(non_snake_case)]
pub(crate) unsafe fn IsolationIsSerializable() -> bool {
    unsafe { XactIsoLevel == 3 }
}

#[inline]
#[allow(non_snake_case)]
pub(crate) unsafe fn IsolationUsesXactSnapshot() -> bool {
    unsafe { XactIsoLevel >= 2 }
}

#[inline]
pub(crate) unsafe fn tupdesc_attr(d: *const c_void, idx: usize) -> *mut u8 {
    unsafe {
        let natts = rd_at::<c_int>(d, 0).max(0) as usize;
        d.cast::<u8>().add(24 + natts * 16 + idx * 100).cast_mut()
    }
}

#[inline]
pub(crate) unsafe fn sift_col_bit_test(bits: *const u64, i: u32) -> bool {
    unsafe { ((*bits.add((i >> 6) as usize) >> (i & 63)) & 1) != 0 }
}

#[inline]
pub(crate) unsafe fn sift_key_from_tid(tid: *const CItemPointerData) -> u64 {
    let t = unsafe { *tid };
    (u64::from(t.block()) << 16) | u64::from(t.ip_posid)
}

#[inline]
pub(crate) unsafe extern "C" fn sift_key_to_tid(key: u64, tid: *mut CItemPointerData) {
    unsafe {
        *tid = CItemPointerData::new((key >> 16) as u32, key as u16);
    }
}

#[inline]
pub(crate) fn mcxt_create_small(
    parent: *mut c_void,
    name: &core::ffi::CStr,
) -> Result<*mut c_void, SiftError> {
    let mut out: *mut HostMemCtx = ptr::null_mut();
    host_try(|eb| unsafe {
        sift_host_pg_mcxt_create_small(parent.cast(), name.as_ptr(), &mut out, eb)
    })?;
    Ok(out.cast())
}

#[inline]
pub(crate) fn mcxt_create_default(parent: *mut c_void) -> Result<*mut c_void, SiftError> {
    Ok(f1_xact(22, &[parent], &[], 1)?.u[0] as usize as *mut c_void)
}

#[inline]
pub(crate) fn mcxt_reset(cx: *mut c_void) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_host_pg_mcxt_reset(cx.cast(), eb) })
}

#[inline]
pub(crate) fn mcxt_delete(cx: *mut c_void) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_host_pg_mcxt_delete(cx.cast(), eb) })
}

#[inline]
pub(crate) fn mcxt_reg_cb(
    cx: *mut c_void,
    func: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe { sift_host_mcxt_register_cb(cx.cast(), func, arg, eb) })
}

/// Registers a heap-allocated Rust `Box<T>` on a PostgreSQL `MemoryContext` so
/// `MemoryContextDelete(cx)` drops it cleanly without leaks.
pub(crate) fn box_in_mcxt<T>(cx: *mut c_void, val: T) -> Result<*mut T, SiftError> {
    unsafe extern "C" fn drop_boxed<T>(p: *mut c_void) {
        if !p.is_null() {
            // SAFETY: `p` came from `Box::into_raw` and is dropped at most once.
            unsafe { drop(Box::from_raw(p.cast::<T>())) };
        }
    }
    let raw = Box::into_raw(Box::new(val));
    if let Err(e) = mcxt_reg_cb(cx, drop_boxed::<T>, raw.cast()) {
        // SAFETY: callback registration failed, so drop immediately.
        unsafe { drop(Box::from_raw(raw)) };
        return Err(e);
    }
    Ok(raw)
}

#[inline]
pub(crate) fn f1_buf(
    sub: i64,
    p: &[*mut c_void],
    u: &[u64],
    i1: i64,
) -> Result<SiftTblLeafArgs, SiftError> {
    tbl_call(OP_F1_PG_BUF, p, u, &[sub, i1])
}

#[inline]
pub(crate) fn f1_xact(
    sub: i64,
    p: &[*mut c_void],
    u: &[u64],
    i1: i64,
) -> Result<SiftTblLeafArgs, SiftError> {
    tbl_call(OP_F1_PG_XACT, p, u, &[sub, i1])
}

#[inline]
pub(crate) fn f1_tup(
    sub: i64,
    p: &[*mut c_void],
    u: &[u64],
    i1: i64,
    i2: i64,
) -> Result<SiftTblLeafArgs, SiftError> {
    tbl_call(OP_F1_PG_TUP, p, u, &[sub, i1, i2])
}

#[inline]
pub(crate) fn f1_stor_a(
    sub: i64,
    p: &[*mut c_void],
    u: &[u64],
    i1: i64,
) -> Result<SiftTblLeafArgs, SiftError> {
    tbl_call(OP_F1_STOR_A, p, u, &[sub, i1])
}

#[inline]
pub(crate) fn f1_stor_b(
    sub: i64,
    p: &[*mut c_void],
    u: &[u64],
    i1: i64,
) -> Result<SiftTblLeafArgs, SiftError> {
    tbl_call(OP_F1_STOR_B, p, u, &[sub, i1])
}

#[inline]
pub(crate) fn f1_stor_b2(
    sub: i64,
    p: &[*mut c_void],
    u: &[u64],
    i1: i64,
    i2: i64,
) -> Result<SiftTblLeafArgs, SiftError> {
    tbl_call(OP_F1_STOR_B, p, u, &[sub, i1, i2])
}

#[inline]
pub(crate) fn emit_pg_msg(
    elevel: i64,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> Result<(), SiftError> {
    let m = std::ffi::CString::new(msg).unwrap_or_default();
    let d = detail.and_then(|s| std::ffi::CString::new(s).ok());
    let h = hint.and_then(|s| std::ffi::CString::new(s).ok());
    let dp = d
        .as_ref()
        .map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    let hp = h
        .as_ref()
        .map_or(ptr::null_mut(), |s| s.as_ptr().cast_mut().cast());
    let _ = f1_xact(38, &[m.as_ptr().cast_mut().cast(), dp, hp], &[], elevel)?;
    Ok(())
}

/* ---- Verified raw offset accessors for C-ABI F1 structs ---- */

#[inline]
pub(crate) unsafe fn rd_at<T: Copy>(base: *const c_void, off: usize) -> T {
    // SAFETY: caller guarantees `base` is valid and `off` matches the C struct layout.
    unsafe { ptr::read(base.cast::<u8>().add(off).cast::<T>()) }
}

#[inline]
pub(crate) unsafe fn wr_at<T>(base: *mut c_void, off: usize, v: T) {
    // SAFETY: caller guarantees `base` is valid writable memory and `off` matches C layout.
    unsafe { ptr::write(base.cast::<u8>().add(off).cast::<T>(), v) }
}

#[inline]
pub(crate) unsafe fn ptr_at(base: *mut c_void, off: usize) -> *mut c_void {
    // SAFETY: caller guarantees `base + off` is within the C struct.
    unsafe { base.cast::<u8>().add(off).cast() }
}

/// Verified offsets of `SiftTblRel` (`src/table/f1/table.h`, size 544).
pub(crate) mod rel_off {
    pub const RELID: usize = 0;
    pub const RELNUMBER: usize = 4;
    pub const CXT: usize = 8;
    pub const INITIALIZED: usize = 16;
    pub const INVALID: usize = 17;
    pub const DIR: usize = 24;
    pub const NWBUF: usize = 32;
    pub const WBUF: usize = 40;
    pub const WBUF_VER: usize = 48;
    pub const TOMB: usize = 56;
    pub const HOPS: usize = 424;
    pub const HOPS_GEN: usize = 432;
    pub const LAYOUT: usize = 464;
    pub const GCACHE: usize = 472;
    pub const FRESH: usize = 480;
    pub const DEFRAG_TOMBS: usize = 488;
    pub const DEFRAG_SCANS: usize = 496;
    pub const DEFRAG_FREE: usize = 504;
    pub const DEFRAG_AT: usize = 512;
    pub const DEFRAG_VBLOCK: usize = 520;
    pub const SETTLE_HORIZON: usize = 528;
    pub const OPTS: usize = 536;
}

/// Verified offsets of `SiftDirSnapshot` & `SiftMetaPageData` (`src/core/f1/page.h`).
pub(crate) mod dir_off {
    pub const META: usize = 0;
    pub const META_NDOCS: usize = 32;
    pub const META_NEXT_VB: usize = 40;
    pub const META_HIGH_WATER: usize = 52;
    pub const META_READS: usize = 624;
    pub const VERSION: usize = 704;
    pub const NSEGS: usize = 708;
    pub const SEGS: usize = 736;
}

/// Verified offsets of columnar F1 structs (`SiftCol*`).
pub(crate) mod col_off {
    pub const VEC_SIZE: usize = 88;
    pub const VEC_N: usize = 4;
    pub const VEC_DICT: usize = 32;
    pub const VEC_VOFF: usize = 40;
    pub const VEC_VBYTES: usize = 48;
    pub const VEC_NULLS: usize = 56;
    pub const VEC_OVF: usize = 64;
    pub const UNIT_SIZE: usize = 40;
    pub const UNIT_SB: usize = 8;
    pub const UNIT_NROWS: usize = 12;
    pub const UNIT_NSU: usize = 20;
    pub const SEL_SIZE: usize = 24;
    pub const SEL_NWORDS: usize = 4;
    pub const SEL_COUNT: usize = 8;
    pub const SEL_BITS: usize = 16;
    pub const SCHEMA_NCOLS: usize = 0;
    pub const SCHEMA_KINDS: usize = 10;
    pub const SCHEMA_COLS: usize = 16;
    pub const SCHEMA_HASH: usize = 40;
    pub const DEF_SIZE: usize = 40;
    pub const DEF_PARENT: usize = 2;
    pub const DEF_KIND: usize = 4;
    pub const DEF_STORE: usize = 5;
    pub const DEF_LANE: usize = 26;
    pub const DEF_ATTNO: usize = 8;
    pub const DEF_TYPE: usize = 10;
    pub const DEF_PATH: usize = 16;
    pub const DEF_SCALE: usize = 24;
    pub const SEG_SCHEMA: usize = 304;
    pub const SEG_NSB: usize = 312;
    pub const SEG_SBDIR: usize = 320;
    pub const SBDIR_ELEM: usize = 32;
    pub const BATCH_NROWS: usize = 20;
    pub const BATCH_KEYS: usize = 32;
    pub const BATCH_HASVER: usize = 42;
    pub const BATCH_XMIN: usize = 48;
    pub const BATCH_CMIN: usize = 56;
    pub const ROW_SIZE: usize = 32;
    pub const ROW_TID: usize = 0;
    pub const ROW_VAL: usize = 16;
    pub const ROW_ELEM: usize = 24;
    pub const VAL_SIZE: usize = 48;
    pub const VAL_V: usize = 0;
    pub const VAL_ISNULL: usize = 24;
    pub const VAL_OVERFLOW: usize = 25;
    pub const VAL_TAG: usize = 44;
    pub const LEAF_STATS_SIZE: usize = 264;
}

/// Verified offsets of `SiftSrc*` structs.
pub(crate) mod src_off {
    pub const LAYOUT_SIZE: usize = 48;
    pub const LAYOUT_HEAPOId: usize = 0;
    pub const LAYOUT_IS_TABLE: usize = 4;
    pub const LAYOUT_NATTS: usize = 8;
    pub const LAYOUT_ATTEXPRS: usize = 16;
    pub const LAYOUT_ATTALIAS: usize = 24;
    pub const LAYOUT_NLEAVES: usize = 32;
    pub const LAYOUT_LEAF: usize = 40;
    pub const LEAF_SIZE: usize = 128;
    pub const LEAF_ID: usize = 0;
    pub const LEAF_ATTNO: usize = 4;
    pub const LEAF_PARENT: usize = 8;
    pub const LEAF_KIND: usize = 12;
    pub const LEAF_VTYPE: usize = 16;
    pub const LEAF_TYPID: usize = 20;
    pub const LEAF_WTYPID: usize = 28;
    pub const LEAF_WIDE: usize = 32;
    pub const LEAF_SCALE: usize = 40;
    pub const LEAF_LOSSY: usize = 44;
    pub const LEAF_ASTEXT: usize = 45;
    pub const LEAF_PATH: usize = 48;
    pub const LEAF_NAME: usize = 56;
    pub const LEAF_COLPATH: usize = 120;
    pub const STATS_SIZE: usize = 13888;
    pub const STATS_NROWS: usize = 0;
    pub const STATS_NUNITS: usize = 8;
    pub const STATS_ALLVIS: usize = 32;
    pub const STATS_ROW_FRAC: usize = 40;
    pub const STATS_EXACT_FRAC: usize = 48;
    pub const STATS_NDISTINCT: usize = 64;
    pub const UNIT_SB: usize = 0;
    pub const UNIT_NROW: usize = 4;
    pub const UNIT_NSU: usize = 8;
    pub const UNIT_PRIV: usize = 16;
    pub const VEC_DATA: usize = 0;
    pub const VEC_ISNULL: usize = 8;
    pub const VEC_DICT: usize = 16;
    pub const VEC_N: usize = 24;
    pub const VEC_OVF: usize = 32;
    pub const DICT_SIZE: usize = 72;
    pub const DICT_ID: usize = 0;
    pub const DICT_N: usize = 8;
    pub const DICT_OFF: usize = 16;
    pub const DICT_BYTES: usize = 24;
    pub const LBUF_SIZE: usize = 32;
    pub const LBUF_DATA: usize = 8;
    pub const LBUF_ISNULL: usize = 16;
    pub const LBUF_OVF: usize = 24;
    pub const SEL_SIZE: usize = 80;
    pub const SEL_KEEP: usize = 0;
    pub const SEL_COMPACT: usize = 8;
    pub const SEL_SKIPPED: usize = 48;
    pub const CONST_SIZE: usize = 16;
    pub const CONST_UNKNOWN: usize = 0;
    pub const CONST_ISNULL: usize = 1;
    pub const CONST_V: usize = 8;
    pub const ZONES_SIZE: usize = 2088;
}

/// Verified offsets of `SiftTblScan`, `SiftTblParallel`, `TupleTableSlot`, `HeapTupleData`.
pub(crate) mod scan_off {
    pub const BASE_RS_RD: usize = 0;
    pub const BASE_RS_SNAPSHOT: usize = 8;
    pub const BASE_RS_NKEYS: usize = 16;
    pub const BASE_RS_KEY: usize = 24;
    pub const BASE_RS_FLAGS: usize = 48;
    pub const BASE_RS_PARALLEL: usize = 56;
    pub const SCAN_SIZE: usize = 4464;
    pub const SCAN_OPS: usize = 64;
    pub const SCAN_ST: usize = 72;
    pub const SCAN_RS: usize = 80;
    pub const SCAN_RS_BOX: usize = 88;
    pub const SCAN_ROWCXT: usize = 96;
    pub const SCAN_DESC: usize = 104;
    pub const SCAN_SNAP_REG: usize = 112;
    pub const SCAN_NSEG: usize = 116;
    pub const SCAN_SEG: usize = 120;
    pub const SCAN_CURSOR: usize = 128;
    pub const SCAN_MAP: usize = 176;
    pub const SCAN_NDPAGES: usize = 4304;
    pub const SCAN_CUR: usize = 4312;
    pub const SCAN_CURV: usize = 4320;
    pub const SCAN_COPY: usize = 4328;
    pub const SCAN_NROWS: usize = 4336;
    pub const SCAN_REC: usize = 4344;
    pub const SCAN_DIR: usize = 4352;
    pub const SCAN_G: usize = 4360;
    pub const SCAN_WANT: usize = 4368;
    pub const SCAN_PAR: usize = 4376;
    pub const SCAN_AN_P: usize = 4384;
    pub const SCAN_AN_M: usize = 4392;
    pub const SCAN_AN_V: usize = 4400;
    pub const SCAN_AN_RANGES: usize = 4408;
    pub const SCAN_AN_NRANGES: usize = 4416;
    pub const SCAN_AN_KEEP: usize = 4420;
    pub const SCAN_AN_MASK: usize = 4424;
    pub const PAR_NEXT: usize = 24;
    pub const PAR_NUNITS: usize = 32;
    pub const PAR_NWBUF: usize = 40;
    pub const PAR_NSEGS: usize = 48;
    pub const PAR_DIR_LEN: usize = 56;
    pub const PAR_DATA: usize = 64;
    pub const SLOT_FLAGS: usize = 4;
    pub const SLOT_NVALID: usize = 6;
    pub const SLOT_OPS: usize = 8;
    pub const SLOT_DESC: usize = 16;
    pub const SLOT_VALUES: usize = 24;
    pub const SLOT_ISNULL: usize = 32;
    pub const SLOT_MCXT: usize = 40;
    pub const SLOT_TID: usize = 48;
    pub const SLOT_TABLE_OID: usize = 56;
    pub const HTUP_SELF: usize = 4;
    pub const HTUP_TABLE_OID: usize = 12;
}

/// Verified offsets of `SiftTblScanState` (size 40).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftTblScanState {
    pub st: *mut c_void,
    pub wbuf: *mut c_void,
    pub nwbuf: c_int,
    pub _pad: u32,
    pub vers: *mut c_void,
    pub snapshot: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CSiftColVerSum {
    pub any: bool,
    pub frozen_rows: bool,
    pub _pad: [u8; 2],
    pub xmin_lo: u32,
    pub xmin_hi: u32,
    pub cmin_hi: u32,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftColVisibility {
    pub sb: unsafe extern "C" fn(*mut c_void, u32, *mut u64),
    pub page: unsafe extern "C" fn(*mut c_void, u32, *mut u64) -> c_int,
    pub rows: *const c_void,
    pub arg: *mut c_void,
    pub stream: *const c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftColUnitRaw {
    pub _head: [u8; 8],
    pub sb: u32,
    pub nrows: u32,
    pub _pad: u32,
    pub nsu: u32,
    pub _tail: [u8; 16],
}

impl Default for CSiftColUnitRaw {
    fn default() -> Self {
        Self {
            _head: [0; 8],
            sb: 0,
            nrows: 0,
            _pad: 0,
            nsu: 0,
            _tail: [0; 16],
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CSiftColVecRaw {
    pub _pad0: u32,
    pub n: u32,
    pub _rest: [u8; 80],
}

impl Default for CSiftColVecRaw {
    fn default() -> Self {
        Self {
            _pad0: 0,
            n: u32::MAX,
            _rest: [0; 80],
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CSiftColSelRaw {
    pub _pad0: u32,
    pub nwords: u32,
    pub count: u32,
    pub _pad1: u32,
    pub bits: *mut u64,
}
