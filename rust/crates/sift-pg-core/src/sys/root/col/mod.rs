pub mod abi;
pub use sift_shred::suggest;

pub fn sift_rs_srcfold_and_gate<const N: usize>(mask: &mut [u64; N], allowed: &[u64; N]) -> u16 {
    mask.iter_mut()
        .zip(allowed)
        .map(|(d, a)| {
            *d &= *a;
            d.count_ones()
        })
        .sum::<u32>() as u16
}
