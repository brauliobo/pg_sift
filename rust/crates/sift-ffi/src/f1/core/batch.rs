//! C-ABI FFI exports for Format 1 decoded row batches (`src/col/f1/enc/enc.h`),
//! replacing `src/col/f1/batch/batch.c` and `src/col/f1/batch/int.h`.

use core::ffi::{c_char, c_int};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLS_VAR;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;
use sift_abi::ffi::CItemPointerData;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_codec::f8_key;
use sift_col_api::format::{SIFT_COL_DICT_MAX_BYTES, SIFT_COL_MAX_VALUE};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::{
    SiftCDictC, SiftColValueC, cdict_release, cdict_reset, sift_cdict_create, sift_cdict_find,
    sift_cleaf_label, sift_rs_cdict_intern,
};
use crate::am_table_ffi::host_helpers::{cstr_bytes, host_alloc, host_realloc};
use crate::f1::core::{
    MAX_HEAP_TUPLES_PER_PAGE, SIFT_COL_DICT_MAX_ENTRY, SIFT_SB_PAGES, SiftCValsC, SiftColBatchC,
    f1_limit, f1_log_string_overflow, words_of,
};

/// C-ABI mirror of `SiftColRow` in `src/col/api/leaf.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColRowC {
    pub tid: CItemPointerData,
    pub ncols: c_int,
    pub val: *mut SiftColValueC,
    pub elem: *mut *mut SiftColValueC,
}

const _: () = assert!(size_of::<SiftColRowC>() == 32);
const _: () = assert!(offset_of!(SiftColRowC, ncols) == 8);
const _: () = assert!(offset_of!(SiftColRowC, val) == 16);
const _: () = assert!(offset_of!(SiftColRowC, elem) == 24);

/// C-ABI mirror of `SiftColRowRef` in `src/col/f1/enc/enc.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColRowRefC {
    pub b: *const SiftColBatchC,
    pub row: u32,
}

#[repr(C)]
pub(crate) struct ElemBlockHeader {
    pub(crate) cap: usize,
}

#[inline]
pub(crate) fn tid_to_key(tid: CItemPointerData) -> u64 {
    let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
    (u64::from(blk) << 16) | u64::from(tid.ip_posid)
}

#[inline]
pub(crate) fn key_to_tid(key: u64) -> CItemPointerData {
    let blk = (key >> 16) as u32;
    CItemPointerData {
        bi_hi: (blk >> 16) as u16,
        bi_lo: blk as u16,
        ip_posid: (key & 0xFFFF) as u16,
    }
}

#[inline]
pub(crate) fn leaf_is_str(d: &SiftColDef) -> bool {
    d.store == SIFT_COLS_STR && d.kind == SIFT_COLK_SCALAR
}

#[inline]
fn block_sb(blk: u32) -> u32 {
    blk / (SIFT_SB_PAGES as u32)
}

#[inline]
fn regrow_in(mcxt: *mut HostMemCtx, ptr: *mut u8, bytes: usize) -> *mut u8 {
    if ptr.is_null() {
        // SAFETY: allocates in `mcxt`.
        unsafe { host_alloc(mcxt, bytes, 8, false) }.cast::<u8>()
    } else {
        // SAFETY: reallocates `ptr`.
        unsafe { host_realloc(ptr.cast(), bytes) }.cast::<u8>()
    }
}

