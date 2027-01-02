#![cfg(all(feature = "host-pg", feature = "testing"))]
//! BM25 kernel equivalence, accuracy, bound, and top-k fuzz tests (replaces `tools/kernels/test.c`).
//! Env: `SIFT_KERNELS_MILLIONS` (default `0.005`), `SIFT_GRID_STRIDE` (default `7`), `KT_THREADS` (default `4`).

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::sync::atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering};
use sift_abi::hash::splitmix64_next;
use sift_abi::{SIFT_SIMD_AVX2, SIFT_SIMD_AVX512, SIFT_SIMD_NEON};
use sift_pg_base::cpu::sift_cpu;
use sift_pg_bm25::bm25_kern::{
    SIFT_KERN_SLOTS, SIFT_OFFMASK_WORDS, SiftBm25, SiftBm25Kernels, SiftTfPos, sift_kernels_avx2,
    sift_kernels_avx2_nopdep, sift_kernels_avx512, sift_kernels_neon,
};
use sift_pg_bm25::kernels::{
    SiftHit, SiftTopK, sift_kern_bm25_init, sift_kern_bound_u8, sift_kern_idf, sift_kern_term_weight,
    sift_kern_tf_encode, sift_kern_topk_init, sift_kern_topk_push, sift_kern_topk_sort, sift_kern_topk_theta,
    sift_kern_ub_weight, sift_kernels_for, sift_kernels_scalar,
};

const MAXPAGES: usize = 4;
const BOUND_TERMS: u32 = 256;
const BOUND_SAME: u32 = 32_768;
const KERN_PAD: usize = 64;

#[derive(Copy, Clone)]
struct Rng([u64; 4]);

impl Rng {
    fn seed(mut seed: u64) -> Self {
        Self([
            splitmix64_next(&mut seed),
            splitmix64_next(&mut seed),
            splitmix64_next(&mut seed),
            splitmix64_next(&mut seed),
        ])
    }

    fn next(&mut self) -> u64 {
        let s = &mut self.0;
        let x = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        x
    }

    fn below(&mut self, n: u32) -> u32 {
        (((self.next() >> 32).wrapping_mul(u64::from(n))) >> 32) as u32
    }

    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 * f64::from_bits(0x3CA0_0000_0000_0000) // 2^-53
    }
}

#[derive(Copy, Clone)]
struct Tab {
    name: &'static str,
    k: &'static SiftBm25Kernels,
}

impl Tab {
    fn knorm(&self, out: &mut [f32], rows: &[*const u16], mask: &[u64], npages: usize, bm: &SiftBm25) {
        // SAFETY: callers size `out` to `npages * SIFT_KERN_SLOTS`, `mask` to `npages * SIFT_OFFMASK_WORDS`, and each row past the last set bit.
        unsafe { (self.k.knorm)(out.as_mut_ptr(), rows.as_ptr(), mask.as_ptr(), npages as i32, bm) };
    }

    fn bm25_sel(
        &self,
        scores: &mut [f32],
        mask: &[u64],
        cand: &[u64],
        npages: usize,
        tf: Option<&[u8]>,
        knorm: &[f32],
        w: f32,
    ) -> i32 {
        let tf_ptr = tf.map_or(core::ptr::null(), |s| s.as_ptr());
        // SAFETY: callers size `scores`/`knorm` to `npages * SIFT_KERN_SLOTS`, `mask`/`cand` to `npages * SIFT_OFFMASK_WORDS`, and pad `tf`.
        unsafe {
            (self.k.bm25_sel)(
                scores.as_mut_ptr(),
                mask.as_ptr(),
                cand.as_ptr(),
                npages as i32,
                tf_ptr,
                knorm.as_ptr(),
                w,
            )
        }
    }

    fn prune_gt(&self, cand: &mut [u64], scores: &[f32], npages: usize, thr: f32) -> i32 {
        // SAFETY: callers size `cand` to `npages * SIFT_OFFMASK_WORDS` and `scores` to `npages * SIFT_KERN_SLOTS`.
        unsafe { (self.k.prune_gt)(cand.as_mut_ptr(), scores.as_ptr(), npages as i32, thr) }
    }

