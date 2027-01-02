use crate::group::rec::{CSiftAggAccIn, CSiftAggStrIn};
pub use crate::par::derive::CSiftStrRef;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_agg_exec::par::threads_pack::{
    UnpackedAcc, decode_dist_keys, par_distinct_why_code, unpack_dist_accs, unpack_grp_accs, unpack_grp_keys,
    unpack_pin_fold_accs, unpack_pin_word_keys,
};
#[inline]
fn copy_str_keys(nku: usize, strs_mask: u32, rs: &[CSiftStrRef], so: &mut [CSiftAggStrIn]) -> [u32; 64] {
    let mut slens = [0u32; 64];
    for i in 0..nku {
        slens[i] = rs[i].len;
        if ((u64::from(strs_mask) >> i) & 1) != 0 {
            so[i] = CSiftAggStrIn { p: rs[i].p, len: rs[i].len };
        }
    }
    slens
}
pub fn sift_rs_par_unpack_grp_emit(
    nk: c_int,
    strs_mask: u32,
    has_knulls: bool,
    naggs: c_int,
    agg_kinds: &[u32],
    float_sums: u64,
    wide_sums: u64,
    row_keys: &[u64],
    row_strs: &[CSiftStrRef],
    row_count: u64,
    row_sums: &[u64],
    nsum: c_int,
    key_out: &mut [i64],
    str_out: &mut [CSiftAggStrIn],
    acc_out: &mut [CSiftAggAccIn],
) -> u64 {
    let nku = nk.max(0) as usize;
    let nau = naggs.max(0) as usize;
    let _nsu = nsum.max(0) as usize;
    let slens = copy_str_keys(nku, strs_mask, row_strs, str_out);
    let nl = unpack_grp_keys(nku, strs_mask, has_knulls, row_keys, &slens[..nku], key_out);
    let mut tmp = [UnpackedAcc::default(); 64];
    unpack_grp_accs(agg_kinds, float_sums, wide_sums, row_count, row_sums, &mut tmp[..nau]);
    for j in 0..nau {
        let u = tmp[j];
        acc_out[j] = CSiftAggAccIn {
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
pub fn sift_rs_par_decode_dkeys(
    ktext: &[bool],
    dist_knulls: bool,
    ds_kw: c_int,
    rk: &[u64],
    str_ptr: *const u8,
    str_len: u32,
    key_out: &mut [i64],
    str_out: &mut [CSiftAggStrIn],
) -> u64 {
    let kwu = ds_kw.max(0) as usize;
    let (nl, text_slot) = decode_dist_keys(ktext, dist_knulls, kwu, rk, str_len, key_out);
    if let Some(i) = text_slot {
        str_out[i] =
            CSiftAggStrIn { p: if str_ptr.is_null() { c"".as_ptr().cast::<u8>() } else { str_ptr }, len: str_len };
    }
    nl
}
pub fn sift_rs_par_unpack_dist_accs(
    naggs: c_int,
    agg_kinds: &[u32],
    row_rows: u64,
    row_distinct: u64,
    row_sums: &[u64],
    nsum: c_int,
    row_mm: &[CSiftStrRef],
    nmm: c_int,
    acc_out: &mut [CSiftAggAccIn],
) {
    let nau = naggs.max(0) as usize;
    let _nsu = nsum.max(0) as usize;
    let _nmu = nmm.max(0) as usize;
    let (ak, rsum, rmm, ao) = (agg_kinds, row_sums, row_mm, acc_out);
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
        ao[j] = CSiftAggAccIn { n: u.n, v0: u.v0, v1: u.v1, str_ptr: sp, len: sl, fsum: false, _pad: [0; 3], aux: 0 };
    }
}
pub fn sift_rs_par_pin_fold_accs(
    naggs: c_int,
    agg_kinds: &[u32],
    n_slots: Option<&[i8]>,
    v_slots: Option<&[i8]>,
    row_count: u64,
    row_sums: &[u64],
    nsum: c_int,
    acc_out: &mut [CSiftAggAccIn],
) {
    let nau = naggs.max(0) as usize;
    let _nsu = nsum.max(0) as usize;
    let mut tmp = [UnpackedAcc::default(); 64];
    unpack_pin_fold_accs(agg_kinds, n_slots, v_slots, row_count, row_sums, &mut tmp[..nau]);
    for j in 0..nau {
        let u = tmp[j];
        acc_out[j] = CSiftAggAccIn {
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
pub fn sift_rs_par_pin_fold_word_keys(
    nk: c_int,
    strs_mask: u32,
    row_keys: &[u64],
    row_strs: &[CSiftStrRef],
    key_out: &mut [i64],
    str_out: &mut [CSiftAggStrIn],
) -> u64 {
    let nku = nk.max(0) as usize;
    let slens = copy_str_keys(nku, strs_mask, row_strs, str_out);
    unpack_pin_word_keys(nku, strs_mask, row_keys, &slens[..nku], key_out)
}
pub fn sift_rs_par_distinct_why(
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
