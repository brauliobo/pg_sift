//! Live C-ABI cutover replacing `src/col/f2/rowbuf/{rowbuf,cluster}.c`.

pub use sift_abi::format::{SIFT_BOUND_BYTES, SIFT_BOUND_COMPS, SIFT_KEY_ORDER_MAX};
pub mod api;
pub mod buf;
pub mod buf_granule;
pub mod cluster;
pub mod cluster_run;

#[allow(unused_imports)]
pub use buf::*;
#[allow(unused_imports)]
pub use buf_granule::*;
#[allow(unused_imports)]
pub use cluster::*;
#[allow(unused_imports)]
pub use cluster_run::*;

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2d_storage_ffi::abi::CColIn;
use crate::f2d_storage_ffi::granule_abi::{CChunkOpts, CChunkRef, CStringInfoData};

pub const SIFT_MANIFEST_TIME_COLS: usize = 2;
pub const SIFT_CHINT_ASTEXT: u8 = 128;
pub const FROZEN_TRANSACTION_ID: u32 = 2;

/// C-ABI mirror of `SiftCell` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCell {
    pub isnull: bool,
    pub tag: u8,
    pub _pad0: [u8; 6],
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
    pub slen: u32,
    pub _pad1: u32,
    pub xp: *const c_char,
    pub xplen: u32,
    pub _pad2: u32,
}

impl Default for CCell {
    fn default() -> Self {
        Self {
            isnull: false,
            tag: 0,
            _pad0: [0; 6],
            i: 0,
            f: 0.0,
            s: core::ptr::null(),
            slen: 0,
            _pad1: 0,
            xp: core::ptr::null(),
            xplen: 0,
            _pad2: 0,
        }
    }
}

/// C-ABI mirror of `SiftPartSpec` (176 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPartSpec {
    pub ncols: c_int,
    pub _pad0: c_int,
    pub kinds: *const c_int,
    pub nsort: c_int,
    pub _pad1: c_int,
    pub sort_cols: *const u16,
    pub sort_flags: [u8; SIFT_KEY_ORDER_MAX],
    pub sort_without_tid: bool,
    pub preagg: bool,
    pub _pad2: [u8; 6],
    pub preagg_decl: *const c_void,
    pub hints: *const u8,
    pub scales: *const u8,
    pub key_leaf: *const bool,
    pub map_key: *const bool,
    pub time_col: c_int,
    pub time_cols: [c_int; SIFT_MANIFEST_TIME_COLS],
    pub compress_alg: c_int,
    pub parent: *const i16,
    pub kll: *const c_void,
    pub skip_decl: *const u8,
    pub col_ids: *const c_void,
    pub ncol_ids: c_int,
    pub _pad3: c_int,
    pub defaults: *const c_void,
    pub defaults_len: u64,
    pub defaults_stamp: u32,
    pub _pad4: u32,
    pub spec_gen: u64,
}

/// C-ABI mirror of `SiftRowBuf` (272 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRowBuf {
    pub ncols: c_int,
    pub _pad0: c_int,
    pub kinds: *mut c_int,
    pub n: c_int,
    pub max: c_int,
    pub tid: *mut u64,
    pub xmin: *mut u32,
    pub cmin: *mut u32,
    pub subxid: *mut u32,
    pub keys: *mut [u8; SIFT_BOUND_BYTES],
    pub i: *mut *mut i64,
    pub f: *mut *mut f64,
    pub s: *mut *mut *const c_char,
    pub slen: *mut *mut u32,
    pub isnull: *mut *mut bool,
    pub tag: *mut *mut u8,
    pub xpay: *mut *mut *const c_char,
    pub xplen: *mut *mut u32,
    pub parent: *mut i16,
    pub ngroups: i16,
    pub _pad1: [u8; 6],
    pub groups: *mut i16,
    pub child_off: *mut i16,
    pub children: *mut i16,
    pub estart: *mut *mut u32,
    pub nelem: *mut u32,
    pub ecap: *mut u32,
    pub dropped_refs: bool,
    pub _pad2: [u8; 7],
    pub mem_bytes: u64,
    pub row_slot_bytes: u32,
    pub _pad3: u32,
    pub cx: *mut c_void,
    pub strs: [u8; 48],
}

/// C-ABI mirror of `SiftClusterGate` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CClusterGate {
    pub probes: u32,
    pub since: u32,
    pub moved: bool,
    pub _pad: [u8; 3],
}