    fn max_merge(&self, scores: &mut [f32], other: &[f32], mask: &[u64], npages: usize) {
        // SAFETY: callers size `scores`/`other` to `npages * SIFT_KERN_SLOTS` and `mask` to `npages * SIFT_OFFMASK_WORDS`.
        unsafe { (self.k.max_merge)(scores.as_mut_ptr(), other.as_ptr(), mask.as_ptr(), npages as i32) };
    }

    fn select_gt(
        &self,
        slots: &mut [u16],
        vals: &mut [f32],
        scores: &[f32],
        mask: &[u64],
        npages: usize,
        theta: f32,
    ) -> i32 {
        // SAFETY: callers size `slots`/`vals`/`scores` to `npages * SIFT_KERN_SLOTS` and `mask` to `npages * SIFT_OFFMASK_WORDS`.
        unsafe {
            (self.k.select_gt)(
                slots.as_mut_ptr(),
                vals.as_mut_ptr(),
                scores.as_ptr(),
                mask.as_ptr(),
                npages as i32,
                theta,
            )
        }
    }

    fn tf_decode(&self, out: &mut [u8], l1: &[u8], nib: &[u8], esc: &[u8], pos: &mut SiftTfPos, count: u32) {
        // SAFETY: callers pad `out` and stream buffers with `KERN_PAD` bytes.
        unsafe { (self.k.tf_decode)(out.as_mut_ptr(), l1.as_ptr(), nib.as_ptr(), esc.as_ptr(), pos, count) };
    }

    fn expand(&self, out: &mut [u64], emask: &[u64], base: &[u64], rb: &[u64], bit0: u32, nwords: usize) -> i32 {
        // SAFETY: callers size `out`/`emask`/`base` to `nwords` and allocate enough `rb` words.
        unsafe { (self.k.expand)(out.as_mut_ptr(), emask.as_ptr(), base.as_ptr(), rb.as_ptr(), bit0, nwords as i32) }
    }

    fn ub_accum(&self, ub: &mut [f32], bounds: &[u8], w: f32, n: usize) {
        // SAFETY: callers size `ub` and `bounds` to at least `n`.
        unsafe { (self.k.ub_accum)(ub.as_mut_ptr(), bounds.as_ptr(), w, n as i32) };
    }
}

fn pick_f(r: &mut Rng, vals: &[f32], lo: f32, hi: f32) -> f32 {
    if r.below(2) != 0 { vals[r.below(vals.len() as u32) as usize] } else { lo + r.unit() as f32 * (hi - lo) }
}

fn rand_bm25(r: &mut Rng) -> SiftBm25 {
    const K1S: &[f32] = &[0.0, 1e-6, 0.5, 1.2, 2.0, 1000.0];
    const BS: &[f32] = &[0.0, 1e-6, 0.25, 0.75, 1.0];
    const AVGS: &[f32] = &[3.6e-15, 0.5, 1.0, 37.25, 1000.0, 65535.0, 1e9];
    let mut bm = SiftBm25 { k1: 0.0, b: 0.0, avgdl: 0.0, c0: 0.0, c1: 0.0 };
    sift_kern_bm25_init(&mut bm, pick_f(r, K1S, 0.0, 3.0), pick_f(r, BS, 0.0, 1.0), pick_f(r, AVGS, 1.0, 2000.0));
    bm
}

fn rand_dl(r: &mut Rng) -> u16 {
    match r.below(4) {
        0 => r.next() as u16,
        1 => [0u16, 1, 65535, 65534][r.below(4) as usize],
        _ => r.below(300) as u16,
    }
}

fn rand_tf(r: &mut Rng, p1: u32) -> u8 {
    let x = r.below(100);
    if x < p1 {
        1
    } else if x < 96 {
        (2 + r.below(15)) as u8
    } else if x < 98 {
        (17 + r.below(239)) as u8
    } else {
        [16u8, 17, 18, 255][r.below(4) as usize]
    }
}

