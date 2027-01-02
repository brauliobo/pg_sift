#![cfg(feature = "host-pg")]
#![forbid(unsafe_code)]
//! Quantized key codec fuzz & SIMD differential tests (replaces `tools/gquant/test.c`).
//! Set `SIFT_GQUANT_N` to scale iteration counts (default `1`).

use sift_abi::hash::splitmix64_next;
use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512, SIFT_SIMD_SCALAR};
use sift_pg_table::col::gquant::{sift_gq_decode_for_level, sift_gq_encode, sift_gq_kmax};

const GQ_MB: usize = 32;
const SHAPES: usize = 9;
const GQ_WMAX: usize = 24;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        splitmix64_next(&mut self.0)
    }
}

fn gen_keys(rng: &mut Rng, shape: usize, n: usize, k: &mut [i64]) {
    let base = (rng.next() >> 3) as i64;
    for (i, slot) in k[..n].iter_mut().enumerate() {
        *slot = match shape {
            0 => (rng.next() % (300 * 86_400 * 1_000_000)) as i64 - 100_000_000_000,
            1 => (rng.next() % 100) as i64 * 259_200_000,
            2 => (rng.next() % (n as u64 * 37)) as i64,
            3 => (rng.next() % 1430) as i64 * 86_400_000_000,
            4 => base,
            5 => base + i as i64,
            6 => (rng.next() % 8) as i64 * 1_000_000 + (i / 64) as i64 * 100_000_000,
            7 => {
                if rng.next() & 1 != 0 {
                    (rng.next() % 1000) as i64
                } else {
                    (rng.next() % 1_000_000_000) as i64 + 100_000_000_000
                }
            }
            _ => {
                if rng.next() % 50 == 0 {
                    (rng.next() >> 4) as i64
                } else {
                    (rng.next() % 5000) as i64
                }
            }
        };
    }
    k[..n].sort_unstable();
}

fn check_levels(blob: &[u8], m: usize, first: i64, detected: u32, what: &str, shape: usize, q: u32, checks: &mut u64) {
    let mut want = vec![0i64; m];
    let mut got = vec![0i64; m];
    let w = sift_gq_decode_for_level(SIFT_SIMD_SCALAR as i32, blob, first, &mut want);
    for l in SIFT_SIMD_AVX2..=SIFT_SIMD_AVX512 {
        if l > detected {
            break;
        }
        got.fill(0x5a5a_5a5a_5a5a_5a5a);
        let g = sift_gq_decode_for_level(l as i32, blob, first, &mut got);
        *checks += 1;
        assert_eq!(g, w, "{what}: shape {shape} n {m} q {q} level {l}");
        if w.is_some() {
            assert_eq!(got, want, "{what}: shape {shape} n {m} q {q} level {l}");
        }
    }
}

fn craft(rng: &mut Rng, m: usize, first: i64, want: &mut [i64]) -> (Vec<u8>, u32) {
    let nmb = m.div_ceil(GQ_MB);
    let mut blob = vec![0u8; 1 + nmb * (1 + 128 + 2 + 32 + 128)];
    let sh = (rng.next() % 64) as u32;
    blob[0] = sh as u8;
    let mut len = 1usize;
    let mut q = 0u32;
    for j in 0..nmb {
        let w = if rng.next() % 8 == 0 { rng.next() % 33 } else { rng.next() % 16 } as usize;
        let n = if rng.next() % 3 == 0 { 1 + rng.next() as usize % GQ_MB } else { 0 };
        let e = if n != 0 { (rng.next() % 33) as usize } else { 0 };
        let mut d = [0u32; GQ_MB];
        let s = &mut blob[len..];
        for di in &mut d {
            *di = if w == 0 { 0 } else { (rng.next() & ((1u64 << w) - 1)) as u32 };
        }
        s[0] = (w | if n != 0 { 0x80 } else { 0 }) as u8;
        for (i, &di) in d.iter().enumerate() {
            for b in 0..w {
                if (di >> b) & 1 != 0 {
                    let bit = i * w + b;
                    s[1 + (bit >> 3)] |= 1 << (bit & 7);
                }
            }
        }
        let mut used = 1 + 4 * w;
        if n != 0 {
            let mut taken = [false; GQ_MB];
            s[used] = n as u8;
            s[used + 1] = e as u8;
            let pos_off = used + 2;
            let hi_off = pos_off + n;
            for k in 0..n {
                let v = if e == 0 { 0 } else { (rng.next() & ((1u64 << e) - 1)) as u32 };
                let at = loop {
                    let cand = rng.next() as usize % GQ_MB;
                    if !taken[cand] {
                        taken[cand] = true;
                        break cand;
                    }
                };
                s[pos_off + k] = at as u8;
                for b in 0..e {
                    if (v >> b) & 1 != 0 {
                        let bit = k * e + b;
                        s[hi_off + (bit >> 3)] |= 1 << (bit & 7);
                    }
                }
                if w < 32 {
                    d[at] |= v << w;
                }
            }
            used += 2 + n + (n * e).div_ceil(8);
        }
        for (i, &di) in d.iter().enumerate() {
            if j * GQ_MB + i >= m {
                break;
            }
            q = q.wrapping_add(di);
            want[j * GQ_MB + i] = (first as u64).wrapping_add(u64::from(q) << sh) as i64;
        }
        len += used;
    }
    blob.truncate(len);
    (blob, sh)
}

