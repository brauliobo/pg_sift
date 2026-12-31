use crate::guard::{opt_slice, opt_slice_mut};
use sift_f2_agg::unnest::two_stream_exec::{DictResolveTodoArgs, dict_resolve_todo, gather_dict_fixed, par_arm_cap};
use sift_vec::VEC_WORDS;
pub(crate) unsafe fn resolve_codes(
    eidx: *const u32,
    codes: *const u32,
    valid0: *const u64,
    codes_out: &mut [u32],
    e0_valid: *mut u64,
    seen: *mut u8,
    todo: &mut [u32],
    dict_n: u32,
) -> (u32, bool) {
    unsafe {
        if eidx.is_null() || codes.is_null() || seen.is_null() {
            return (0, true);
        }
        let (indices, valid_out) = (opt_slice(eidx, codes_out.len()), e0_valid.cast::<[u64; VEC_WORDS]>().as_mut());
        let len = indices.iter().copied().filter(|&i| i != u32::MAX).max().map_or(0, |i| i as usize + 1);
        let (codes, valid, seen) = (
            opt_slice(codes, len),
            (!valid0.is_null()).then(|| opt_slice(valid0, len.div_ceil(64))),
            opt_slice_mut(seen, dict_n as usize + 1),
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
        let dd = opt_slice(dict_data, dn * width);
        let dv = if dict_valid.is_null() { None } else { Some(opt_slice(dict_valid, dn.div_ceil(64))) };
        let (data, valid) = (opt_slice_mut(out_data, mu * width), &mut *out_valid.cast::<[u64; VEC_WORDS]>());
        gather_dict_fixed(dd, dv, codes_out, width, data, valid)
    }
}
pub fn sift_rs_two_stream_par_arm_cap(budget: u64, narms: i32, cell_sz: usize, max_cap: u32) -> u32 {
    par_arm_cap(budget, narms, cell_sz, max_cap)
}