/// Allocates a new `SiftColBatch` in `mcxt` (`sift_cbatch_create`).
///
/// # Safety
/// `mcxt` must be a valid `MemoryContext`; `schema` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_create(
    mcxt: *mut HostMemCtx,
    schema: *const SiftColSchema,
) -> *mut SiftColBatchC {
    if schema.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees valid `schema`.
    let sr = unsafe { &*schema };
    let ncols = sr.ncols.max(0) as usize;
    // SAFETY: allocates zeroed `SiftColBatchC` in `mcxt`.
    let b =
        unsafe { host_alloc(mcxt, size_of::<SiftColBatchC>(), 8, true) }.cast::<SiftColBatchC>();
    if b.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `b` is freshly allocated and writable.
    let br = unsafe { &mut *b };
    br.mcxt = mcxt;
    br.schema = schema;
    br.rowcap = 256;
    // SAFETY: allocates keys, col, dict arrays in `mcxt`.
    br.keys = unsafe { host_alloc(mcxt, (br.rowcap as usize) * size_of::<u64>(), 8, false) }
        .cast::<u64>();
    // SAFETY: allocates zeroed `SiftCValsC` array in `mcxt`.
    br.col = unsafe { host_alloc(mcxt, ncols.max(1) * size_of::<SiftCValsC>(), 8, true) }
        .cast::<SiftCValsC>();
    // SAFETY: allocates zeroed `SiftCDictC*` array in `mcxt`.
    br.dict = unsafe { host_alloc(mcxt, ncols.max(1) * size_of::<*mut SiftCDictC>(), 8, true) }
        .cast::<*mut SiftCDictC>();
    // SAFETY: `sr.cols` has `ncols` entries.
    let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
    for (i, cdef) in cols.iter().enumerate() {
        if leaf_is_str(cdef) {
            // SAFETY: creates batch dictionary in `mcxt`.
            let d = unsafe { sift_cdict_create(mcxt) };
            // SAFETY: `d` is valid; `sr.cols + i` stays live for schema lifetime.
            unsafe {
                (*d).leaf = sr.cols.add(i);
                *br.dict.add(i) = d;
            }
        }
        if cdef.kind == SIFT_COLK_GROUP {
            // SAFETY: allocates zeroed `eoff[rowcap + 1]` in `mcxt`.
            let eoff =
                unsafe { host_alloc(mcxt, ((br.rowcap as usize) + 1) * size_of::<u32>(), 4, true) }
                    .cast::<u32>();
            // SAFETY: `i < ncols`.
            unsafe { (*br.col.add(i)).eoff = eoff };
        }
    }
    b
}

/// Resets `b` for superblock `sb`, preserving allocated capacities (`sift_cbatch_reset`).
///
/// # Safety
/// `b` must be a valid `SiftColBatchC`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_reset(b: *mut SiftColBatchC, sb: u32) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `b`.
    let br = unsafe { &mut *b };
    br.sb = sb;
    br.nrows = 0;
    br.keyed = false;
    br.unsorted = false;
    br.hasver = false;
    if br.ndead > 0 && !br.dead.is_null() {
        // SAFETY: `br.dead` holds `br.deadrows / 64` words.
        unsafe { ptr::write_bytes(br.dead, 0, (br.deadrows / 64) as usize) };
    }
    br.ndead = 0;
    // SAFETY: `br.schema` is valid.
    let ncols = unsafe { (*br.schema).ncols }.max(0) as usize;
    for i in 0..ncols {
        // SAFETY: `i < ncols` and `v`'s bitmaps hold `v.n` elements.
        unsafe { super::reset_cvals_bitmaps(&mut *br.col.add(i), (*br.col.add(i)).n, true, false) };
        // SAFETY: `i < ncols`.
        let d = unsafe { *br.dict.add(i) };
        if !d.is_null() {
            // SAFETY: `d` is a valid `SiftCDictC`.
            unsafe { cdict_reset(d) };
        }
    }
}

pub(crate) fn batch_resize_rows_inner(b: &mut SiftColBatchC, rowcap: u32) {
    b.rowcap = rowcap;
    let rc = rowcap as usize;
    b.keys = regrow_in(b.mcxt, b.keys.cast(), rc * size_of::<u64>()).cast::<u64>();
    if !b.xmin.is_null() {
        b.xmin = regrow_in(b.mcxt, b.xmin.cast(), rc * size_of::<u32>()).cast::<u32>();
        b.cmin = regrow_in(b.mcxt, b.cmin.cast(), rc * size_of::<u32>()).cast::<u32>();
    }
    // SAFETY: `b.schema` is valid.
    let ncols = unsafe { (*b.schema).ncols }.max(0) as usize;
    for i in 0..ncols {
        // SAFETY: `i < ncols`.
        let v = unsafe { &mut *b.col.add(i) };
        if !v.eoff.is_null() {
            v.eoff = regrow_in(b.mcxt, v.eoff.cast(), (rc + 1) * size_of::<u32>()).cast::<u32>();
        }
    }
}

