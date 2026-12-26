//! Live C-ABI exports for `src/agg/win/carry.h`, replacing `src/agg/win/carry.c` (236 LOC).
//!
//! Thin FFI boundary backed by `#![forbid(unsafe_code)]` `sift_agg_exec::win::carry::WinCarryTable`.

use core::ffi::{c_int, c_void};
use core::slice;

use sift_agg_exec::win::carry::{WinCarryTable, win_carry_type_ok};

use crate::agg::exec::abi::vec::CSiftVec;

use crate::agg::exec::consts::{DATEOID, FLOAT8OID, INT2OID, INT4OID};

/// C-ABI mirror of `SiftWinCarrySpec` (`src/agg/win/carry.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinCarrySpec {
    pub nvars: c_int,
    pub slot: *mut c_int,
    pub typid: *mut u32,
    pub max_bytes: u64,
}

/// C-ABI mirror of `SiftAggBatch` (`src/agg/batch.h`, size 48).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggBatch {
    pub n: u16,
    pub col: *mut CSiftVec,
    pub ncols: c_int,
    pub mask: *const u64,
    pub tag: *const u64,
    pub tids: *const c_void,
}

/// Checks whether `(typid, vec_type)` can be carried directly as a PG Datum (`sift_rs_win_carry_type_ok`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_win_carry_type_ok(typid: u32, vec_type: u32) -> bool {
    win_carry_type_ok(typid, vec_type)
}

/// Creates a Rust-owned `WinCarryTable` handle (`sift_rs_win_carry_create`).
///
/// # Safety
/// `spec` must be valid with `slot` and `typid` covering `spec.nvars`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_win_carry_create(spec: *const CSiftWinCarrySpec) -> *mut c_void {
    // SAFETY: `spec`, `slot[..nvars]`, and `typid[..nvars]` are valid per caller contract.
    let (col_slot, typid, max_bytes) = unsafe {
        let s = &*spec;
        let nvars = s.nvars as usize;
        let slots = if nvars == 0 {
            &[]
        } else {
            slice::from_raw_parts(s.slot, nvars)
        };
        let tids = if nvars == 0 {
            &[]
        } else {
            slice::from_raw_parts(s.typid, nvars)
        };
        (
            slots.iter().map(|&v| v as usize).collect(),
            tids.to_vec(),
            s.max_bytes,
        )
    };
    Box::into_raw(Box::new(WinCarryTable::new(col_slot, typid, max_bytes))).cast()
}

/// Drops a `WinCarryTable` handle (`sift_rs_win_carry_drop`).
///
/// # Safety
/// `p` must be null or a pointer returned by `sift_rs_win_carry_create`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_win_carry_drop(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: `p` was created via `Box::into_raw`.
        drop(unsafe { Box::from_raw(p.cast::<WinCarryTable>()) });
    }
}

#[inline]
unsafe fn datum_at(typid: u32, v: &CSiftVec, r: usize) -> usize {
    // SAFETY: `v.data` holds typed lanes covering row `r`.
    unsafe {
        match typid {
            INT2OID => ((*v.data.cast::<i32>().add(r)) as i16 as u16) as usize,
            INT4OID | DATEOID => (*v.data.cast::<i32>().add(r) as u32) as usize,
            FLOAT8OID => (*v.data.cast::<f64>().add(r)).to_bits() as usize,
            _ => *v.data.cast::<i64>().add(r) as usize,
        }
    }
}

/// Inserts active rows from `b` into the carry table (`sift_win_carry_put`).
///
/// # Safety
/// `p` must be a valid `WinCarryTable` handle and `b` a valid `CSiftAggBatch *`.
pub(crate) unsafe fn sift_rs_win_carry_put(p: *mut c_void, b: *const CSiftAggBatch) {
    // SAFETY: `p` and `b` are valid; `batch.col` covers every `col_slots[i]`.
    let (c, n_rows, mask, tags, col_ptr) = unsafe {
        let c = &mut *p.cast::<WinCarryTable>();
        let batch = &*b;
        let n_rows = usize::from(batch.n);
        let words = n_rows.div_ceil(64);
        let mask = (!batch.mask.is_null()).then(|| slice::from_raw_parts(batch.mask, words));
        let tags = if n_rows == 0 {
            &[]
        } else {
            slice::from_raw_parts(batch.tag, n_rows)
        };
        (c, n_rows, mask, tags, batch.col)
    };
    let nvars = c.nvars();
    let mut row_vals = [0usize; 64];
    let mut row_nulls = [false; 64];
    let mut spill_vals = if nvars > 64 {
        vec![0usize; nvars]
    } else {
        Vec::new()
    };
    let mut spill_nulls = if nvars > 64 {
        vec![false; nvars]
    } else {
        Vec::new()
    };

    for r in 0..n_rows {
        if let Some(m) = mask
            && ((m[r >> 6] >> (r & 63)) & 1) == 0
        {
            continue;
        }
        if !c.ensure_room() {
            return;
        }
        let (vals_s, nulls_s) = if nvars <= 64 {
            (&mut row_vals[..nvars], &mut row_nulls[..nvars])
        } else {
            (spill_vals.as_mut_slice(), spill_nulls.as_mut_slice())
        };
        for i in 0..nvars {
            // SAFETY: `col_ptr` covers every configured carry slot index.
            let v = unsafe { &*col_ptr.add(c.col_slots()[i]) };
            // SAFETY: `v` covers row `r`.
            let valid = unsafe { crate::agg::exec::common::vec_is_valid(v, r) };
            nulls_s[i] = !valid;
            vals_s[i] = if valid {
                // SAFETY: `v` holds valid datum at `r`.
                unsafe { datum_at(c.typids()[i], v, r) }
            } else {
                0
            };
        }
        c.insert_slot(tags[r], vals_s, nulls_s);
    }
}

/// Retrieves and removes row `tag` from the carry table (`sift_win_carry_take`).
///
/// # Safety
/// `p`, `values`, and `isnull` must be valid pointers covering `nvars`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_win_carry_take(
    p: *mut c_void,
    tag: u64,
    values: *mut usize,
    isnull: *mut bool,
) -> bool {
    if p.is_null() {
        return false;
    }
    // SAFETY: `p`, `values[..nvars]`, and `isnull[..nvars]` are valid per caller contract.
    let (c, vals, nulls) = unsafe {
        let c = &mut *p.cast::<WinCarryTable>();
        let nvars = c.nvars();
        (
            c,
            slice::from_raw_parts_mut(values, nvars),
            slice::from_raw_parts_mut(isnull, nvars),
        )
    };
    c.take(tag, vals, nulls)
}
