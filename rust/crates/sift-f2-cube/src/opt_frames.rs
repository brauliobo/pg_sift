//! Sub-frame dset and sparse dim/rollup wire codecs (`opt_stream.c`).

use sift_f2_wire::meas_mask::put_varint_vec;

// ---------------------------------------------------------------------------
// Sub-frame dset & sparse dim/rollup codecs (`opt_stream.c`)
// ---------------------------------------------------------------------------

pub fn encode_masked_subframes(
    out: &mut Vec<u8>,
    count: usize,
    present_mask: u64,
    mut encode_one: impl FnMut(&mut Vec<u8>, usize),
) {
    let mut subs: Vec<Vec<u8>> = Vec::with_capacity(count);
    for idx in 0..count {
        if ((present_mask >> idx) & 1) == 0 {
            continue;
        }
        let mut s = Vec::new();
        encode_one(&mut s, idx);
        subs.push(s);
    }
    for s in &subs {
        put_varint_vec(out, s.len() as u64);
    }
    for s in &subs {
        out.extend_from_slice(s);
    }
}