fn cvals_shrink(v: &mut SiftCValsC, cap: u32, vcap: usize) {
    let c = cap as usize;
    // SAFETY: reallocates arrays to smaller capacities.
    unsafe {
        v.key = host_realloc(v.key.cast(), c * size_of::<i64>()).cast::<i64>();
        if !v.nulls.is_null() {
            v.nulls = host_realloc(v.nulls.cast(), words_of(cap) * size_of::<u64>()).cast::<u64>();
        }
        if !v.ovf.is_null() {
            v.ovf = host_realloc(v.ovf.cast(), words_of(cap) * size_of::<u64>()).cast::<u64>();
        }
        if !v.otag.is_null() {
            v.otag = host_realloc(v.otag.cast(), c).cast::<u8>();
        }
        if !v.voff.is_null() {
            v.voff = host_realloc(v.voff.cast(), (c + 1) * size_of::<u32>()).cast::<u32>();
            v.vcap = vcap;
            v.vb = host_realloc(v.vb.cast(), vcap.max(1)).cast::<c_char>();
        }
    }
    v.cap = cap;
}

/// Resets `b` and shrinks overgrown arrays (`sift_cbatch_release`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_release(b: *mut SiftColBatchC) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `b`.
    let br = unsafe { &mut *b };
    // SAFETY: resets `b`.
    unsafe { sift_cbatch_reset(b, br.sb) };
    if br.rowcap > 256 {
        batch_resize_rows_inner(br, 256);
    }
    // SAFETY: `br.schema` is valid.
    let ncols = unsafe { (*br.schema).ncols }.max(0) as usize;
    for i in 0..ncols {
        // SAFETY: `i < ncols`.
        let d = unsafe { *br.dict.add(i) };
        if !d.is_null() {
            // SAFETY: `d` is valid.
            unsafe { cdict_release(d) };
        }
        // SAFETY: `i < ncols`.
        let v = unsafe { &mut *br.col.add(i) };
        if v.key.is_null() || v.cap <= 64 {
            continue;
        }
        cvals_shrink(v, 64, 1024);
    }
}

/// Reports memory held by batch arrays excluding string dictionaries (`sift_cbatch_bytes`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_bytes(b: *const SiftColBatchC) -> usize {
    if b.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `b`.
    let br = unsafe { &*b };
    let ver_sz = if !br.xmin.is_null() {
        2 * size_of::<u32>()
    } else {
        0
    };
    let mut m = (br.rowcap as usize) * (size_of::<u64>() + ver_sz);
    // SAFETY: `br.schema` is valid.
    let ncols = unsafe { (*br.schema).ncols }.max(0) as usize;
    for i in 0..ncols {
        // SAFETY: `i < ncols`.
        let v = unsafe { &*br.col.add(i) };
        m += (v.cap as usize) * (size_of::<i64>() + usize::from(!v.otag.is_null()))
            + usize::from(!v.nulls.is_null()) * words_of(v.cap) * size_of::<u64>()
            + usize::from(!v.ovf.is_null()) * words_of(v.cap) * size_of::<u64>()
            + if !v.eoff.is_null() {
                ((br.rowcap as usize) + 1) * size_of::<u32>()
            } else {
                0
            }
            + if !v.voff.is_null() {
                v.vcap + ((v.cap as usize) + 1) * size_of::<u32>()
            } else {
                0
            };
    }
    m
}

