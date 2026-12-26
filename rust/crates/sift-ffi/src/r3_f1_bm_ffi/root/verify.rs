//! Format 1 index verification (`src/col/f1/verify.c` cutover).

use core::ffi::{c_int, c_void};
use core::mem::size_of;

use crate::am_table_ffi::col_api::{SIFT_COLS_INT, SIFT_COLS_STR, SiftColDef, SiftColSchema};
use crate::flip2_f1::batch::SiftColRowC;
use crate::r3_f1_bm_ffi::abi::{SIFT_COLD_DERIVED, SIFT_COLD_SCOPE, SIFT_SCOPE_MAX};

use sift_abi::col::SIFT_COLS_VAR;
use sift_abi::col::SIFT_COLTAG_UNKNOWN;

/// C-ABI mirror of `RowHash` in `src/col/f1/verify.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct RowHashC {
    pub key: u64,
    pub hash: u64,
    pub rest: u64,
    pub tags: u64,
    pub known: bool,
    pub strovf: bool,
    pub _pad0: [u8; 6],
    pub khash: [u64; SIFT_SCOPE_MAX],
    pub krest: [u64; SIFT_SCOPE_MAX],
    pub kovf: u8,
    pub _pad1: [u8; 3],
    pub sleaf: c_int,
    pub skey: i64,
}

impl Default for RowHashC {
    fn default() -> Self {
        Self {
            key: 0,
            hash: 0,
            rest: 0,
            tags: 0,
            known: true,
            strovf: false,
            _pad0: [0; 6],
            khash: [0; SIFT_SCOPE_MAX],
            krest: [0; SIFT_SCOPE_MAX],
            kovf: 0,
            _pad1: [0; 3],
            sleaf: -1,
            skey: 0,
        }
    }
}

const _: () = assert!(size_of::<RowHashC>() == 120);

#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub static sift_test_col_verify_inval: core::sync::atomic::AtomicBool =
    core::sync::atomic::AtomicBool::new(false);

#[inline]
fn murmurhash64(mut data: u64) -> u64 {
    let mut h = data;
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^= h >> 33;
    data = h;
    data
}

#[inline]
fn hash_combine64(a: u64, b: u64) -> u64 {
    a ^ b
        .wrapping_add(0x49a0_f4dd_15e5_a8e3)
        .wrapping_add(a << 54)
        .wrapping_add(a >> 2)
}

fn hash_one_value(
    rh: &mut RowHashC,
    def: &SiftColDef,
    row: *const c_void,
    col: c_int,
    elem_idx: i64,
) {
    // SAFETY: `row` is a valid `*const SiftColRowC` and `col`/`elem_idx` are in bounds.
    let v = unsafe {
        let rr = &*(row.cast::<SiftColRowC>());
        if elem_idx < 0 {
            &*rr.val.add(col as usize)
        } else {
            &*(*rr.elem.add(col as usize)).add(elem_idx as usize)
        }
    };
    let isnull = v.isnull;
    let ovf = v.overflow;
    let tag = v.tag;
    let iv = v.v as i64;
    let fv = f64::from_bits(v.v as u64);
    let sp = v.v as *const u8;
    let slen = v.len as c_int;
    let x: u64 = if ovf {
        2
    } else if isnull {
        1
    } else if def.store == SIFT_COLS_STR {
        // SAFETY: `sp` has `slen` bytes when non-null non-overflow string.
        unsafe { crate::c_host::sift_host_hash_bytes_ext(sp, slen as usize, 3) }
    } else if def.store == SIFT_COLS_INT {
        iv as u64
    } else {
        sift_codec::f8_key(fv) as u64
    };
    let m = murmurhash64(x);
    rh.hash = hash_combine64(rh.hash, m);
    if def.store != SIFT_COLS_STR && def.store != SIFT_COLS_VAR {
        rh.rest = hash_combine64(rh.rest, m);
    } else if ovf && tag == SIFT_COLTAG_UNKNOWN {
        rh.strovf = true;
    }
    if ovf {
        rh.tags = hash_combine64(rh.tags, murmurhash64(u64::from(tag)));
        rh.known &= tag != SIFT_COLTAG_UNKNOWN;
    }
}

