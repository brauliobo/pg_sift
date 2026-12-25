//! Live C-ABI cutover for `src/col/f2/point_dir.c` (`SEC_POINT`, `PNTD` v2),
//! delegating core hashing and bucketing math to `sift_f2_part::point_dir`.

use core::cmp::Ordering;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::col::{
    SIFT_COLD_ASTEXT, SIFT_COLOP_EQ, SIFT_COLOP_IN, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLT_TEXT,
    SIFT_COLT_UUID,
};

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_part::point_dir::{
    SIFT_PCOL_UNIQUE, SIFT_POINT_LOAD, SIFT_POINT_MAGIC, SIFT_POINT_MAX_COLS, SIFT_POINT_MAX_COMP,
    SIFT_POINT_MAX_PCT, SIFT_POINT_MAX_VALUES, SIFT_POINT_MIN_ROWS, SIFT_POINT_NO_LEAF,
    SIFT_POINT_ROW_BITS, SIFT_POINT_VERSION, point_bucket, point_column_buckets, point_hash_bytes,
    point_hash_combine, point_hash_i64,
};
use sift_f2_wire::tags::SiftSectionTag;

use crate::f2d_storage_ffi::abi::{
    CColPred, CColValue, CSecDirEntry, PG_MAX_ALLOC_SIZE, SIFT_CELL_INT, SIFT_CELL_STR,
    SIFT_CHINT_AUTO, SIFT_CHINT_UUID, pg_alloc, pg_free, sift_f2d_part_read_sec_bytes_try,
    sift_f2d_part_section, sift_f2d_undecided,
};
use crate::f2d_storage_ffi::abi_structs::{CSiftColIn, CSiftColSchema, CSiftRows};
use crate::f2d_storage_ffi::{corrupt_err, err_from_buf, oom_err};
use crate::ffi_guard;