/// Trims batch array capacities down to current row/value counts (`sift_cbatch_trim`).
///
/// # Safety
/// `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_trim(b: *mut SiftColBatchC) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `b`.
    let br = unsafe { &mut *b };
    if br.nrows == 0 {
        return;
    }
    if br.rowcap > br.nrows {
        batch_resize_rows_inner(br, br.nrows);
    }
    // SAFETY: `br.schema` is valid.
    let ncols = unsafe { (*br.schema).ncols }.max(0) as usize;
    for i in 0..ncols {
        // SAFETY: `i < ncols`.
        let v = unsafe { &mut *br.col.add(i) };
        if v.n == 0 || v.cap <= v.n {
            continue;
        }
        let vcap = if !v.voff.is_null() {
            // SAFETY: `v.voff` has `v.n + 1` entries.
            (unsafe { *v.voff.add(v.n as usize) } as usize).max(1)
        } else {
            0
        };
        cvals_shrink(v, v.n, vcap);
    }
}

pub(crate) fn bitmap_set_inner(mcxt: *mut HostMemCtx, bits: &mut *mut u64, cap: u32, i: u32) {
    if bits.is_null() {
        // SAFETY: allocates zeroed bitmap in `mcxt`.
        *bits =
            unsafe { host_alloc(mcxt, words_of(cap) * size_of::<u64>(), 8, true) }.cast::<u64>();
    }
    // SAFETY: `i < cap` within `*bits`.
    unsafe { *(*bits).add((i >> 6) as usize) |= 1u64 << (i & 63) };
}

pub(crate) fn bitmap_set_range(
    mcxt: *mut HostMemCtx,
    bits: &mut *mut u64,
    cap: u32,
    mut i: u32,
    n: u32,
) {
    if bits.is_null() {
        // SAFETY: allocates zeroed bitmap in `mcxt`.
        *bits =
            unsafe { host_alloc(mcxt, words_of(cap) * size_of::<u64>(), 8, true) }.cast::<u64>();
    }
    let end = i + n;
    while i < end {
        let upto = end.min((i | 63) + 1);
        let len = upto - i;
        let mask = (if len == 64 {
            u64::MAX
        } else {
            (1u64 << len) - 1
        }) << (i & 63);
        // SAFETY: `i < cap`.
        unsafe { *(*bits).add((i >> 6) as usize) |= mask };
        i = upto;
    }
}

pub(crate) fn vals_resize_inner(mcxt: *mut HostMemCtx, v: &mut SiftCValsC, cap: u32) {
    let old_cap = v.cap;
    let c = cap as usize;
    v.key = regrow_in(mcxt, v.key.cast(), c * size_of::<i64>()).cast::<i64>();
    if !v.nulls.is_null() {
        let old_w = words_of(old_cap);
        let new_w = words_of(cap);
        // SAFETY: reallocates `v.nulls` and zeroes newly grown words.
        unsafe {
            v.nulls = host_realloc(v.nulls.cast(), new_w * size_of::<u64>()).cast::<u64>();
            if new_w > old_w {
                ptr::write_bytes(v.nulls.add(old_w), 0, new_w - old_w);
            }
        }
    }
    if !v.ovf.is_null() {
        let old_w = words_of(old_cap);
        let new_w = words_of(cap);
        // SAFETY: reallocates `v.ovf` and zeroes newly grown words.
        unsafe {
            v.ovf = host_realloc(v.ovf.cast(), new_w * size_of::<u64>()).cast::<u64>();
            if new_w > old_w {
                ptr::write_bytes(v.ovf.add(old_w), 0, new_w - old_w);
            }
        }
    }
    if !v.otag.is_null() {
        // SAFETY: reallocates `v.otag` and zeroes newly grown bytes.
        unsafe {
            v.otag = host_realloc(v.otag.cast(), c).cast::<u8>();
            if cap > old_cap {
                ptr::write_bytes(v.otag.add(old_cap as usize), 0, (cap - old_cap) as usize);
            }
        }
    }
    if !v.voff.is_null() {
        // SAFETY: reallocates `v.voff`.
        v.voff = unsafe { host_realloc(v.voff.cast(), (c + 1) * size_of::<u32>()) }.cast::<u32>();
    }
    v.cap = cap;
}