fn rand_mask(r: &mut Rng, mask: &mut [u64], npages: usize) -> (usize, [usize; MAXPAGES]) {
    const OFFS: &[usize] = &[1, 2, 7, 8, 9, 15, 16, 17, 30, 63, 64, 65, 128, 291, 511, 512];
    const DENS: &[f64] = &[0.0, 0.02, 0.1, 0.25, 0.5, 0.9, 1.0];
    mask[..npages * SIFT_OFFMASK_WORDS].fill(0);
    let mut maxoff = [0usize; MAXPAGES];
    let mut pop = 0usize;
    for (p, slot) in maxoff.iter_mut().enumerate().take(npages) {
        let d = DENS[r.below(DENS.len() as u32) as usize];
        *slot = if r.below(3) != 0 { OFFS[r.below(OFFS.len() as u32) as usize] } else { 1 + r.below(512) as usize };
        for o in 0..*slot {
            if r.unit() < d {
                mask[p * SIFT_OFFMASK_WORDS + o / 64] |= 1u64 << (o % 64);
                pop += 1;
            }
        }
    }
    (pop, maxoff)
}

fn fill_garbage_f32(r: &mut Rng, out: &mut [f32]) {
    for chunk in out.chunks_mut(2) {
        let x = r.next();
        chunk[0] = f32::from_bits(x as u32);
        if let Some(c1) = chunk.get_mut(1) {
            *c1 = f32::from_bits((x >> 32) as u32);
        }
    }
}

fn f32_bits_eq(a: &[f32], b: &[f32]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
}

