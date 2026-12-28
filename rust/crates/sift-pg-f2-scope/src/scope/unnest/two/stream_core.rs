use core::slice;
use sift_f2_agg::unnest::two_stream_exec::{
    DictResolveTodoArgs, dict_resolve_todo, dict_scatter_keep, gather_dict_fixed, par_arm_cap,
};
use sift_vec::VEC_WORDS;
pub unsafe fn sift_rs_unnest_dict_scatter_keep(
    codes: *const u32,
    valid0: *const u64,
    dict_n: u32,
    dict_keep: *const u64,
    elem_lo: u32,
    elem_hi: u32,
    batch_keep: *mut u64,
) {
    unsafe {
        if codes.is_null() || dict_keep.is_null() || batch_keep.is_null() || elem_lo >= elem_hi {
            return;
        }
        let hi = elem_hi as usize;
        let dwords = (dict_n as usize + 1).div_ceil(64);
        let bwords = hi.div_ceil(64);
        let cs = slice::from_raw_parts(codes, hi);
        let v0 = (!valid0.is_null()).then(|| slice::from_raw_parts(valid0, bwords));
        let (dk, bk) = (
            slice::from_raw_parts(dict_keep, dwords),
            slice::from_raw_parts_mut(batch_keep, bwords),
        );
        dict_scatter_keep(cs, v0, dict_n, dk, elem_lo as usize, hi, bk);
    }
}
pub(crate) struct ResolveCodesArgs<'a0, 'a1> {
    pub(crate) eidx: *const u32,
    pub(crate) codes: *const u32,
    pub(crate) valid0: *const u64,
    pub(crate) codes_out: &'a0 mut [u32],
    pub(crate) e0_valid: *mut u64,
    pub(crate) seen: *mut u8,
    pub(crate) todo: &'a1 mut [u32],
    pub(crate) dict_n: u32,
}
pub(crate) unsafe fn resolve_codes(
    ResolveCodesArgs {
        eidx,
        codes,
        valid0,
        codes_out,
        e0_valid,
        seen,
        todo,
        dict_n,
    }: ResolveCodesArgs<'_, '_>,
) -> (u32, bool) {
    unsafe {
        if eidx.is_null() || codes.is_null() || seen.is_null() {
            return (0, true);
        }
        let (indices, valid_out) = (
            slice::from_raw_parts(eidx, codes_out.len()),
            e0_valid.cast::<[u64; VEC_WORDS]>().as_mut(),
        );
        let len = indices
            .iter()
            .copied()
            .filter(|&i| i != u32::MAX)
            .max()
            .map_or(0, |i| i as usize + 1);
        let (codes, valid, seen) = (
            slice::from_raw_parts(codes, len),
            (!valid0.is_null()).then(|| slice::from_raw_parts(valid0, len.div_ceil(64))),
            slice::from_raw_parts_mut(seen, dict_n as usize + 1),
        );
        let (count, all_valid) = dict_resolve_todo(DictResolveTodoArgs {
            eidx: indices,
            codes,
            valid0: valid,
            dict_n,
            codes_out,
            e0_valid: valid_out.map(|v| v.as_mut_slice()),
            seen,
            todo,
        });
        (count as u32, all_valid)
    }
}
pub(crate) unsafe fn gather_fixed(
    dict_data: *const u8,
    dict_valid: *const u64,
    dict_n: u32,
    codes_out: &[u32],
    width: usize,
    out_data: *mut u8,
    out_valid: *mut u64,
) -> bool {
    unsafe {
        if dict_data.is_null() || out_data.is_null() || out_valid.is_null() || width == 0 {
            return true;
        }
        let dn = dict_n as usize + 1;
        let mu = codes_out.len();
        let dd = slice::from_raw_parts(dict_data, dn * width);
        let dv = if dict_valid.is_null() {
            None
        } else {
            Some(slice::from_raw_parts(dict_valid, dn.div_ceil(64)))
        };
        let (data, valid) = (
            slice::from_raw_parts_mut(out_data, mu * width),
            &mut *out_valid.cast::<[u64; VEC_WORDS]>(),
        );
        gather_dict_fixed(dd, dv, codes_out, width, data, valid)
    }
}
pub fn sift_rs_two_stream_par_arm_cap(
    budget: u64,
    narms: i32,
    cell_sz: usize,
    max_cap: u32,
) -> u32 {
    par_arm_cap(budget, narms, cell_sz, max_cap)
}
