use crate::common::opt_slice;
use crate::group::rec::{CSiftAggAccIn, CSiftAggStrIn};
pub use crate::par::derive::CSiftStrRef;
use core::ffi::{c_char, c_int};
use core::{ptr, slice};
use sift_agg_exec::par::threads_pack::{
    UnpackedAcc, decode_dist_keys, par_add_leaf_slot, par_distinct_why_code, unpack_dist_accs,
    unpack_grp_accs, unpack_grp_keys, unpack_pin_fold_accs, unpack_pin_word_keys,
};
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
#[derive(Debug)]
pub struct SiftRsParUnpackGrpEmitArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub nk: c_int,
    pub strs_mask: u32,
    pub has_knulls: bool,
    pub naggs: c_int,
    pub agg_kinds: &'a0 [u32],
    pub float_sums: u64,
    pub wide_sums: u64,
    pub row_keys: *const u64,
    pub row_strs: &'a1 [CSiftStrRef],
    pub row_count: u64,
    pub row_sums: &'a2 [u64],
    pub nsum: c_int,
    pub key_out: *mut i64,
    pub str_out: &'a3 mut [CSiftAggStrIn],
    pub acc_out: &'a4 mut [CSiftAggAccIn],
}
pub unsafe fn sift_rs_par_unpack_grp_emit(
    SiftRsParUnpackGrpEmitArgs {
        nk,
        strs_mask,
        has_knulls,
        naggs,
        agg_kinds,
        float_sums,
        wide_sums,
        row_keys,
        row_strs,
        row_count,
        row_sums,
        nsum,
        key_out,
        str_out,
        acc_out,
    }: SiftRsParUnpackGrpEmitArgs<'_, '_, '_, '_, '_>,
) -> u64 {
    let nku = nk.max(0) as usize;
    let nau = naggs.max(0) as usize;
    let _nsu = nsum.max(0) as usize;
    let (rk, rs, ak, rsum, ko, so, ao) = unsafe {
        (
            opt_slice(row_keys, nku + usize::from(has_knulls)),
            row_strs,
            agg_kinds,
            row_sums,
            slice::from_raw_parts_mut(key_out, nku),
            str_out,
            acc_out,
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
#[derive(Debug)]
pub struct SiftRsParDecodeDkeysArgs<'a0, 'a1> {
    pub nk: c_int,
    pub ktext: &'a0 [bool],
    pub dist_knulls: bool,
    pub ds_kw: c_int,
    pub rk: *const u64,
    pub str_ptr: *const u8,
    pub str_len: u32,
    pub key_out: *mut i64,
    pub str_out: &'a1 mut [CSiftAggStrIn],
}
pub unsafe fn sift_rs_par_decode_dkeys(
    SiftRsParDecodeDkeysArgs {
        nk,
        ktext,
        dist_knulls,
        ds_kw,
        rk,
        str_ptr,
        str_len,
        key_out,
        str_out,
    }: SiftRsParDecodeDkeysArgs<'_, '_>,
) -> u64 {
    let nku = nk.max(0) as usize;
    let kwu = ds_kw.max(0) as usize;
    let (kt, rks, ko, so) = unsafe {
        (
            ktext,
            opt_slice(rk, kwu),
            slice::from_raw_parts_mut(key_out, nku),
            str_out,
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
#[derive(Debug)]
pub struct SiftRsParUnpackDistAccsArgs<'a0, 'a1, 'a2, 'a3> {
    pub naggs: c_int,
    pub agg_kinds: &'a0 [u32],
    pub row_rows: u64,
    pub row_distinct: u64,
    pub row_sums: &'a1 [u64],
    pub nsum: c_int,
    pub row_mm: &'a2 [CSiftStrRef],
    pub nmm: c_int,
    pub acc_out: &'a3 mut [CSiftAggAccIn],
}
pub fn sift_rs_par_unpack_dist_accs(
    SiftRsParUnpackDistAccsArgs {
        naggs,
        agg_kinds,
        row_rows,
        row_distinct,
        row_sums,
        nsum,
        row_mm,
        nmm,
        acc_out,
    }: SiftRsParUnpackDistAccsArgs<'_, '_, '_, '_>,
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
pub unsafe fn sift_rs_par_add_leaf(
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
    *nl_ref = n as i32;
    idx as i32
}
#[derive(Debug)]
pub struct SiftRsParPinFoldAccsArgs<'a0, 'a1, 'a2> {
    pub naggs: c_int,
    pub agg_kinds: &'a0 [u32],
    pub n_slots: *const i8,
    pub v_slots: *const i8,
    pub row_count: u64,
    pub row_sums: &'a1 [u64],
    pub nsum: c_int,
    pub acc_out: &'a2 mut [CSiftAggAccIn],
}
pub unsafe fn sift_rs_par_pin_fold_accs(
    SiftRsParPinFoldAccsArgs {
        naggs,
        agg_kinds,
        n_slots,
        v_slots,
        row_count,
        row_sums,
        nsum,
        acc_out,
    }: SiftRsParPinFoldAccsArgs<'_, '_, '_>,
) {
    let nau = naggs.max(0) as usize;
    let _nsu = nsum.max(0) as usize;
    let (ak, ns, vs, rs, ao) = unsafe {
        (
            agg_kinds,
            (!n_slots.is_null()).then(|| slice::from_raw_parts(n_slots, nau)),
            (!v_slots.is_null()).then(|| slice::from_raw_parts(v_slots, nau)),
            row_sums,
            acc_out,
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
pub unsafe fn sift_rs_par_pin_fold_word_keys(
    nk: c_int,
    strs_mask: u32,
    row_keys: *const u64,
    row_strs: &[CSiftStrRef],
    key_out: *mut i64,
    str_out: &mut [CSiftAggStrIn],
) -> u64 {
    let nku = nk.max(0) as usize;
    let (rk, rs, ko, so) = unsafe {
        (
            opt_slice(row_keys, nku),
            row_strs,
            slice::from_raw_parts_mut(key_out, nku),
            str_out,
        )
    };
    let slens = copy_str_keys(nku, strs_mask, rs, so);
    unpack_pin_word_keys(nku, strs_mask, rk, &slens[..nku], ko)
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
