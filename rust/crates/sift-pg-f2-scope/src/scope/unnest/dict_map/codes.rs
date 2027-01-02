use sift_f2_agg::unnest::two_stream_exec::{DictResolveTodoArgs, dict_resolve_todo, gather_dict_fixed};
use sift_vec::VEC_WORDS;
pub(crate) fn resolve_codes(
    indices: &[u32],
    codes: &[u32],
    valid0: Option<&[u64]>,
    codes_out: &mut [u32],
    e0_valid: Option<&mut [u64; VEC_WORDS]>,
    seen: &mut [u8],
    todo: &mut [u32],
    dict_n: u32,
) -> (u32, bool) {
    let (count, all_valid) = dict_resolve_todo(DictResolveTodoArgs {
        eidx: indices,
        codes,
        valid0,
        dict_n,
        codes_out,
        e0_valid: e0_valid.map(|v| v.as_mut_slice()),
        seen,
        todo,
    });
    (count as u32, all_valid)
}
pub(crate) fn gather_fixed(
    dict_data: &[u8],
    dict_valid: Option<&[u64]>,
    codes_out: &[u32],
    width: usize,
    out_data: &mut [u8],
    out_valid: &mut [u64; VEC_WORDS],
) -> bool {
    if dict_data.is_empty() || out_data.is_empty() || width == 0 {
        return true;
    }
    gather_dict_fixed(dict_data, dict_valid, codes_out, width, out_data, out_valid)
}
