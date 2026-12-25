//! Thin FFI bridges for `src/agg/par/threads_pg.c` and `src/agg/par/threads_pg_ext.c`
//! backed by `#![forbid(unsafe_code)]` `sift_agg_exec::par::threads_pack`.

use core::ffi::{c_char, c_int};
use core::ptr;
use core::slice;

use sift_agg_exec::par::threads_pack::{
    UnpackedAcc, decode_dist_keys, grp_agg_words, par_add_leaf_slot, par_distinct_why_code,
    unpack_dist_accs, unpack_grp_accs, unpack_grp_keys, unpack_pin_fold_accs, unpack_pin_word_keys,
};

use crate::agg1_exec_ffi::group_rec::{CSiftAggAccIn, CSiftAggStrIn};
use crate::r3_aex_ffi::opt_slice;

/// C-ABI mirror of `SiftStrRef` (`src/agg/par/group.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStrRef {
    pub p: *const u8,
    pub len: u32,
}

/// Computes `grp_agg_words` for one aggregate call.
pub(crate) fn sift_rs_par_grp_agg_words(
    kind: u32,
    typid: u32,
    has_fclause: bool,
    nxcols: c_int,
    has_derive: bool,
    exact_float: bool,
) -> c_int {
    grp_agg_words(kind, typid, has_fclause, nxcols, has_derive, exact_float)
}

#[inline]
fn copy_str_keys(
    nku: usize,
    strs_mask: u32,
    rs: &[CSiftStrRef],
    so: &mut [CSiftAggStrIn],
) -> [u32; 64] {
    let mut slens = [0u32; 64];
    for i in 0..nku {
        slens[i] = rs[i].len;
        if ((u64::from(strs_mask) >> i) & 1) != 0 {
            so[i] = CSiftAggStrIn {
                p: rs[i].p,
                len: rs[i].len,
            };
        }
    }
    slens
}

/// Unpacks one `SiftParGroupRow` into `(key_out, str_out, acc_out)` and returns `nulls_mask`.
///
/// # Safety
/// All arrays must cover `nk` / `naggs` / `nsum` elements.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_par_unpack_grp_emit(
    nk: c_int,
    strs_mask: u32,
    has_knulls: bool,
    naggs: c_int,
    agg_kinds: *const u32,
    float_sums: u64,
    wide_sums: u64,
    row_keys: *const u64,
    row_strs: *const CSiftStrRef,
    row_count: u64,
    row_sums: *const u64,
    nsum: c_int,
    key_out: *mut i64,
    str_out: *mut CSiftAggStrIn,
    acc_out: *mut CSiftAggAccIn,
) -> u64 {
    let nku = nk.max(0) as usize;
    let nau = naggs.max(0) as usize;
    let nsu = nsum.max(0) as usize;
    // SAFETY: caller guarantees slice bounds.
    let (rk, rs, ak, rsum, ko, so, ao) = unsafe {
        (
            opt_slice(row_keys, nku + usize::from(has_knulls)),
            opt_slice(row_strs, nku),
            opt_slice(agg_kinds, nau),
            opt_slice(row_sums, nsu),
            slice::from_raw_parts_mut(key_out, nku),
            slice::from_raw_parts_mut(str_out, nku),
            slice::from_raw_parts_mut(acc_out, nau),
        )
    };
    let slens = copy_str_keys(nku, strs_mask, rs, so);
    let nl = unpack_grp_keys(nku, strs_mask, has_knulls, rk, &slens[..nku], ko);
    let mut tmp = [UnpackedAcc::default(); 64];
    unpack_grp_accs(ak, float_sums, wide_sums, row_count, rsum, &mut tmp[..nau]);
    for j in 0..nau {
        let u = tmp[j];
        ao[j] = CSiftAggAccIn {
            n: u.n,
            v0: u.v0,
            v1: u.v1,
            str_ptr: ptr::null(),
            len: 0,
            fsum: u.fsum,
            _pad: [0; 3],
            aux: u.aux,
        };
    }
    nl
}

