use super::*;
use sift_bm25::bitmap::{ContainerType, chunk::chunk_encode, chunk_count, chunk_offsets, chunk_pagemask, chunk_width};
use sift_pg_core::bm25::simd::SIFT_VEC_PRED_AND;
use std::time::Instant;

fn chunks(tids: &[u64]) -> Vec<(u32, Vec<u8>)> {
    tids.chunk_by(|&a, &b| gid(a) == gid(b))
        .map(|group| {
            let mut pages = [0u64; 4];
            let mut offsets = Vec::new();
            for row in group.chunk_by(|&a, &b| a >> 16 == b >> 16) {
                let pg = ((row[0] >> 16) & 255) as usize;
                pages[pg / 64] |= 1 << (pg % 64);
                let mut mask = [0u64; 8];
                for &tid in row {
                    let off = (tid & 65535) as usize - 1;
                    mask[off / 64] |= 1 << (off % 64);
                }
                offsets.extend(mask);
            }
            (gid(group[0]), chunk_encode(&pages, &offsets, ContainerType::Bitmap))
        })
        .collect()
}

fn bitmap_group(gid: u32, bytes: &[u8]) -> SiftGrp {
    SiftGrp {
        gid,
        w: chunk_width(bytes) as u32,
        base: 0,
        n: chunk_count(bytes),
        pages: chunk_pagemask(bytes),
        off: bytes[36..].as_ptr(),
    }
}

#[repr(align(64))]
struct Masks([u64; 2048]);
fn count(a: &[(u32, Vec<u8>)], b: &[(u32, Vec<u8>)], canonical: bool) -> u64 {
    let (mut x, mut y) = (Masks([0; 2048]), Masks([0; 2048]));
    let (mut i, mut j, mut total) = (0, 0, 0);
    let kernels = active_kernels();
    while i < a.len() && j < b.len() {
        let (id, left) = &a[i];
        let (other, right) = &b[j];
        if id == other {
            if canonical {
                let (pa, pb) = (chunk_pagemask(left), chunk_pagemask(right));
                let sel = std::array::from_fn(|k| pa[k] & pb[k]);
                let n = chunk_offsets(left, &sel, &mut x.0);
                assert_eq!(n, chunk_offsets(right, &sel, &mut y.0));
                unsafe {
                    let out = x.0.as_mut_ptr();
                    (kernels.vop)(out, out, y.0.as_ptr(), 8 * n, SIFT_VEC_PRED_AND);
                    total += (kernels.popcount)(out.cast(), 64 * n);
                }
            } else {
                let ga = bitmap_group(*id, left);
                let gb = bitmap_group(*id, right);
                total += unsafe { crate::chunk::sift_grp_and_count(&ga, &gb) };
            }
        }
        i += usize::from(id <= other);
        j += usize::from(other <= id);
    }
    total
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_codec_canon(a: *const u64, na: usize, b: *const u64, nb: usize) {
    let (a, b) = unsafe { (chunks(crate::guard::opt_slice(a, na)), chunks(crate::guard::opt_slice(b, nb))) };
    for isa in isas() {
        let mut best = [f64::INFINITY; 2];
        let mut result = [0; 2];
        for _ in 0..7 {
            for mode in 0..2 {
                let start = Instant::now();
                for _ in 0..10 {
                    result[mode] = std::hint::black_box(count(&a, &b, mode == 1));
                }
                best[mode] = best[mode].min(start.elapsed().as_secs_f64() / 10.0);
            }
        }
        assert_eq!(result[0], result[1], "{isa}");
        let input = (na + nb) as f64 / 1e6;
        println!("{isa:<7} {:10.0} {:10.0} {:9.2}x", input / best[0], input / best[1], best[1] / best[0]);
    }
}