pub(crate) fn vals_reserve_inner(mcxt: *mut HostMemCtx, v: &mut SiftCValsC, extra: u32) {
    let mut cap = v.cap;
    if v.n + extra <= cap {
        return;
    }
    while v.n + extra > cap {
        cap = (cap * 2).max(64);
    }
    vals_resize_inner(mcxt, v, cap);
}

pub(crate) fn vals_put_inner(
    mcxt: *mut HostMemCtx,
    v: &mut SiftCValsC,
    key: i64,
    isnull: bool,
    ovf: bool,
    tag: u8,
) {
    if v.n == v.cap {
        vals_reserve_inner(mcxt, v, 1);
    }
    let idx = v.n;
    // SAFETY: `idx < v.cap`.
    unsafe { *v.key.add(idx as usize) = if isnull { 0 } else { key } };
    if isnull {
        bitmap_set_inner(mcxt, &mut v.nulls, v.cap, idx);
    }
    if ovf {
        bitmap_set_inner(mcxt, &mut v.ovf, v.cap, idx);
    }
    if tag != SIFT_COLTAG_UNKNOWN {
        if v.otag.is_null() {
            // SAFETY: allocates zeroed `otag[cap]` in `mcxt`.
            v.otag = unsafe { host_alloc(mcxt, v.cap as usize, 1, true) }.cast::<u8>();
        }
        // SAFETY: `idx < v.cap`.
        unsafe { *v.otag.add(idx as usize) = tag };
    }
    v.n += 1;
}

pub(crate) fn vals_put_var_inner(
    mcxt: *mut HostMemCtx,
    v: &mut SiftCValsC,
    leaf: *const SiftColDef,
    s: *const u8,
    mut len: u32,
    isnull: bool,
    ovf: bool,
    tag: u8,
) -> Result<(), SiftError> {
    let start = if v.n == 0 {
        0
    } else {
        // SAFETY: `v.voff` has `v.n + 1` entries.
        unsafe { *v.voff.add(v.n as usize) }
    };
    if isnull {
        len = 0;
    }
    if u64::from(start) + u64::from(len) > (i32::MAX as u64) {
        // SAFETY: `leaf` is valid.
        let label = String::from_utf8_lossy(unsafe { cstr_bytes(sift_cleaf_label(leaf)) });
        return Err(SiftError::limit(
            format!("the variable-length values of one unit of {label} exceed 2 GB"),
            "Leave the column out of the index, or index left(column, N) or a hash of it.",
        ));
    }
    if v.voff.is_null() {
        // SAFETY: allocates `voff[cap + 1]` in `mcxt`.
        v.voff = unsafe { host_alloc(mcxt, ((v.cap as usize) + 1) * size_of::<u32>(), 4, false) }
            .cast::<u32>();
        // SAFETY: `v.voff` has at least 1 entry.
        unsafe { *v.voff = 0 };
    }
    if v.n == v.cap {
        let next_cap = (v.cap * 2).max(64);
        // SAFETY: reallocates `v.voff` for `next_cap + 1` entries.
        v.voff =
            unsafe { host_realloc(v.voff.cast(), ((next_cap as usize) + 1) * size_of::<u32>()) }
                .cast::<u32>();
    }
    vals_put_inner(mcxt, v, i64::from(len), isnull, ovf, tag);
    let need = (start as usize) + (len as usize);
    if v.vb.is_null() || need > v.vcap {
        v.vcap = (v.vcap * 2).max(1024).max(need);
        v.vb = regrow_in(mcxt, v.vb.cast(), v.vcap).cast::<c_char>();
    }
    if len > 0 && !s.is_null() {
        // SAFETY: `v.vb + start` has `len` writable bytes; `s` has `len` readable bytes.
        unsafe { ptr::copy_nonoverlapping(s, v.vb.cast::<u8>().add(start as usize), len as usize) };
    }
    // SAFETY: `v.n` is within `v.cap`.
    unsafe { *v.voff.add(v.n as usize) = start + len };
    Ok(())
}