fn check_mask_kernels(r: &mut Rng, tabs: &[Tab], ncalls: &AtomicI64, nlanes: &AtomicI64) {
    let scalar = tabs[0];
    let npages = 1 + r.below(MAXPAGES as u32) as usize;
    let nslots = npages * SIFT_KERN_SLOTS;
    let nwords = npages * SIFT_OFFMASK_WORDS;
    let mut mask = vec![0u64; nwords];
    let (pop, maxoff) = rand_mask(r, &mut mask, npages);
    let bm = rand_bm25(r);
    let tf1 = r.below(8) == 0;
    let w = if r.below(8) != 0 { (r.unit() * 1e4) as f32 } else { 0.0 };

    let mut tf = vec![0u8; pop + KERN_PAD];
    for slot in &mut tf[..pop] {
        *slot = rand_tf(r, 75);
    }
    let dl_vecs: Vec<Vec<u16>> = (0..npages).map(|p| (0..maxoff[p]).map(|_| rand_dl(r)).collect()).collect();
    let dl_ptrs: Vec<*const u16> = dl_vecs.iter().map(|v| v.as_ptr()).collect();

    let (mut kn0, mut sc0, mut other) = (vec![0f32; nslots], vec![0f32; nslots], vec![0f32; nslots]);
    fill_garbage_f32(r, &mut kn0);
    fill_garbage_f32(r, &mut sc0);
    fill_garbage_f32(r, &mut other);
    for s in 0..nslots {
        if (mask[s / 64] >> (s % 64)) & 1 != 0 {
            sc0[s] = if r.below(4) != 0 { (r.unit() * 1e5) as f32 } else { 0.0 };
            other[s] = if r.below(4) != 0 { (r.unit() * 1e5) as f32 } else { sc0[s] };
        }
    }

    let mut kn = kn0.clone();
    scalar.knorm(&mut kn, &dl_ptrs, &mask, npages, &bm);
    let mut out = vec![0f32; nslots];
    for tab in &tabs[1..] {
        out.copy_from_slice(&kn0);
        tab.knorm(&mut out, &dl_ptrs, &mask, npages, &bm);
        assert!(f32_bits_eq(&out, &kn), "knorm mismatch on {}", tab.name);
    }

    let mut sc_ref = sc0.clone();
    let tf_opt = (!tf1).then_some(tf.as_slice());
    assert_eq!(scalar.bm25_sel(&mut sc_ref, &mask, &mask, npages, tf_opt, &kn, w), pop as i32);
    for s in 0..nslots {
        if (mask[s / 64] >> (s % 64)) & 1 != 0 {
            assert!(sc_ref[s].is_finite() && sc_ref[s] >= 0.0);
        }
    }
    for tab in &tabs[1..] {
        out.copy_from_slice(&sc0);
        assert_eq!(tab.bm25_sel(&mut out, &mask, &mask, npages, tf_opt, &kn, w), pop as i32);
        assert!(f32_bits_eq(&out, &sc_ref), "bm25_sel(all) mismatch on {}", tab.name);
    }

    let mut cand = vec![0u64; nwords];
    for i in 0..nwords {
        cand[i] = if r.below(4) != 0 { r.next() & (mask[i] | r.next()) } else { mask[i] };
    }
    let thr = [f32::NEG_INFINITY, f32::INFINITY, 0.0, 5e4, sc0[r.below(nslots as u32) as usize]][r.below(5) as usize];
    sc_ref.copy_from_slice(&sc0);
    assert_eq!(scalar.bm25_sel(&mut sc_ref, &mask, &cand, npages, tf_opt, &kn, w), pop as i32);
    for s in 0..nslots {
        let active = (mask[s / 64] >> (s % 64)) & 1 != 0 && (cand[s / 64] >> (s % 64)) & 1 != 0;
        if !active {
            assert_eq!(sc_ref[s].to_bits(), sc0[s].to_bits());
        }
    }
    let mut cref = cand.clone();
    let nref = scalar.prune_gt(&mut cref, &sc0, npages, thr);
    for s in 0..nslots {
        let got = (cref[s / 64] >> (s % 64)) & 1 != 0;
        let want = (cand[s / 64] >> (s % 64)) & 1 != 0 && sc0[s] > thr;
        assert_eq!(got, want);
    }
    let mut cout = vec![0u64; nwords];
    for tab in &tabs[1..] {
        out.copy_from_slice(&sc0);
        assert_eq!(tab.bm25_sel(&mut out, &mask, &cand, npages, tf_opt, &kn, w), pop as i32);
        assert!(f32_bits_eq(&out, &sc_ref), "bm25_sel mismatch on {}", tab.name);
        cout.copy_from_slice(&cand);
        assert_eq!(tab.prune_gt(&mut cout, &sc0, npages, thr), nref);
        assert_eq!(cout, cref, "prune_gt mismatch on {}", tab.name);
    }

    sc_ref.copy_from_slice(&sc0);
    scalar.max_merge(&mut sc_ref, &other, &mask, npages);
    for tab in &tabs[1..] {
        out.copy_from_slice(&sc0);
        tab.max_merge(&mut out, &other, &mask, npages);
        assert!(f32_bits_eq(&out, &sc_ref), "max_merge mismatch on {}", tab.name);
    }

    let theta = if pop != 0 && r.below(2) != 0 {
        let s = loop {
            let cand_s = r.below(nslots as u32) as usize;
            if (mask[cand_s / 64] >> (cand_s % 64)) & 1 != 0 {
                break cand_s;
            }
        };
        sc0[s]
    } else {
        [f32::NEG_INFINITY, f32::INFINITY, 0.0, 5e4][r.below(4) as usize]
    };
    let (mut sref, mut vref) = (vec![0u16; nslots], vec![0f32; nslots]);
    let (mut sout, mut vout) = (vec![0u16; nslots], vec![0f32; nslots]);
    let ref_n = scalar.select_gt(&mut sref, &mut vref, &sc0, &mask, npages, theta);
    for tab in &tabs[1..] {
        let n = tab.select_gt(&mut sout, &mut vout, &sc0, &mask, npages, theta);
        assert_eq!(n, ref_n, "select_gt count mismatch on {}", tab.name);
        let nu = n as usize;
        assert_eq!(sout[..nu], sref[..nu], "select_gt slots mismatch on {}", tab.name);
        assert!(f32_bits_eq(&vout[..nu], &vref[..nu]), "select_gt vals mismatch on {}", tab.name);
    }
    ncalls.fetch_add((4 * tabs.len()) as i64, Ordering::Relaxed);
    nlanes.fetch_add((4 * tabs.len() * pop) as i64, Ordering::Relaxed);
}