/// Decodes distinct keys for `dist_emit` / `dist_val` (`decode_dkeys`).
///
/// # Safety
/// `ktext[..nk]`, `rk[..ds_kw]`, `key_out[..nk]`, and `str_out[..nk]` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_par_decode_dkeys(
    nk: c_int,
    ktext: *const bool,
    dist_knulls: bool,
    ds_kw: c_int,
    rk: *const u64,
    str_ptr: *const u8,
    str_len: u32,
    key_out: *mut i64,
    str_out: *mut CSiftAggStrIn,
) -> u64 {
    let nku = nk.max(0) as usize;
    let kwu = ds_kw.max(0) as usize;
    // SAFETY: caller guarantees slice bounds.
    let (kt, rks, ko, so) = unsafe {
        (
            opt_slice(ktext, nku),
            opt_slice(rk, kwu),
            slice::from_raw_parts_mut(key_out, nku),
            slice::from_raw_parts_mut(str_out, nku),
        )
    };
    let (nl, text_slot) = decode_dist_keys(kt, dist_knulls, kwu, rks, str_len, ko);
    if let Some(i) = text_slot {
        so[i] = CSiftAggStrIn {
            p: if str_ptr.is_null() {
                c"".as_ptr().cast::<u8>()
            } else {
                str_ptr
            },
            len: str_len,
        };
    }
    nl
}

/// Unpacks aggregate accumulators for `dist_emit`.
///
/// # Safety
/// All arrays must cover `naggs` / `nsum` / `nmm` elements.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_par_unpack_dist_accs(
    naggs: c_int,
    agg_kinds: *const u32,
    row_rows: u64,
    row_distinct: u64,
    row_sums: *const u64,
    nsum: c_int,
    row_mm: *const CSiftStrRef,
    nmm: c_int,
    acc_out: *mut CSiftAggAccIn,
) {
    let nau = naggs.max(0) as usize;
    let nsu = nsum.max(0) as usize;
    let nmu = nmm.max(0) as usize;
    // SAFETY: caller guarantees slice bounds.
    let (ak, rsum, rmm, ao) = unsafe {
        (
            opt_slice(agg_kinds, nau),
            opt_slice(row_sums, nsu),
            opt_slice(row_mm, nmu),
            slice::from_raw_parts_mut(acc_out, nau),
        )
    };
    let mut tmp = [UnpackedAcc::default(); 64];
    unpack_dist_accs(ak, row_rows, row_distinct, rsum, &mut tmp[..nau]);
    for j in 0..nau {
        let u = tmp[j];
        let (sp, sl) = if u.mm_idx >= 0 {
            let mm = rmm[u.mm_idx as usize];
            (mm.p, mm.len)
        } else {
            (ptr::null(), 0)
        };
        ao[j] = CSiftAggAccIn {
            n: u.n,
            v0: u.v0,
            v1: u.v1,
            str_ptr: sp,
            len: sl,
            fsum: false,
            _pad: [0; 3],
            aux: 0,
        };
    }
}

/// Inserts or deduplicates `leaf` in `leaves[..*nleaves]` (`par_add_leaf`).
/// Returns leaf index or `-1` on invalid/overflow.
///
/// # Safety
/// `leaves[..cap]`, `codes[..cap]`, and `nleaves` must be valid when `leaves` is non-null.
pub(crate) unsafe fn sift_rs_par_add_leaf(
    leaves: *mut c_int,
    codes: *mut bool,
    nleaves: *mut c_int,
    cap: c_int,
    leaf: c_int,
    use_codes: bool,
) -> c_int {
    if leaf < 0 {
        return -1;
    }
    if leaves.is_null() {
        return 0;
    }
    let cap_u = cap.max(0) as usize;
    // SAFETY: caller guarantees `leaves`/`codes` cover `cap_u` and `nleaves` is writable.
    let (ls, cs, nl_ref) = unsafe {
        (
            slice::from_raw_parts_mut(leaves, cap_u),
            slice::from_raw_parts_mut(codes, cap_u),
            &mut *nleaves,
        )
    };
    let mut n = (*nl_ref).max(0) as usize;
    let Some(idx) = par_add_leaf_slot(ls, cs, &mut n, leaf, use_codes) else {
        return -2;
    };
    *nl_ref = n as c_int;
    idx as c_int
}

