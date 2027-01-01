use sift_codec::f8_from_key;

pub fn alp_bytes(blob: &[u8], vals: &[f64], keys: &[i64], raw_cap: u64) -> Option<Vec<u8>> {
    if vals.len() != keys.len() {
        return None;
    }
    let patches = vals
        .iter()
        .copied()
        .zip(keys.iter().copied())
        .enumerate()
        .filter(|(_, (v, k))| v.is_nan() && v.to_bits() != f8_from_key(*k).to_bits());
    let npatch = patches.clone().count();
    let values_at = (8 + blob.len()).next_multiple_of(8) + (npatch * 4).next_multiple_of(8);
    let len = values_at + npatch * 8;
    if len as u64 >= raw_cap {
        return None;
    }
    let mut out = Vec::with_capacity(len);
    out.extend_from_slice(&(blob.len() as u32).to_le_bytes());
    out.extend_from_slice(&(npatch as u32).to_le_bytes());
    out.extend_from_slice(blob);
    out.resize(out.len().next_multiple_of(8), 0);
    for (i, _) in patches.clone() {
        out.extend_from_slice(&(i as u32).to_le_bytes());
    }
    out.resize(values_at, 0);
    for (_, (v, _)) in patches {
        out.extend_from_slice(&v.to_le_bytes());
    }
    Some(out)
}