/// Computes `RowHashC` for a decoded or heap-formed `SiftColRow`.
///
/// # Safety
/// `sc_ptr`, `row`, `kept`, `out_rh` must be valid pointers.
pub(crate) unsafe fn vfy_row_hash_impl(
    sc_ptr: *const SiftColSchema,
    row: *const c_void,
    key: u64,
    kept: *const bool,
    out_rh: *mut RowHashC,
) {
    // SAFETY: `sc_ptr` is valid.
    let sc = unsafe { &*sc_ptr };
    let ncols = sc.ncols as usize;
    let mut rh = RowHashC {
        key,
        known: true,
        sleaf: -1,
        ..RowHashC::default()
    };
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let def = unsafe { &*sc.cols.add(c) };
        // SAFETY: `kept` is either null or has `ncols` bools.
        if (def.flags & SIFT_COLD_DERIVED) != 0 || (!kept.is_null() && !unsafe { *kept.add(c) }) {
            continue;
        }
        if def.parent < 0 {
            hash_one_value(&mut rh, def, row, c as c_int, -1);
        } else {
            // SAFETY: reads parent array length from `row`.
            let pv = unsafe { &*(*(row.cast::<SiftColRowC>())).val.add(def.parent as usize) };
            let n = if pv.isnull { 0 } else { pv.v as i64 };
            for i in 0..n {
                hash_one_value(&mut rh, def, row, c as c_int, i);
            }
        }
    }
    // SAFETY: `out_rh` is non-null.
    unsafe { *out_rh = rh };
}

/// Checks whether scope row `s` matches entity row `e`.
///
/// # Safety
/// `e`, `s` must be valid pointers.
pub(crate) unsafe fn vfy_scope_same_impl(
    e: *const RowHashC,
    s: *const RowHashC,
    so: c_int,
    partial: bool,
) -> bool {
    // SAFETY: `e` and `s` are valid non-null pointers.
    let er = unsafe { &*e };
    // SAFETY: `s` is valid.
    let sr = unsafe { &*s };
    if !partial {
        if er.strovf {
            er.rest == sr.rest
        } else {
            er.hash == sr.hash
        }
    } else {
        let idx = so as usize;
        if ((er.kovf >> idx) & 1) != 0 {
            er.krest[idx] == sr.rest
        } else {
            er.khash[idx] == sr.hash
        }
    }
}

/// Finds the unique derived scope leaf non-null for row `r` in a scope segment batch.
/// Returns `>= 0` leaf index, `-1` if none, `-2` if multiple.
///
/// # Safety
/// `sc_ptr`, `null_ptrs` must be valid pointers.
pub(crate) unsafe fn vfy_scope_leaf_of_impl(
    sc_ptr: *const SiftColSchema,
    null_ptrs: *const *const u64,
    r: u32,
) -> c_int {
    // SAFETY: `sc_ptr` is valid.
    let sc = unsafe { &*sc_ptr };
    let ncols = sc.ncols as usize;
    let word = (r >> 6) as usize;
    let bit = 1u64 << (r & 63);
    let mut leaf: c_int = -1;
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        let def = unsafe { &*sc.cols.add(c) };
        if (def.flags & SIFT_COLD_SCOPE) == 0 {
            continue;
        }
        // SAFETY: `null_ptrs` has `ncols` pointers.
        let nptr = unsafe { *null_ptrs.add(c) };
        // SAFETY: `nptr.add` is valid and within bounds per caller contract.
        let is_null = !nptr.is_null() && (unsafe { *nptr.add(word) } & bit) != 0;
        if !is_null {
            if leaf >= 0 {
                return -2;
            }
            leaf = c as c_int;
        }
    }
    leaf
}