fn check_tf(r: &mut Rng, tabs: &[Tab], ncalls: &AtomicI64, nlanes: &AtomicI64) {
    let count = if r.below(8) != 0 { r.below(2000) } else { r.below(70_000) } as usize;
    let p0 = SiftTfPos { rank: r.below(128), nib: r.below(64), esc: r.below(32) };
    let p1 = [0u32, 50, 75, 95, 100][r.below(5) as usize];
    let mut tf = vec![0u8; count + 1];
    let (mut m, mut e) = (0u32, 0u32);
    for slot in &mut tf[..count] {
        let v = rand_tf(r, p1);
        *slot = v;
        m += u32::from(v > 1);
        e += u32::from(v > 16);
    }
    let l1n = (p0.rank as usize + count).div_ceil(8);
    let nibn = (p0.nib as usize + m as usize).div_ceil(2);
    let escn = p0.esc as usize + e as usize;
    let mut l1 = vec![0u8; l1n + KERN_PAD];
    let mut nib = vec![0u8; nibn + KERN_PAD];
    let mut esc = vec![0u8; escn + KERN_PAD];
    let mut pe = p0;
    if count > 0 {
        // SAFETY: `l1`, `nib`, `esc` are sized to hold the encoded run from `p0`.
        unsafe {
            sift_kern_tf_encode(l1.as_mut_ptr(), nib.as_mut_ptr(), esc.as_mut_ptr(), &mut pe, tf.as_ptr(), count as u32)
        };
    }
    assert_eq!((pe.rank, pe.nib, pe.esc), (p0.rank + count as u32, p0.nib + m, p0.esc + e));
    let mut out = vec![0u8; count + KERN_PAD];
    for tab in tabs {
        let mut pos = p0;
        let mut done = 0usize;
        while done < count {
            let piece = if r.below(3) != 0 { count - done } else { r.below((count - done + 1) as u32) as usize };
            tab.tf_decode(&mut out[done..], &l1, &nib, &esc, &mut pos, piece as u32);
            done += piece;
        }
        assert_eq!(&out[..count], &tf[..count], "tf_decode mismatch on {}", tab.name);
        assert_eq!((pos.rank, pos.nib, pos.esc), (pe.rank, pe.nib, pe.esc));
    }
    ncalls.fetch_add(tabs.len() as i64, Ordering::Relaxed);
    nlanes.fetch_add((tabs.len() * count) as i64, Ordering::Relaxed);
}

fn check_misc(r: &mut Rng, tabs: &[Tab], ncalls: &AtomicI64, nlanes: &AtomicI64) {
    let nwords = 1 + r.below(16) as usize;
    let n = r.below(300) as usize;
    let off = r.below(4) as usize;
    let bit0 = r.below(130);
    let mut base = [0u64; 16];
    let mut emask = [0u64; 16];
    let mut pop = 0usize;
    for slot in &mut base[..nwords] {
        *slot = if r.below(4) != 0 { r.next() & r.next() } else { r.next() };
        pop += slot.count_ones() as usize;
    }
    for slot in &mut emask[..nwords] {
        *slot = if r.below(3) != 0 { r.next() } else { !0u64 };
    }
    let rb_len = (bit0 as usize + pop).div_ceil(64) + 1;
    let mut rb: Vec<u64> = (0..rb_len).map(|_| r.next()).collect();
    if let Some(last) = rb.last_mut() {
        *last = 0;
    }
    let (mut outr, mut outs) = ([0u64; 16], [0u64; 16]);
    let pop_r = tabs[0].expand(&mut outr, &emask, &base, &rb, bit0, nwords);
    assert_eq!(pop_r as u32, outr[..nwords].iter().map(|w| w.count_ones()).sum::<u32>());
    let mut pos = bit0 as usize;
    for i in 0..nwords {
        let mut j = 0usize;
        for b in 0..64 {
            if (base[i] >> b) & 1 != 0 {
                let want = ((rb[(pos + j) / 64] >> ((pos + j) % 64)) & 1) & ((emask[i] >> b) & 1);
                assert_eq!((outr[i] >> b) & 1, want);
                j += 1;
            } else {
                assert_eq!((outr[i] >> b) & 1, 0);
            }
        }
        pos += base[i].count_ones() as usize;
    }
    for tab in &tabs[1..] {
        assert_eq!(tab.expand(&mut outs, &emask, &base, &rb, bit0, nwords), pop_r);
        assert_eq!(outs[..nwords], outr[..nwords], "expand mismatch on {}", tab.name);
    }

    let w = (r.unit() * 100.0) as f32;
    let d = r.unit();
    let mut bounds = [0u8; 304];
    let mut ub0 = [0f32; 304];
    for i in 0..n + off {
        bounds[i] = if r.below(4) != 0 { r.next() as u8 } else { [0u8, 1, 255][r.below(3) as usize] };
        ub0[i] = (d * 1e6 * r.unit()) as f32;
    }
    let mut ubr = ub0;
    tabs[0].ub_accum(&mut ubr[off..], &bounds[off..], w, n);
    for tab in &tabs[1..] {
        let mut ubs = ub0;
        tab.ub_accum(&mut ubs[off..], &bounds[off..], w, n);
        assert!(f32_bits_eq(&ubs, &ubr), "ub_accum mismatch on {}", tab.name);
    }
    ncalls.fetch_add((3 * tabs.len()) as i64, Ordering::Relaxed);
    nlanes.fetch_add((tabs.len() * (64 * nwords + 256 + n)) as i64, Ordering::Relaxed);
}