pub(crate) fn batch_check_key_inner(
    b: &SiftColBatchC,
    key: u64,
    first: bool,
    prev: u64,
) -> Result<(), SiftError> {
    let blk = (key >> 16) as u32;
    let off = (key & 0xFFFF) as u32;
    if !b.keyed && block_sb(blk) != b.sb {
        return Err(SiftError::InvalidParam {
            msg: format!("sift_col: row {blk}/{off} is outside superblock {}", b.sb),
        });
    }
    if !(1..=MAX_HEAP_TUPLES_PER_PAGE).contains(&off) {
        return Err(SiftError::InvalidParam {
            msg: format!("sift_col: row offset {off} is not a heap offset"),
        });
    }
    if !b.unsorted && !first && key <= prev {
        return Err(SiftError::InvalidParam {
            msg: "sift_col: rows must be added in ascending TID order".to_owned(),
        });
    }
    Ok(())
}

pub(crate) fn batch_check_keys_inner(
    b: &SiftColBatchC,
    n: u32,
    checked: bool,
) -> Result<(), SiftError> {
    // SAFETY: `b.keys` holds at least `b.nrows + n` entries.
    let k = unsafe { slice::from_raw_parts(b.keys.add(b.nrows as usize), n as usize) };
    let prev = if b.nrows > 0 {
        // SAFETY: `b.nrows > 0`.
        unsafe { *b.keys.add((b.nrows - 1) as usize) }
    } else {
        0
    };
    let mut last = prev;
    let mut mn = u64::MAX;
    let mut mx = 0u64;
    let mut wrongsb = 0u64;
    let mut unordered = false;
    if !checked {
        for &kv in k {
            mn = mn.min(kv & 0xFFFF);
            mx = mx.max(kv & 0xFFFF);
            wrongsb |= u64::from(block_sb((kv >> 16) as u32) ^ b.sb);
        }
    }
    if !b.unsorted {
        for &kv in k {
            if kv <= last {
                unordered = true;
            }
            last = kv;
        }
    }
    if (!checked
        && (mn < 1 || mx > u64::from(MAX_HEAP_TUPLES_PER_PAGE) || (!b.keyed && wrongsb != 0)))
        || unordered
    {
        for (i, &kv) in k.iter().enumerate() {
            batch_check_key_inner(
                b,
                kv,
                b.nrows + (i as u32) == 0,
                if i > 0 { k[i - 1] } else { prev },
            )?;
        }
    }
    Ok(())
}

pub(crate) fn batch_reserve_rows_inner(b: &mut SiftColBatchC, extra: u32) {
    let mut cap = b.rowcap;
    if b.nrows + extra <= cap {
        return;
    }
    while b.nrows + extra > cap {
        cap *= 2;
    }
    batch_resize_rows_inner(b, cap);
}

pub(crate) fn batch_row_begin_inner(b: &mut SiftColBatchC, key: u64) -> Result<(), SiftError> {
    let prev = if b.nrows > 0 {
        // SAFETY: `b.nrows > 0`.
        unsafe { *b.keys.add((b.nrows - 1) as usize) }
    } else {
        0
    };
    batch_check_key_inner(b, key, b.nrows == 0, prev)?;
    if b.nrows == b.rowcap {
        batch_reserve_rows_inner(b, 1);
    }
    // SAFETY: `b.nrows < b.rowcap`.
    unsafe { *b.keys.add(b.nrows as usize) = key };
    Ok(())
}