fn scale_n() -> usize {
    std::env::var("SIFT_GQUANT_N").ok().and_then(|s| s.parse().ok()).filter(|&n: &usize| n > 0).unwrap_or(1)
}

#[test]
fn gquant_fuzz() {
    let iters = scale_n() * 400;
    let qs = [1u32, 2, 4, 8, 16];
    let detected = sift_simd::rebind_mode(sift_simd::SimdMode::Auto).detected;
    let mut rng = Rng(88_172_645_463_325_252);
    let (mut patched, mut blobs, mut checks) = (0u64, 0u64, 0u64);
    let mut wide = [0u64; GQ_WMAX + 1];
    let mut keys = [0i64; 512];

    for it in 0..iters {
        for shape in 0..SHAPES {
            let m = if it % 5 == 0 { 512 } else { 1 + rng.next() as usize % 512 };
            let q = qs[rng.next() as usize % qs.len()];
            gen_keys(&mut rng, shape, m, &mut keys);
            let mut blob = Vec::new();
            let written = sift_gq_encode(&keys[..m], q, &mut blob);
            assert_eq!(written as usize, blob.len());
            blobs += 1;

            let mut p = 1usize;
            for j in 0..m.div_ceil(GQ_MB) {
                let _ = j;
                let w = (blob[p] & 0x7f) as usize;
                let mut used = 1 + 4 * w;
                patched += u64::from(blob[p] >> 7);
                wide[w.min(GQ_WMAX)] += 1;
                if blob[p] & 0x80 != 0 {
                    used += 2
                        + blob[p + used] as usize
                        + (blob[p + used] as usize * blob[p + used + 1] as usize).div_ceil(8);
                }
                p += used;
            }

            let mut kmin = vec![0i64; m + 1];
            kmin[m] = i64::MIN;
            let sh = sift_gq_decode_for_level(SIFT_SIMD_SCALAR as i32, &blob, keys[0], &mut kmin[..m])
                .expect("sound blob refused");
            assert_eq!(kmin[0], keys[0]);
            for i in 0..m {
                assert!(keys[i] >= kmin[i] && keys[i] <= sift_gq_kmax(kmin[i], sh));
                if i > 0 {
                    assert!(kmin[i] >= kmin[i - 1]);
                }
            }
            assert_eq!(kmin[m], i64::MIN);
            check_levels(&blob, m, keys[0], detected, "levels", shape, q, &mut checks);

            for d in 0..6 {
                let mut dm = blob.clone();
                let nc = 1 + rng.next() as usize % 3;
                for _ in 0..nc {
                    let idx = rng.next() as usize % dm.len();
                    dm[idx] = rng.next() as u8;
                }
                let dl = if d == 5 { rng.next() as usize % (dm.len() + 1) } else { dm.len() };
                check_levels(&dm[..dl], m, keys[0], detected, "damaged", shape, q, &mut checks);
            }
        }
    }

    for _ in 0..(iters * 4) {
        let m = 1 + rng.next() as usize % 512;
        let first = rng.next() as i64;
        let mut want = vec![0i64; m];
        let mut got = vec![0i64; m];
        let (blob, sh) = craft(&mut rng, m, first, &mut want);
        blobs += 1;
        for l in SIFT_SIMD_SCALAR..=SIFT_SIMD_AVX512 {
            if l > detected {
                break;
            }
            got.fill(0x5a5a_5a5a_5a5a_5a5a);
            checks += 1;
            let gsh = sift_gq_decode_for_level(l as i32, &blob, first, &mut got).expect("crafted blob refused");
            assert_eq!(gsh, sh);
            assert_eq!(got, want);
        }
        check_levels(&blob, m, first, detected, "crafted", 99, 0, &mut checks);
    }

    println!(
        "{blobs} blobs, {checks} decoder comparisons, {patched} mini-blocks patched; widths: {}",
        wide.iter().enumerate().map(|(w, c)| format!("{w}:{c}")).collect::<Vec<_>>().join(" ")
    );
}
