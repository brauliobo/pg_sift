use core::slice;
use sift_f2_agg::unnest::two_stream_exec::{
    dict_resolve_todo, dict_scatter_keep, gather_dict_fixed, par_arm_cap,
};
use sift_vec::VEC_WORDS;

/// # Safety
/// All slices must match their declared bounds.
pub unsafe fn sift_rs_unnest_dict_scatter_keep(
    codes: *const u32,
    valid0: *const u64,
    dict_n: u32,
    dict_keep: *const u64,
    elem_lo: u32,
    elem_hi: u32,
    batch_keep: *mut u64,
) {
    if codes.is_null() || dict_keep.is_null() || batch_keep.is_null() || elem_lo >= elem_hi {
        return;
    }
    let hi = elem_hi as usize;
    let dwords = (dict_n as usize + 1).div_ceil(64);
    let bwords = hi.div_ceil(64);
    // SAFETY: caller guarantees valid buffers covering `0..elem_hi` and `0..=dict_n`.
    let cs = unsafe { slice::from_raw_parts(codes, hi) };
    let v0 = (!valid0.is_null()).then(|| {
        // SAFETY: caller guarantees `valid0` covers `hi` bits.
        unsafe { slice::from_raw_parts(valid0, bwords) }
    });
    // SAFETY: caller guarantees `dict_keep` covers `dict_n + 1` bits.
    // SAFETY: caller guarantees `batch_keep` has `bwords` words.
    let (dk, bk) = unsafe {
        (
            slice::from_raw_parts(dict_keep, dwords),
            slice::from_raw_parts_mut(batch_keep, bwords),
        )
    };
    dict_scatter_keep(cs, v0, dict_n, dk, elem_lo as usize, hi, bk);
}

/// # Safety
/// The batch indices must address codes and valid bits. The dictionary has one extra null slot.
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn resolve_codes(
    eidx: *const u32,
    codes: *const u32,
    valid0: *const u64,
    codes_out: &mut [u32],
    e0_valid: *mut u64,
    seen: *mut u8,
    todo: &mut [u32],
    dict_n: u32,
) -> (u32, bool) {
    if eidx.is_null() || codes.is_null() || seen.is_null() {
        return (0, true);
    }
    // SAFETY: the batch supplies one index per output and an optional vector-sized mask.
    let (indices, valid_out) = unsafe {
        (
            slice::from_raw_parts(eidx, codes_out.len()),
            e0_valid.cast::<[u64; VEC_WORDS]>().as_mut(),
        )
    };
    let len = indices
        .iter()
        .copied()
        .filter(|&i| i != u32::MAX)
        .max()
        .map_or(0, |i| i as usize + 1);
    // SAFETY: len covers the highest referenced element. The seen table includes the null code.
    let (codes, valid, seen) = unsafe {
        (
            slice::from_raw_parts(codes, len),
            (!valid0.is_null()).then(|| slice::from_raw_parts(valid0, len.div_ceil(64))),
            slice::from_raw_parts_mut(seen, dict_n as usize + 1),
        )
    };
    let (count, all_valid) = dict_resolve_todo(
        indices,
        codes,
        valid,
        dict_n,
        codes_out,
        valid_out.map(|v| v.as_mut_slice()),
        seen,
        todo,
    );
    (count as u32, all_valid)
}

/// # Safety
/// Input and output have width bytes per dictionary entry (including null) and per code.
pub(super) unsafe fn gather_fixed(
    dict_data: *const u8,
    dict_valid: *const u64,
    dict_n: u32,
    codes_out: &[u32],
    width: usize,
    out_data: *mut u8,
    out_valid: *mut u64,
) -> bool {
    if dict_data.is_null() || out_data.is_null() || out_valid.is_null() || width == 0 {
        return true;
    }
    let dn = dict_n as usize + 1;
    let mu = codes_out.len();
    // SAFETY: caller guarantees valid source and destination buffers.
    let dd = unsafe { slice::from_raw_parts(dict_data, dn * width) };
    let dv = if dict_valid.is_null() {
        None
    } else {
        // SAFETY: `dict_valid` covers `dict_n + 1` bits.
        Some(unsafe { slice::from_raw_parts(dict_valid, dn.div_ceil(64)) })
    };
    // SAFETY: each output code has width writable bytes and out_valid is one vector mask.
    let (data, valid) = unsafe {
        (
            slice::from_raw_parts_mut(out_data, mu * width),
            &mut *out_valid.cast::<[u64; VEC_WORDS]>(),
        )
    };
    gather_dict_fixed(dd, dv, codes_out, width, data, valid)
}

pub extern "C" fn sift_rs_two_stream_par_arm_cap(
    budget: u64,
    narms: i32,
    cell_sz: usize,
    max_cap: u32,
) -> u32 {
    par_arm_cap(budget, narms, cell_sz, max_cap)
}