/// C-ABI mirror of `SiftGranuleKeyRange` (160 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CGranuleKeyRange {
    pub lo: [u8; SIFT_BOUND_BYTES],
    pub hi: [u8; SIFT_BOUND_BYTES],
    pub plo: [u8; SIFT_BOUND_BYTES],
    pub phi: [u8; SIFT_BOUND_BYTES],
}

/// C-ABI mirror of `SiftCodeMap` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCodeMap {
    pub to: *const u32,
    pub n: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftColRemap` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CColRemap {
    pub ncols: c_int,
    pub _pad0: c_int,
    pub phys: *const i16,
    pub missing: *const CCell,
    pub num64_scale: *const i16,
    pub incomplete: bool,
    pub _pad1: [u8; 7],
}

/// C-ABI mirror of `SiftRowVer` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRowVer {
    pub xmin: u32,
    pub cmin: u32,
}

/// C-ABI mirror of `SiftRows` (320 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRows {
    pub nrows: c_int,
    pub ncols: c_int,
    pub tid: *const u64,
    pub xmin: *const u32,
    pub cmin: *const u32,
    pub cols: *const CColIn,
    pub keys: *const [u8; SIFT_BOUND_BYTES],
    pub sort_cols: *const u16,
    pub sort_flags: *const u8,
    pub nsort: c_int,
    pub _pad0: c_int,
    pub key_lo: *const u8,
    pub key_hi: *const u8,
    pub preagg: bool,
    pub defer_preagg: bool,
    pub _pad1: [u8; 6],
    pub preagg_decl: *const c_void,
    pub derived: *mut c_void,
    pub preagg_share: *mut c_void,
    pub map_key: *const bool,
    pub time_col: c_int,
    pub time_cols: [c_int; SIFT_MANIFEST_TIME_COLS],
    pub part_flags: u32,
    pub compress_alg: c_int,
    pub _pad2: c_int,
    pub adopt_dicts: *const c_void,
    pub adopt_str_dicts: bool,
    pub _pad3: [u8; 7],
    pub kll: *const c_void,
    pub skip_decl: *const u8,
    pub col_ids: *const c_void,
    pub ncol_ids: c_int,
    pub _pad4: c_int,
    pub sources: *const c_void,
    pub source_order: bool,
    pub _pad5: [u8; 3],
    pub nsource_gens: c_int,
    pub granule_ends: *const u32,
    pub ngranule_ends: c_int,
    pub _pad6: c_int,
    pub compact_lineage: *const c_void,
    pub compact_lineage_len: u64,
    pub transform_event: *const c_void,
    pub transform_event_len: u64,
    pub granule_state: *const c_void,
    pub granule_state_len: u64,
    pub bulk_tail: bool,
    pub _pad7: [u8; 7],
    pub defaults: *const c_void,
    pub defaults_len: u64,
    pub defaults_stamp: u32,
    pub _pad8: u32,
    pub admission: *const c_void,
}

const _: () = assert!(core::mem::size_of::<CCell>() == 56);
const _: () = assert!(core::mem::size_of::<CPartSpec>() == 176);
const _: () = assert!(core::mem::size_of::<CRowBuf>() == 272);
const _: () = assert!(core::mem::size_of::<CClusterGate>() == 12);
const _: () = assert!(core::mem::size_of::<CGranuleKeyRange>() == 160);
const _: () = assert!(core::mem::size_of::<CCodeMap>() == 16);
const _: () = assert!(core::mem::size_of::<CColRemap>() == 40);
const _: () = assert!(core::mem::size_of::<CRows>() == 320);

#[inline]
pub(crate) fn rowbuf_is_child(rb: &CRowBuf, c: usize) -> bool {
    // SAFETY: `rb.parent` has `rb.ncols` entries when non-null.
    !rb.parent.is_null() && unsafe { *rb.parent.add(c) } >= 0
}

#[inline]
pub(crate) fn rowbuf_is_group(rb: &CRowBuf, c: usize) -> bool {
    // SAFETY: `rb.estart` has `rb.ncols` entries when non-null.
    !rb.estart.is_null() && !unsafe { *rb.estart.add(c) }.is_null()
}

#[inline]
pub(crate) fn spec_int_keys(spec: &CPartSpec) -> c_int {
    let mut n = 0;
    while n < spec.nsort {
        // SAFETY: `spec.sort_cols` has `spec.nsort` entries and `spec.kinds` has `spec.ncols`.
        let col = unsafe { *spec.sort_cols.add(n as usize) } as usize;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { *spec.kinds.add(col) }
            != crate::r3_f2_gp_ffi::granule_abi::SIFT_CELL_INT as c_int
        {
            break;
        }
        n += 1;
    }
    n
}

/// Resets a PostgreSQL `MemoryContext` via canonical `host_pg/primitives.c`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_ctx_reset(cx: *mut c_void) {
    // SAFETY: delegates to canonical `sift_host_pg_mcxt_reset`.
    unsafe { crate::r3_f2_pc_ffi::pg_mcxt_reset(cx) };
}

/// Deletes a PostgreSQL `MemoryContext` via canonical `host_pg/primitives.c`.
///
/// # Safety
/// `cx` must be null or a valid PostgreSQL `MemoryContext`.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_ctx_delete(cx: *mut c_void) {
    // SAFETY: delegates to canonical `sift_host_pg_mcxt_delete`.
    unsafe { crate::r3_f2_pc_ffi::pg_mcxt_delete(cx) };
}

unsafe extern "C" {
    fn sift_r3_host_alloc_exact_cx(
        parent: *mut c_void,
        name: *const c_char,
        out: *mut *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

/// Creates a PG AllocSet context with exact block sizes in `CurrentMemoryContext`.
///
/// # Safety
/// `name` must be a valid NUL-terminated C string; `err` must be valid.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_ctx_create_exact(
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut cx = core::ptr::null_mut();
    // SAFETY: `sift_r3_host_alloc_exact_cx` runs under `SIFT_HOST_TRY`.
    let st = unsafe {
        let cur = crate::f2d_storage_ffi::abi::sift_f2d_current_mcxt().cast();
        sift_r3_host_alloc_exact_cx(cur, name, &mut cx, err)
    };
    if st == SiftStatus::Ok {
        cx
    } else {
        core::ptr::null_mut()
    }
}

/// Creates a PG AllocSet context under `parent`.
///
/// # Safety
/// `parent` must be a valid PG `MemoryContext`; `name` a C string; `err` valid.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_ctx_create(
    parent: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: delegates to `sift_f2d_mcxt_create` (`SIFT_HOST_TRY`-guarded).
    unsafe { crate::f2d_storage_ffi::abi::sift_f2d_mcxt_create(parent.cast(), name, err).cast() }
}

/// Allocates `bytes` in PG `MemoryContext` `cx` (supports huge and zeroed allocations).
///
/// # Safety
/// `cx` must be null or a valid PG `MemoryContext`; `err` valid.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_alloc(
    cx: *mut c_void,
    bytes: usize,
    zero: bool,
    _huge: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: `sift_f2d_alloc_huge` uses `MemoryContextAllocHuge` under `SIFT_HOST_TRY`.
    unsafe { crate::f2d_storage_ffi::abi::sift_f2d_alloc_huge(cx.cast(), bytes, zero, err) }
}

/// Reallocates `ptr` to `bytes` via `repalloc_huge`.
///
/// # Safety
/// `ptr` must be a valid PG allocation; `err` valid.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_repalloc_huge(
    ptr: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    // SAFETY: delegates to `sift_f2d_repalloc_huge` (`SIFT_HOST_TRY`-guarded).
    unsafe { crate::f2d_storage_ffi::abi::sift_f2d_repalloc_huge(ptr, bytes, err) }
}

/// Initializes a `SiftStrArena` in Rust.
///
/// # Safety
/// `arena` must point to writable `CStrArena`; `cx` must be a valid `MemoryContext`.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_str_arena_init(arena: *mut c_void, cx: *mut c_void) {
    // SAFETY: direct Rust call to `sift_str_arena_init`.
    unsafe { crate::f2d_storage_ffi::f2_root_ffi::sift_str_arena_init(arena.cast(), cx.cast()) };
}

/// Copies a string into a `SiftStrArena` in Rust.
///
/// # Safety
/// `arena`, `s`, `out`, `err` must satisfy the `SiftStrArena` C-ABI contract.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_str_arena_copy(
    arena: *mut c_void,
    s: *const c_char,
    len: u32,
    out: *mut *const c_char,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: direct Rust call to `sift_str_arena_copy`.
    let p =
        unsafe { crate::f2d_storage_ffi::f2_root_ffi::sift_str_arena_copy(arena.cast(), s, len) };
    // SAFETY: `out` is writable.
    unsafe { *out = p };
    SiftStatus::Ok
}

/// Returns the effective `rowbuf_rows` limit.
///
/// # Safety
/// Safe to call from PostgreSQL backend context.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_row_cap() -> i64 {
    // SAFETY: reads `rowbuf_rows` limit via `sift_host_limit_get`.
    unsafe { crate::c_host::sift_host_limit_get(c"rowbuf_rows".as_ptr(), 26_843_545) }
}

/// Returns the effective `rowbuf_elems` limit.
///
/// # Safety
/// Safe to call from PostgreSQL backend context.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_elem_cap() -> u64 {
    // SAFETY: reads `rowbuf_elems` limit via `sift_host_limit_get`.
    unsafe { crate::c_host::sift_host_limit_get(c"rowbuf_elems".as_ptr(), 134_217_727) as u64 }
}

/// Returns the effective `f2_granule_rows` limit.
///
/// # Safety
/// Safe to call from PostgreSQL backend context.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_granule_rows() -> c_int {
    // SAFETY: reads `f2_granule_rows` limit via `sift_host_limit_get`.
    unsafe { crate::c_host::sift_host_limit_get(c"f2_granule_rows".as_ptr(), 8192) as c_int }
}

/// Converts a scaled `int64` numeric into a PostgreSQL varlena `Datum` pointer and byte length.
///
/// # Safety
/// `out_ptr`, `out_len`, and `err` must be valid writable pointers.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_num64_datum_try(
    v: i64,
    scale: u8,
    out_ptr: *mut *const c_char,
    out_len: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut d = 0u64;
    // SAFETY: `sift_r3_rs_num64_datum` runs under `SIFT_HOST_TRY`.
    let st = unsafe {
        crate::r3_f2as_ffi::store_schema_ops::sift_r3_rs_num64_datum(v, scale, &mut d, err)
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let p = d as usize as *const u8;
    // SAFETY: `p` is a valid inline PG numeric varlena allocated by `sift_r3_rs_num64_datum`.
    let len = unsafe {
        let b0 = *p;
        if (b0 & 1) != 0 {
            u32::from(b0 >> 1)
        } else {
            let hdr = u32::from_ne_bytes([*p, *p.add(1), *p.add(2), *p.add(3)]);
            (hdr >> 2) & 0x3FFF_FFFF
        }
    };
    // SAFETY: caller provides writable `out_ptr` and `out_len`.
    unsafe {
        *out_ptr = p.cast::<c_char>();
        *out_len = len;
    }
    SiftStatus::Ok
}

/// Encodes `tids[0..n)` directly in Rust and appends the encoded chunk body to PG `StringInfo`.
///
/// # Safety
/// `s`, `tids`, `rf`, `opt`, and `err` must uphold the C-ABI contract of `sift_chunk_put_tids`.
#[inline]
pub unsafe extern "C" fn sift_r3_rb_chunk_put_tids_try(
    s: *mut CStringInfoData,
    tids: *const u64,
    n: c_int,
    rf: *mut CChunkRef,
    opt: *const CChunkOpts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::flip3_f2_storage::codec_ffi::sift_rs_cc_buf_free;
    use crate::flip3_f2_storage::granule_tid_ffi::{CSiftChunkRef, sift_rs_chunk_put_tids};

    let mut ptr: *mut u8 = core::ptr::null_mut();
    let mut len: usize = 0;
    let mut cap: usize = 0;
    // SAFETY: `opt` is valid; `CChunkRef` and `CSiftChunkRef` are layout-identical 16-byte structs.
    let o = unsafe { &*opt };
    let mut cref = CSiftChunkRef::default();
    // SAFETY: direct Rust call to `sift_rs_chunk_put_tids`.
    let st = unsafe {
        sift_rs_chunk_put_tids(
            tids,
            n,
            o.tier,
            o.alg,
            o.framed,
            o.framed_large,
            &mut cref,
            &mut ptr,
            &mut len,
            &mut cap,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    if !rf.is_null() {
        // SAFETY: `rf` is writable.
        unsafe {
            *rf = CChunkRef {
                off: cref.off,
                len: cref.len,
                enc: cref.enc,
                flags: cref.flags,
                nnonnull: cref.nnonnull,
            };
        }
    }
    let st2 = if len > 0 {
        // SAFETY: `sift_host_stringinfo_append` is `SIFT_HOST_TRY`-guarded.
        unsafe { crate::c_host::sift_host_stringinfo_append(s.cast(), ptr, len, err) }
    } else {
        SiftStatus::Ok
    };
    // SAFETY: releases Rust-owned buffer allocated by `sift_rs_chunk_put_tids`.
    unsafe { sift_rs_cc_buf_free(ptr, len, cap) };
    st2
}