/// Unpacks `sift_agg_pin_fold_row` accumulators (`src/agg/par/pin_pg.c`).
///
/// # Safety
/// All non-null slices must cover their declared lengths.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_par_pin_fold_accs(
    naggs: c_int,
    agg_kinds: *const u32,
    n_slots: *const i8,
    v_slots: *const i8,
    row_count: u64,
    row_sums: *const u64,
    nsum: c_int,
    acc_out: *mut CSiftAggAccIn,
) {
    let nau = naggs.max(0) as usize;
    let nsu = nsum.max(0) as usize;
    // SAFETY: caller guarantees slice bounds.
    let (ak, ns, vs, rs, ao) = unsafe {
        (
            opt_slice(agg_kinds, nau),
            (!n_slots.is_null()).then(|| slice::from_raw_parts(n_slots, nau)),
            (!v_slots.is_null()).then(|| slice::from_raw_parts(v_slots, nau)),
            opt_slice(row_sums, nsu),
            slice::from_raw_parts_mut(acc_out, nau),
        )
    };
    let mut tmp = [UnpackedAcc::default(); 64];
    unpack_pin_fold_accs(ak, ns, vs, row_count, rs, &mut tmp[..nau]);
    for j in 0..nau {
        let u = tmp[j];
        ao[j] = CSiftAggAccIn {
            n: u.n,
            v0: u.v0,
            v1: u.v1,
            str_ptr: ptr::null(),
            len: 0,
            fsum: false,
            _pad: [0; 3],
            aux: 0,
        };
    }
}

/// Unpacks keys & strings for `sift_agg_pin_fold_words` (`src/agg/par/pin_pg.c`).
///
/// # Safety
/// `row_keys[..nk]`, `row_strs[..nk]`, `key_out[..nk]`, and `str_out[..nk]` must be valid.
pub(crate) unsafe fn sift_rs_par_pin_fold_word_keys(
    nk: c_int,
    strs_mask: u32,
    row_keys: *const u64,
    row_strs: *const CSiftStrRef,
    key_out: *mut i64,
    str_out: *mut CSiftAggStrIn,
) -> u64 {
    let nku = nk.max(0) as usize;
    // SAFETY: caller guarantees slice bounds.
    let (rk, rs, ko, so) = unsafe {
        (
            opt_slice(row_keys, nku),
            opt_slice(row_strs, nku),
            slice::from_raw_parts_mut(key_out, nku),
            slice::from_raw_parts_mut(str_out, nku),
        )
    };
    let slens = copy_str_keys(nku, strs_mask, rs, so);
    unpack_pin_word_keys(nku, strs_mask, rk, &slens[..nku], ko)
}

/// Evaluates `sift_agg_par_distinct_why` (`src/agg/par/path_pg.c`).
pub(crate) fn sift_rs_par_distinct_why(
    ndist: u32,
    has_tail: bool,
    nkeys: c_int,
    nsets: c_int,
    max_dist: u32,
) -> *const c_char {
    match par_distinct_why_code(ndist, has_tail, nkeys, nsets, max_dist) {
        1 => c"an aggregate that keeps its values beside a count(DISTINCT) of no keys runs in one process".as_ptr(),
        2 => c"its counts of DISTINCT values cannot be split by group among the workers".as_ptr(),
        _ => ptr::null(),
    }
}