/// Sets the insert transaction/command version of row `r` (`sift_cbatch_set_ver`).
///
/// # Safety
/// `b` must be valid and `r < b.rowcap`.
pub unsafe extern "C" fn sift_cbatch_set_ver(b: *mut SiftColBatchC, r: u32, xmin: u32, cmin: u32) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `b`.
    let br = unsafe { &mut *b };
    if !br.hasver {
        if xmin == 0 {
            return;
        }
        let rc = br.rowcap as usize;
        if br.xmin.is_null() {
            // SAFETY: allocates `xmin` and `cmin` arrays in `br.mcxt`.
            br.xmin = unsafe { host_alloc(br.mcxt, rc * size_of::<u32>(), 4, true) }.cast::<u32>();
            // SAFETY: allocates `cmin` array in `br.mcxt`.
            br.cmin = unsafe { host_alloc(br.mcxt, rc * size_of::<u32>(), 4, true) }.cast::<u32>();
        } else {
            // SAFETY: `br.xmin` and `br.cmin` hold `rc` u32s.
            unsafe {
                ptr::write_bytes(br.xmin, 0, rc);
                ptr::write_bytes(br.cmin, 0, rc);
            }
        }
        br.hasver = true;
    }
    // SAFETY: `r < br.rowcap`.
    unsafe {
        *br.xmin.add(r as usize) = xmin;
        *br.cmin.add(r as usize) = if xmin != 0 { cmin } else { 0 };
    }
}

pub(crate) fn batch_group_end_inner(b: &mut SiftColBatchC, group: usize, count: u32) {
    // SAFETY: `group < ncols` and `b.nrows + 1 <= b.rowcap`.
    unsafe {
        let eoff = (*b.col.add(group)).eoff;
        *eoff.add(b.nrows as usize + 1) = *eoff.add(b.nrows as usize) + count;
    }
}

fn inline_fits(b: &SiftColBatchC, id: usize, len: u32) -> bool {
    let cap = (SIFT_COL_MAX_VALUE as u64).saturating_sub(32 << 20);
    let mut total = u64::from(len);
    // SAFETY: `b.schema` is valid.
    let sr = unsafe { &*b.schema };
    let ncols = sr.ncols.max(0) as usize;
    let dict_lim = f1_limit(c"dict_bytes", SIFT_COL_DICT_MAX_BYTES as i64).max(0) as u64;
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let cv = unsafe { &*b.col.add(c) };
        // SAFETY: `c < ncols`.
        let store = unsafe { (*sr.cols.add(c)).store };
        // SAFETY: `c < ncols`.
        let d = unsafe { *b.dict.add(c) };
        if store == SIFT_COLS_VAR {
            if cv.n > 0 && !cv.voff.is_null() {
                // SAFETY: `cv.voff` has `cv.n + 1` entries.
                total += u64::from(unsafe { *cv.voff.add(cv.n as usize) });
            }
        } else if !d.is_null() {
            // SAFETY: `d` is valid.
            let dnbytes = unsafe { (*d).nbytes as u64 };
            if cv.str_long || c == id || dnbytes > dict_lim {
                total += cv.str_bytes;
            }
        }
    }
    total <= cap
}

pub(crate) fn leaf_fits_inner(b: &mut SiftColBatchC, id: usize, s: *const u8, len: u32) -> bool {
    // SAFETY: `id < ncols`.
    let d = unsafe { *b.dict.add(id) };
    // SAFETY: `id < ncols`.
    let v = unsafe { &*b.col.add(id) };
    let budget = f1_limit(c"unit_bytes", SIFT_COL_MAX_VALUE as i64);
    let dict_entry_lim = f1_limit(c"dict_entry", i64::from(SIFT_COL_DICT_MAX_ENTRY)).max(0) as u32;
    let dict_bytes_lim = f1_limit(c"dict_bytes", SIFT_COL_DICT_MAX_BYTES as i64).max(0) as u64;
    let used = if !d.is_null() {
        // SAFETY: `d` is valid.
        unsafe { (*d).nbytes as u64 }
    } else if v.n == 0 || v.voff.is_null() {
        0
    } else {
        // SAFETY: `v.voff` has `v.n + 1` entries.
        u64::from(unsafe { *v.voff.add(v.n as usize) })
    };
    let in_dict = !d.is_null()
        && (s.is_null() || {
            // SAFETY: `d` and `s[..len]` are valid.
            unsafe { sift_cdict_find(d, s.cast::<c_char>(), len) >= 0 }
        });
    let be_inline = d.is_null()
        || v.str_long
        || len > dict_entry_lim
        || (!in_dict && used + u64::from(len) > dict_bytes_lim);
    if (in_dict || used + u64::from(len) <= (budget.max(0) as u64))
        && (!be_inline || inline_fits(b, id, len))
    {
        return true;
    }
    // SAFETY: `id < ncols`.
    let vm = unsafe { &mut *b.col.add(id) };
    if !vm.noted {
        vm.noted = true;
        // SAFETY: `b.schema` and `sr.cols[id]` are valid.
        let def = unsafe { &*(*b.schema).cols.add(id) };
        // SAFETY: emits NOTICE + HINT via PG `ereport`.
        unsafe {
            f1_log_string_overflow(id as c_int, c_int::from(def.attno), def.path, budget);
        }
    }
    false
}