fn check_bound(r: &mut Rng, scalar: Tab, n: u32, same: bool, nlanes: &AtomicI64) {
    let bm_ref = rand_bm25(r);
    let dl = rand_dl(r);
    let row = vec![dl; SIFT_KERN_SLOTS];
    let rows = [row.as_ptr()];
    let mut mask = [0u64; SIFT_OFFMASK_WORDS];
    mask[0] = 1;
    let scale = [1.0f64, 1.0, 0.5, 1.0001, 3.0][r.below(5) as usize];
    let mut bm_now = SiftBm25 { k1: 0.0, b: 0.0, avgdl: 0.0, c0: 0.0, c1: 0.0 };
    sift_kern_bm25_init(&mut bm_now, bm_ref.k1, bm_ref.b, (bm_ref.avgdl as f64 * scale) as f32);
    let mut kn = [0f32; SIFT_KERN_SLOTS];
    let mut sc = [0f32; SIFT_KERN_SLOTS];
    let mut ub = [0f32; 1];
    scalar.knorm(&mut kn, &rows, &mask, 1, &bm_now);
    let ndocs = 1.0 + r.below(1 << 30) as f64;
    let (mut tf, mut w) = (0u8, 0f32);
    for t in 0..n {
        if !same || t == 0 {
            tf = rand_tf(r, 50);
            let idf = sift_kern_idf(ndocs, 1.0 + r.below(ndocs as u32) as f64);
            w = sift_kern_term_weight((r.unit() * 10.0) as f32, idf, bm_ref.k1);
        }
        let b = [sift_kern_bound_u8(&bm_ref, u32::from(tf), u32::from(dl))];
        scalar.bm25_sel(&mut sc, &mask, &mask, 1, Some(&[tf]), &kn, w);
        scalar.ub_accum(&mut ub, &b, sift_kern_ub_weight(w, bm_now.avgdl as f64, bm_ref.avgdl as f64, n as i32), 1);
    }
    assert!(sc[0] <= ub[0], "bound below score: {} > {} (n {n} dl {dl})", sc[0], ub[0]);
    nlanes.fetch_add(i64::from(n), Ordering::Relaxed);
}

fn check_topk(r: &mut Rng) {
    let n = r.below(400) as usize;
    let k = 1 + r.below(40) as usize;
    let mut all: Vec<SiftHit> =
        (0..n).map(|i| SiftHit { score: r.below(20) as f32, key: u64::from(r.below(64)) * 65536 + i as u64 }).collect();
    let mut buf = vec![SiftHit { key: 0, score: 0.0 }; k];
    let mut tk = SiftTopK {
        hit: core::ptr::null_mut(),
        k: 0,
        n: 0,
        cap: 0,
        tie: core::ptr::null_mut(),
        ntie: 0,
        tiecap: 0,
        lazy: core::ptr::null_mut(),
        nlazy: 0,
        lazycap: 0,
        floor: 0.0,
    };
    sift_kern_topk_init(&mut tk, buf.as_mut_ptr(), k as i64, k as i64);
    for hit in &all {
        let theta = sift_kern_topk_theta(&tk);
        let admits = tk.n < tk.k || hit.score > buf[0].score || (hit.score == buf[0].score && hit.key < buf[0].key);
        if admits {
            assert!(hit.score > theta, "topk theta excludes an admitted hit");
            sift_kern_topk_push(&mut tk, hit.score, hit.key);
        }
    }
    all.sort_by(|a, b| b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key)));
    let keep = n.min(k);
    assert_eq!(sift_kern_topk_sort(&mut tk) as usize, keep);
    for i in 0..keep {
        assert_eq!((buf[i].key, buf[i].score.to_bits()), (all[i].key, all[i].score.to_bits()));
    }
}