const POINT_POOL: usize = 6;
const SIFT_POINT_SAMPLE: usize = 4096;
const SIFT_POINT_ROWS_MAX: usize = 2048;
const SEC_POINT: u16 = SiftSectionTag::SecPoint as u16;
const SIFT_PK_INT64: u8 = 1;
const SIFT_PK_UUID16: u8 = 2;
const SIFT_PK_TEXT: u8 = 3;
const SIFT_PK_COMPOSITE: u8 = 4;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPointHdr {
    pub magic: u32,
    pub version: u16,
    pub ncols: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPointCol {
    pub leaves: [u16; SIFT_POINT_MAX_COMP],
    pub key_kind: u8,
    pub nleaves: u8,
    pub flags: u16,
    pub log2_buckets: u32,
    pub nentries: u32,
    pub off_buckets: u32,
    pub off_entries: u32,
    pub pad: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPointDir {
    pub sec: CSecDirEntry,
    pub hdr: CPointHdr,
    pub cols: [CPointCol; SIFT_POINT_MAX_COLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPointCands {
    pub n: u32,
    pub _pad0: u32,
    pub rref: *mut u32,
    pub pred: *const CColPred,
    pub vals: *mut CColValue,
    pub nvals: c_int,
    pub pred_idx: c_int,
    pub is_str: bool,
    pub _pad1: [u8; 7],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct CStrCell {
    p: *const c_char,
    len: u32,
    isnull: bool,
    _pad: [u8; 3],
}

const _: () = assert!(core::mem::size_of::<CPointHdr>() == 8);
const _: () = assert!(core::mem::size_of::<CPointCol>() == 32);
const _: () = assert!(core::mem::size_of::<CPointDir>() == 288);
const _: () = assert!(core::mem::size_of::<CPointCands>() == 48);
const _: () = assert!(core::mem::size_of::<CStrCell>() == 16);

#[derive(Copy, Clone, Default)]
struct PointKey {
    nleaves: usize,
    leaf: [usize; SIFT_POINT_MAX_COMP],
    distinct: usize,
}

use crate::r3_f2_gp_ffi::f2d_rust_hooks::{
    sift_f2d_str_cmp, sift_f2d_strinfo_append_try, sift_f2d_strinfo_data, sift_f2d_strinfo_len,
};
use crate::r3_f2_gp_ffi::f2d_rust_hooks_c::{
    sift_f2d_col_def_is_wide, sift_f2d_col_def_net_lane, sift_f2d_granule_point_ints_try,
    sift_f2d_granule_point_strs_try, sift_f2d_limit_point_cols, sift_f2d_limit_point_comp,
    sift_f2d_strinfo_append_zeros_try,
};

#[inline]
unsafe fn col_in_at(rows: &CSiftRows, col: usize) -> &CSiftColIn {
    // SAFETY: caller ensures `col < rows.ncols`.
    unsafe { &*rows.cols.add(col) }
}

unsafe fn point_eligible(rows: &CSiftRows, col: usize) -> bool {
    let nrows = rows.nrows as usize;
    let col1 = (col as c_int) + 1;
    if col1 == rows.time_col
        || col1 == rows.time_cols[0]
        || col1 == rows.time_cols[1]
        // SAFETY: `rows.nsort != 0` so `sort_cols[0]` is readable.
        || (rows.nsort != 0 && !rows.sort_cols.is_null() && usize::from(unsafe { *rows.sort_cols }) == col)
    {
        return false;
    }
    // SAFETY: `col < rows.ncols`.
    let c = unsafe { col_in_at(rows, col) };
    if c.key_leaf || c.group1 != 0 || !c.eoff.is_null() || !c.promo.is_null() || c.astext {
        return false;
    }
    if c.kind == (SIFT_CELL_INT as i32) && c.hint != SIFT_CHINT_AUTO {
        return false;
    }
    if c.kind == (SIFT_CELL_STR as i32) {
        if (c.hint != SIFT_CHINT_AUTO && c.hint != SIFT_CHINT_UUID)
            || c.s.is_null()
            || c.slen.is_null()
        {
            return false;
        }
    } else if c.kind != (SIFT_CELL_INT as i32) {
        return false;
    }
    if !c.tag.is_null() {
        // SAFETY: `c.tag` holds `nrows` bytes.
        if unsafe { slice::from_raw_parts(c.tag, nrows) }
            .iter()
            .any(|&t| t != 0)
        {
            return false;
        }
    }
    true
}

unsafe fn row_hash(rows: &CSiftRows, k: &PointKey, row: usize) -> Option<u64> {
    let mut h = 0u64;
    for i in 0..k.nleaves {
        // SAFETY: `k.leaf[i] < rows.ncols`.
        let c = unsafe { col_in_at(rows, k.leaf[i]) };
        // SAFETY: `row < rows.nrows`.
        if !c.isnull.is_null() && unsafe { *c.isnull.add(row) } {
            return None;
        }
        let x = if c.kind == (SIFT_CELL_INT as i32) {
            // SAFETY: `row < nrows`.
            point_hash_i64(unsafe { *c.i.add(row) })
        } else {
            // SAFETY: `row < nrows`.
            let len = unsafe { *c.slen.add(row) } as usize;
            // SAFETY: `row < nrows`.
            let ptr = unsafe { (*c.s.add(row)).cast::<u8>() };
            let bytes = if len == 0 || ptr.is_null() {
                &[]
            } else {
                // SAFETY: `ptr` holds `len` bytes.
                unsafe { slice::from_raw_parts(ptr, len) }
            };
            point_hash_bytes(bytes)
        };
        h = if i == 0 { x } else { point_hash_combine(h, x) };
    }
    Some(h)
}

unsafe fn sample_distinct(rows: &CSiftRows, k: &PointKey) -> (usize, usize) {
    let nrows = rows.nrows as usize;
    let mut hashes = Vec::with_capacity(SIFT_POINT_SAMPLE);
    for i in 0..SIFT_POINT_SAMPLE {
        let r = ((i as u64) * (nrows as u64) / (SIFT_POINT_SAMPLE as u64)) as usize;
        // SAFETY: `r < nrows`.
        if let Some(h) = unsafe { row_hash(rows, k, r) } {
            hashes.push(h);
        }
    }
    let seen = hashes.len();
    hashes.sort_unstable();
    hashes.dedup();
    (hashes.len(), seen)
}

unsafe fn key_nnz(rows: &CSiftRows, k: &PointKey) -> usize {
    let nrows = rows.nrows as usize;
    let mut null_ptrs = [ptr::null::<bool>(); SIFT_POINT_MAX_COMP];
    for (slot, &leaf) in null_ptrs.iter_mut().zip(k.leaf[..k.nleaves].iter()) {
        // SAFETY: `leaf < rows.ncols`.
        *slot = unsafe { col_in_at(rows, leaf) }.isnull;
    }
    let mut nnz = 0usize;
    for r in 0..nrows {
        let mut ok = true;
        for &np in &null_ptrs[..k.nleaves] {
            // SAFETY: C-ABI pointers and verified offsets.
            if !np.is_null() && unsafe { *np.add(r) } {
                ok = false;
                break;
            }
        }
        nnz += usize::from(ok);
    }
    nnz
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_point_col_bytes(nnz: u32) -> u64 {
    let nb = 1u64 << point_column_buckets(nnz);
    (core::mem::size_of::<CPointCol>() as u64) + (nb + 1) * 4 + u64::from(nnz) * 4 + 16
}

fn pad8_strinfo(out: *mut c_void) -> Result<(), sift_host::SiftError> {
    // SAFETY: reads `out->len`.
    let len = unsafe { sift_f2d_strinfo_len(out) };
    let rem = (8 - (len & 7)) & 7;
    if rem > 0 {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: appends `rem` zero bytes under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_strinfo_append_zeros_try(out, rem, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    Ok(())
}

fn append_bytes_strinfo(out: *mut c_void, data: &[u8]) -> Result<(), sift_host::SiftError> {
    if data.is_empty() {
        return Ok(());
    }
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: appends bytes under SIFT_HOST_TRY.
    let st =
        unsafe { sift_f2d_strinfo_append_try(out, data.as_ptr(), data.len() as c_int, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(())
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_point_col_put`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_point_col_put`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_point_col_put(
    p_0: *const u64,
    p_1: *const u32,
    p_2: u32,
    p_3: *mut c_void,
    p_4: *mut CPointCol,
) {
    // SAFETY: `pg_rs_call` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call(core::ptr::null_mut(), |eb| {
            sift_rs_point_col_put(p_0, p_1, p_2, p_3, p_4, eb)
        })
    };
}

pub unsafe extern "C" fn sift_rs_point_col_put(
    hashes: *const u64,
    refs: *const u32,
    n: u32,
    out: *mut c_void,
    col: *mut CPointCol,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let n_us = n as usize;
        let log2_buckets = point_column_buckets(n);
        let hslice = if n_us == 0 {
            &[]
        } else {
            // SAFETY: `hashes` holds `n` u64s.
            unsafe { slice::from_raw_parts(hashes, n_us) }
        };
        let rslice = if n_us == 0 {
            &[]
        } else {
            // SAFETY: `refs` holds `n` u32s.
            unsafe { slice::from_raw_parts(refs, n_us) }
        };
        let (start, out_ref, _b_h, unique) =
            sift_f2_part::point_dir::scatter_point_buckets(hslice, rslice, log2_buckets);
        pad8_strinfo(out)?;
        // SAFETY: reads `out->len`.
        let off_buckets = unsafe { sift_f2d_strinfo_len(out) } as u32;
        // SAFETY: `start` is contiguous little-endian `u32`s.
        let sbytes = unsafe { slice::from_raw_parts(start.as_ptr().cast::<u8>(), start.len() * 4) };
        append_bytes_strinfo(out, sbytes)?;
        pad8_strinfo(out)?;
        // SAFETY: reads `out->len`.
        let off_entries = unsafe { sift_f2d_strinfo_len(out) } as u32;
        // SAFETY: `out_ref` is contiguous little-endian `u32`s.
        let rbytes =
            unsafe { slice::from_raw_parts(out_ref.as_ptr().cast::<u8>(), out_ref.len() * 4) };
        append_bytes_strinfo(out, rbytes)?;
        // SAFETY: `col` is writable.
        let cr = unsafe { &mut *col };
        cr.off_buckets = off_buckets;
        cr.off_entries = off_entries;
        cr.log2_buckets = log2_buckets;
        cr.nentries = n;
        cr.flags = if unique { SIFT_PCOL_UNIQUE } else { 0 };
        let _ = SIFT_POINT_LOAD;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_point_dir_fits(
    spent: u64,
    cost: u64,
    part_bytes: u64,
    out_len: c_int,
) -> bool {
    let max_sec = (PG_MAX_ALLOC_SIZE - 1024) as u64;
    let pct_cap = if part_bytes <= u64::MAX / SIFT_POINT_MAX_PCT {
        (part_bytes * SIFT_POINT_MAX_PCT) / 100
    } else {
        (part_bytes / 100) * SIFT_POINT_MAX_PCT
    };
    let budget = max_sec.min(pct_cap);
    out_len >= 0
        && cost <= budget
        && spent.saturating_add(cost) <= budget
        && (out_len as u64).saturating_add(spent).saturating_add(cost) <= max_sec
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `sift_point_dir_build`.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_point_dir_build`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_point_dir_build(
    p_0: *const c_void,
    p_1: *const c_int,
    p_2: c_int,
    p_3: u64,
    p_4: *mut c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), false, |out, eb| {
            sift_rs_point_dir_build(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_rs_point_dir_build(
    rows: *const c_void,
    gstart: *const c_int,
    ng: c_int,
    part_bytes: u64,
    out: *mut c_void,
    built_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `built_out` is writable.
        unsafe { *built_out = false };
        // SAFETY: `rows` points to a valid `SiftRows`.
        let rr = unsafe { &*rows.cast::<CSiftRows>() };
        let nrows = rr.nrows;
        let ncols = rr.ncols as usize;
        if nrows < (SIFT_POINT_MIN_ROWS as c_int)
            || ng <= 0
            || (ng as u64) > (1u64 << (32 - SIFT_POINT_ROW_BITS))
        {
            return Ok(());
        }
        let cap = 4 * SIFT_POINT_MAX_COLS;
        let mut keys: Vec<PointKey> = Vec::with_capacity(cap);
        let mut weak: Vec<(usize, usize)> = Vec::new();
        for c in 0..ncols {
            // SAFETY: `c < ncols`.
            if !unsafe { point_eligible(rr, c) } {
                continue;
            }
            let mut k = PointKey {
                nleaves: 1,
                leaf: [c, 0, 0, 0],
                distinct: 0,
            };
            // SAFETY: `rows` is valid.
            let (dist, seen) = unsafe { sample_distinct(rr, &k) };
            k.distinct = dist;
            if seen >= SIFT_POINT_SAMPLE / 2 && dist >= seen / 4 {
                if keys.len() < cap {
                    keys.push(k);
                }
            } else if seen >= SIFT_POINT_SAMPLE / 2 && dist >= 2 {
                weak.push((c, dist));
            }
        }
        weak.sort_by_key(|b| core::cmp::Reverse(b.1));
        weak.truncate(POINT_POOL);
        // SAFETY: reads test-overridable limit.
        let max_comp = unsafe { sift_f2d_limit_point_comp() }.max(0) as usize;
        let mut taken: Vec<u32> = Vec::new();
        for size in 2..=max_comp.min(SIFT_POINT_MAX_COMP) {
            for mask in 1u32..(1u32 << weak.len()) {
                if mask.count_ones() as usize != size {
                    continue;
                }
                let mut covered = false;
                for &t in &taken {
                    if (t & mask) == t {
                        covered = true;
                        break;
                    }
                }
                if covered || keys.len() >= cap {
                    continue;
                }
                let mut k = PointKey::default();
                for (i, &(col, _)) in weak.iter().enumerate() {
                    if (mask & (1u32 << i)) != 0 {
                        k.leaf[k.nleaves] = col;
                        k.nleaves += 1;
                    }
                }
                // SAFETY: `rows` is valid.
                let (dist, seen) = unsafe { sample_distinct(rr, &k) };
                k.distinct = dist;
                if seen >= SIFT_POINT_SAMPLE / 2 && dist >= seen / 4 {
                    keys.push(k);
                    taken.push(mask);
                }
            }
        }
        keys.sort_by(|a, b| {
            b.distinct
                .cmp(&a.distinct)
                .then_with(|| a.nleaves.cmp(&b.nleaves))
        });

        // SAFETY: reads test-overridable limit.
        let max_cols = unsafe { sift_f2d_limit_point_cols() }.max(0) as usize;
        let mut kept = Vec::with_capacity(SIFT_POINT_MAX_COLS);
        let mut nnz = Vec::with_capacity(SIFT_POINT_MAX_COLS);
        let mut spent = core::mem::size_of::<CPointHdr>() as u64;
        // SAFETY: reads `out->len`.
        let init_len = unsafe { sift_f2d_strinfo_len(out) };
        for k in &keys {
            if kept.len() >= max_cols.min(SIFT_POINT_MAX_COLS) {
                break;
            }
            // SAFETY: `rows` is valid.
            let n = unsafe { key_nnz(rr, k) };
            let cost = sift_point_col_bytes(n as u32);
            if sift_point_dir_fits(spent, cost, part_bytes, init_len) {
                nnz.push(n);
                kept.push(*k);
                spent += cost;
            }
        }
        if kept.is_empty() {
            return Ok(());
        }
        let hdr = CPointHdr {
            magic: SIFT_POINT_MAGIC,
            version: SIFT_POINT_VERSION,
            ncols: kept.len() as u16,
        };
        // SAFETY: `hdr` is `#[repr(C)]` 8 bytes.
        let hdr_bytes = unsafe {
            slice::from_raw_parts(
                ptr::from_ref(&hdr).cast::<u8>(),
                core::mem::size_of::<CPointHdr>(),
            )
        };
        append_bytes_strinfo(out, hdr_bytes)?;
        let cols_bytes = kept.len() * core::mem::size_of::<CPointCol>();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: reserves space for column descriptors under SIFT_HOST_TRY.
        let st = unsafe { sift_f2d_strinfo_append_zeros_try(out, cols_bytes as c_int, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: `gstart` holds `ng + 1` entries.
        let gs = unsafe { slice::from_raw_parts(gstart, (ng as usize) + 1) };
        let mut cols = [CPointCol::default(); SIFT_POINT_MAX_COLS];
        for (idx, (k, &n)) in kept.iter().zip(nnz.iter()).enumerate() {
            // SAFETY: `k.leaf[0] < ncols`.
            let c0 = unsafe { col_in_at(rr, k.leaf[0]) };
            cols[idx].key_kind = if k.nleaves > 1 {
                SIFT_PK_COMPOSITE
            } else if c0.kind == (SIFT_CELL_INT as i32) {
                SIFT_PK_INT64
            } else if c0.hint == SIFT_CHINT_UUID {
                SIFT_PK_UUID16
            } else {
                SIFT_PK_TEXT
            };
            cols[idx].nleaves = k.nleaves as u8;
            for i in 0..SIFT_POINT_MAX_COMP {
                cols[idx].leaves[i] = if i < k.nleaves {
                    k.leaf[i] as u16
                } else {
                    SIFT_POINT_NO_LEAF
                };
            }
            let mut raw_h = Vec::with_capacity(n);
            let mut raw_r = Vec::with_capacity(n);
            for g in 0..(ng as usize) {
                for r in gs[g]..gs[g + 1] {
                    // SAFETY: `r < nrows`.
                    if let Some(h) = unsafe { row_hash(rr, k, r as usize) } {
                        raw_h.push(h);
                        raw_r.push(((g as u32) << SIFT_POINT_ROW_BITS) | ((r - gs[g]) as u32));
                    }
                }
            }
            let mut peb = SiftErrBuf::zeroed();
            // SAFETY: writes bucket/entry arrays into `out` and fills `cols[idx]`.
            let pst = unsafe {
                sift_rs_point_col_put(
                    raw_h.as_ptr(),
                    raw_r.as_ptr(),
                    raw_h.len() as u32,
                    out,
                    &mut cols[idx],
                    &mut peb,
                )
            };
            if pst != SiftStatus::Ok {
                return Err(err_from_buf(pst, &peb));
            }
        }
        // SAFETY: copies finalized `CPointCol` descriptors right after `CPointHdr`.
        let base = unsafe { sift_f2d_strinfo_data(out).add((init_len as usize) + 8) };
        // SAFETY: `cols_bytes` reserved above.
        unsafe { ptr::copy_nonoverlapping(cols.as_ptr().cast::<u8>(), base, cols_bytes) };
        // SAFETY: `built_out` is writable.
        unsafe { *built_out = true };
        Ok(())
    })
}

pub(crate) mod ext;
pub use ext::*;