pub(crate) fn str_record_inner(b: &mut SiftColBatchC, id: usize, len: u32) {
    // SAFETY: `id < ncols`.
    let v = unsafe { &mut *b.col.add(id) };
    v.str_bytes += u64::from(len);
    let lim = f1_limit(c"dict_entry", i64::from(SIFT_COL_DICT_MAX_ENTRY)).max(0) as u32;
    if len > lim {
        v.str_long = true;
    }
}

pub(crate) fn intern_checked(d: *mut SiftCDictC, s: *const u8, len: u32) -> Result<u32, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `d` and `s[..len]` are valid.
    let code = unsafe { sift_rs_cdict_intern(d, s.cast::<c_char>(), len, &mut eb) };
    if code == u32::MAX && eb.status != SiftStatus::Ok as u32 {
        return Err(SiftError::from_err_buf(
            SiftStatus::from_u32(eb.status),
            &eb,
        ));
    }
    Ok(code)
}

pub(crate) fn put_value_inner(
    b: &mut SiftColBatchC,
    id: usize,
    v_in: &SiftColValueC,
) -> Result<(), SiftError> {
    // SAFETY: `b.schema` and `cols[id]` are valid.
    let def_ptr = unsafe { (*b.schema).cols.add(id) };
    // SAFETY: `def_ptr` is valid.
    let store = unsafe { (*def_ptr).store };
    // SAFETY: `id < ncols`.
    let dict = unsafe { *b.dict.add(id) };
    let mut v = *v_in;
    let mut isnull = v.isnull || v.overflow;
    if (store == SIFT_COLS_VAR || !dict.is_null())
        && !isnull
        && !leaf_fits_inner(b, id, v.as_str_ptr(), v.len)
    {
        v = SiftColValueC {
            v: 0,
            len: 0,
            lo: 0,
            isnull: true,
            overflow: true,
            xp: ptr::null(),
            xplen: 0,
            tag: SIFT_COLTAG_UNKNOWN,
        };
        isnull = true;
    }
    let mcxt = b.mcxt;
    if store == SIFT_COLS_VAR {
        // SAFETY: `id < ncols`.
        let cv = unsafe { &mut *b.col.add(id) };
        return vals_put_var_inner(
            mcxt,
            cv,
            def_ptr,
            v.as_str_ptr(),
            v.len,
            isnull,
            v.overflow,
            v.tag,
        );
    }
    let key = if isnull {
        0i64
    } else {
        match store {
            SIFT_COLS_INT => v.v as i64,
            SIFT_COLS_STR => {
                let code = intern_checked(dict, v.as_str_ptr(), v.len)?;
                str_record_inner(b, id, v.len);
                i64::from(code)
            }
            _ => f8_key(f64::from_bits(v.v as u64)),
        }
    };
    // SAFETY: `id < ncols`.
    let cv = unsafe { &mut *b.col.add(id) };
    vals_put_inner(mcxt, cv, key, isnull, v.overflow, v.tag);
    Ok(())
}