fn env_f64(name: &str, default: f64) -> f64 {
    std::env::var(name).ok().and_then(|s| s.parse().ok()).unwrap_or(default)
}

fn env_usize(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|s| s.parse().ok()).filter(|&n| n > 0).unwrap_or(default)
}

#[test]
fn kernels_fuzz() {
    let millions = env_f64("SIFT_KERNELS_MILLIONS", 0.005);
    let grid_stride = env_usize("SIFT_GRID_STRIDE", 7);
    let nthreads = env_usize("KT_THREADS", 4);
    let iters = ((millions * 1e6) / nthreads as f64).max(1.0) as usize;

    let cpu = sift_simd::rebind_mode(sift_simd::SimdMode::Auto);
    sift_cpu.flags.store(cpu.flags, Ordering::Relaxed);
    sift_cpu.detected.store(cpu.detected as i32, Ordering::Relaxed);
    sift_cpu.active.store(cpu.active as i32, Ordering::Release);

    let mut tabs = vec![Tab { name: "scalar", k: &sift_kernels_scalar }];
    if cfg!(target_arch = "x86_64") {
        if !sift_kernels_for(SIFT_SIMD_AVX2).is_null() {
            tabs.push(Tab { name: "avx2", k: &sift_kernels_avx2 });
            tabs.push(Tab { name: "avx2-nopdep", k: &sift_kernels_avx2_nopdep });
        }
        if !sift_kernels_for(SIFT_SIMD_AVX512).is_null() {
            tabs.push(Tab { name: "avx512", k: &sift_kernels_avx512 });
        }
    } else if cfg!(target_arch = "aarch64") && !sift_kernels_for(SIFT_SIMD_NEON).is_null() {
        tabs.push(Tab { name: "neon", k: &sift_kernels_neon });
    }
    println!("levels: {}", tabs.iter().map(|t| t.name).collect::<Vec<_>>().join(" "));

    let ncalls = AtomicI64::new(0);
    let nlanes = AtomicI64::new(0);
    std::thread::scope(|sc| {
        for tid in 0..nthreads {
            let tabs = &tabs;
            let (ncalls, nlanes) = (&ncalls, &nlanes);
            sc.spawn(move || {
                let mut r = Rng::seed(tid as u64 + 1);
                for i in 0..iters {
                    check_mask_kernels(&mut r, tabs, ncalls, nlanes);
                    check_misc(&mut r, tabs, ncalls, nlanes);
                    let n1 = if r.below(4) != 0 { 1 + r.below(8) } else { 1 + r.below(BOUND_TERMS) };
                    let n2 = if r.below(4) != 0 { 1 + r.below(8) } else { 1 + r.below(BOUND_TERMS) };
                    check_bound(&mut r, tabs[0], n1, false, nlanes);
                    check_bound(&mut r, tabs[0], n2, false, nlanes);
                    if i % 64 == 0 {
                        let ns = 1 + r.below(BOUND_SAME);
                        check_bound(&mut r, tabs[0], ns, true, nlanes);
                    }
                    if i % 8 == 0 {
                        check_tf(&mut r, tabs, ncalls, nlanes);
                    }
                    if i % 16 == 0 {
                        check_topk(&mut r);
                    }
                }
            });
        }
    });
    println!("random   {:12} calls {:14} lanes", ncalls.load(Ordering::Relaxed), nlanes.load(Ordering::Relaxed));

    ncalls.store(0, Ordering::Relaxed);
    nlanes.store(0, Ordering::Relaxed);
    let grid_next = AtomicI32::new(0);
    let max_ulps = AtomicU64::new(0f64.to_bits());
    std::thread::scope(|sc| {
        for _ in 0..nthreads {
            let tabs = &tabs;
            let (ncalls, nlanes, grid_next, max_ulps) = (&ncalls, &nlanes, &grid_next, &max_ulps);
            sc.spawn(move || {
                const K1S: &[f32] = &[0.0, 1e-6, 0.5, 1.2, 2.0, 1000.0];
                const BS: &[f32] = &[0.0, 1e-6, 0.25, 0.75, 1.0];
                const AVGS: &[f32] = &[3.6e-15, 0.5, 1.0, 37.25, 1000.0, 65535.0, 1e9];
                let npages = 65_536 / SIFT_KERN_SLOTS;
                let mask = vec![!0u64; npages * SIFT_OFFMASK_WORDS];
                let dlv: Vec<u16> = (0..65_536u32).map(|i| i as u16).collect();
                let rows: Vec<*const u16> = (0..npages).map(|p| dlv[p * SIFT_KERN_SLOTS..].as_ptr()).collect();
                let (mut kn, mut rbuf, mut out) = (vec![0f32; 65_536], vec![0f32; 65_536], vec![0f32; 65_536]);
                let mut tf = vec![0u8; 65_536 + KERN_PAD];
                let mut worst = 0.0f64;
                loop {
                    let g = grid_next.fetch_add(1, Ordering::Relaxed) as usize * grid_stride;
                    if g >= K1S.len() * BS.len() * AVGS.len() {
                        break;
                    }
                    let mut bm = SiftBm25 { k1: 0.0, b: 0.0, avgdl: 0.0, c0: 0.0, c1: 0.0 };
                    sift_kern_bm25_init(&mut bm, K1S[g % 6], BS[(g / 6) % 5], AVGS[g / 30]);
                    tabs[0].knorm(&mut kn, &rows, &mask, npages, &bm);
                    for tab in &tabs[1..] {
                        tab.knorm(&mut out, &rows, &mask, npages, &bm);
                        assert!(f32_bits_eq(&out, &kn), "grid knorm mismatch on {}", tab.name);
                    }
                    let w = 7.3f32;
                    for tfv in 0..256u32 {
                        tf[..65_536].fill(tfv as u8);
                        rbuf.fill(0.0);
                        tabs[0].bm25_sel(&mut rbuf, &mask, &mask, npages, Some(&tf), &kn, w);
                        for tab in &tabs[1..] {
                            out.fill(0.0);
                            tab.bm25_sel(&mut out, &mask, &mask, npages, Some(&tf), &kn, w);
                            assert!(f32_bits_eq(&out, &rbuf), "grid bm25 mismatch on {} tf {tfv}", tab.name);
                        }
                        if tfv != 0 {
                            for (dl, &val) in rbuf.iter().enumerate() {
                                let k = bm.k1 as f64 * (1.0 - bm.b as f64 + bm.b as f64 * dl as f64 / bm.avgdl as f64);
                                let exact = w as f64 * (tfv as f64 / (tfv as f64 + k));
                                let ulps = (val as f64 - exact).abs() / (exact * f64::from_bits(0x3E70_0000_0000_0000));
                                assert!(val.is_finite() && ulps <= 7.0001, "grid error {ulps:.3} ulp");
                                worst = worst.max(ulps);
                            }
                        }
                        nlanes.fetch_add((65_536 * tabs.len()) as i64, Ordering::Relaxed);
                        ncalls.fetch_add(tabs.len() as i64, Ordering::Relaxed);
                    }
                }
                let mut cur = max_ulps.load(Ordering::Relaxed);
                while worst > f64::from_bits(cur) {
                    match max_ulps.compare_exchange_weak(cur, worst.to_bits(), Ordering::Relaxed, Ordering::Relaxed) {
                        Ok(_) => break,
                        Err(v) => cur = v,
                    }
                }
            });
        }
    });
    println!(
        "grid     {:12} calls {:14} lanes\nmax error vs double: {:.3} ulp (bound 7)\nOK",
        ncalls.load(Ordering::Relaxed),
        nlanes.load(Ordering::Relaxed),
        f64::from_bits(max_ulps.load(Ordering::Relaxed))
    );
}
