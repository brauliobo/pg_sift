use sift_ht::hash1;
use sift_ht::sip::{
    SIP_FLAG_EMPTY, SIP_FLAG_HAS_BLOOM, SIP_FLAG_HAS_EXACT, SIP_FLAG_HAS_RANGE, SIP_FLAG_READY,
    SipAdaptFinishGranuleArgs, SipAdaptUpdateBatchArgs, SipProbeGranuleEvalArgs, exact_keys_insert, sbbf_insert_words,
    sbbf_measure_fpr, sip_adapt_finish_granule, sip_adapt_update_batch, sip_blocks_for, sip_budget_for_kb,
    sip_finalize_flags, sip_mask_and_valid, sip_mask_popcount, sip_probe_granule_eval, sip_probe_ints_mask,
};

const VEC_LEN: usize = 2048;
const VEC_WORDS: usize = 32;
const SBBF_BLOCK_BYTES: usize = 32;
const SIP_EXACT_MAX: usize = 64;
const SIP_MAX_FPR: f64 = 0.30;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

struct SipModel {
    flags: u32,
    min_key: i64,
    max_key: i64,
    exact_open: bool,
    exact_keys: [i64; SIP_EXACT_MAX],
    n_exact: u16,
    n_blocks: u32,
    blocks: Vec<u32>,
    n_inserted: u64,
}

impl SipModel {
    fn new(est_ndv: u64, max_bytes: u64) -> Self {
        let n_blocks = sip_blocks_for(est_ndv, max_bytes);
        Self {
            flags: 0,
            min_key: i64::MAX,
            max_key: i64::MIN,
            exact_open: true,
            exact_keys: [0; SIP_EXACT_MAX],
            n_exact: 0,
            n_blocks,
            blocks: vec![0u32; n_blocks as usize * 8],
            n_inserted: 0,
        }
    }

    fn insert(&mut self, key: i64) {
        self.n_inserted += 1;
        self.min_key = self.min_key.min(key);
        self.max_key = self.max_key.max(key);
        if self.exact_open && !exact_keys_insert(&mut self.exact_keys, &mut self.n_exact, key) {
            self.exact_open = false;
        }
        sbbf_insert_words(&mut self.blocks, self.n_blocks, hash1(key as u64));
    }

    fn merge(&mut self, other: &Self) {
        assert_eq!(self.n_blocks, other.n_blocks);
        for (d, s) in self.blocks.iter_mut().zip(&other.blocks) {
            *d |= *s;
        }
        self.n_inserted += other.n_inserted;
        self.min_key = self.min_key.min(other.min_key);
        self.max_key = self.max_key.max(other.max_key);
        self.exact_open = false;
    }

    fn fpr(&self) -> f64 {
        sbbf_measure_fpr(&self.blocks, self.n_blocks)
    }

    fn finalize(&mut self) {
        self.flags = sip_finalize_flags(self.n_inserted, false, self.exact_open, self.fpr());
    }

    fn probe_granule(&self, zmin: i64, zmax: i64) -> bool {
        sip_probe_granule_eval(SipProbeGranuleEvalArgs {
            flags: self.flags,
            hash_only: false,
            min_key: self.min_key,
            max_key: self.max_key,
            exact_keys: &self.exact_keys[..usize::from(self.n_exact)],
            blocks: &self.blocks,
            n_blocks: self.n_blocks,
            zmin,
            zmax,
        })
        .unwrap_or(true)
    }

    fn probe_ints(&self, vals: &[i64], valid: &[u64; VEC_WORDS], mask: &mut [u64; VEC_WORDS]) -> u16 {
        let words = vals.len().div_ceil(64);
        if (self.flags & SIP_FLAG_READY) == 0 {
            return sip_mask_popcount(&mask[..words]);
        }
        if (self.flags & SIP_FLAG_EMPTY) != 0 {
            mask[..words].fill(0);
            return 0;
        }
        let alive = sip_mask_and_valid(&mut mask[..words], &valid[..words]);
        if alive == 0 {
            return 0;
        }
        sip_probe_ints_mask(
            self.flags,
            self.min_key,
            self.max_key,
            &self.exact_keys[..usize::from(self.n_exact)],
            &self.blocks,
            self.n_blocks,
            &mut mask[..words],
            vals.len(),
            |r| vals[r],
        )
    }
}

fn has_key_in(keys: &[i64], lo: i64, hi: i64) -> bool {
    let pos = keys.partition_point(|&k| k < lo);
    pos < keys.len() && keys[pos] <= hi
}

fn bit_is_set(m: &[u64; VEC_WORDS], i: usize) -> bool {
    ((m[i >> 6] >> (i & 63)) & 1) != 0
}

fn run_sip_case(rng: &mut Rng) {
    let ndvs = [0usize, 1, 3, 64, 65, 300, 5000, 60000];
    let ndv = ndvs[(rng.next() as usize) % ndvs.len()];
    let is_i32 = (rng.next() & 1) == 0;
    let base = if is_i32 { (rng.next() % 1000) as i64 - 500 } else { (rng.next() % 1_000_000) as i64 - 500_000 };
    let span = if (rng.next() & 1) == 0 { ndv.max(1) as i64 } else { ndv.max(1) as i64 * 997 };
    let est = if (rng.next() % 4) != 0 { ndv as u64 } else { (ndv / 8) as u64 };
    let cap = if (rng.next() % 5) != 0 {
        sip_budget_for_kb(4096)
    } else if (rng.next() & 1) != 0 {
        1024
    } else {
        4096
    };

    let mut sip = SipModel::new(est, cap);
    let mut parts =
        [SipModel::new(est, cap), SipModel::new(est, cap), SipModel::new(est, cap), SipModel::new(est, cap)];
    let mut keys = Vec::with_capacity(ndv);
    for i in 0..ndv {
        let k = base + (rng.next() % (span as u64)) as i64;
        keys.push(k);
        sip.insert(k);
        parts[i % 4].insert(k);
    }
    let mut uniq = keys.clone();
    uniq.sort_unstable();
    uniq.dedup();

    // Unfinalized filter passes everything.
    let valid_all = [u64::MAX; VEC_WORDS];
    let mut mask_all = [u64::MAX; VEC_WORDS];
    let probe64: Vec<i64> = (0..64).collect();
    assert_eq!(sip.probe_ints(&probe64, &valid_all, &mut mask_all), 64);
    assert!(sip.probe_granule(0, 10));

    sip.finalize();
    for p in &mut parts {
        p.finalize();
    }
    assert_ne!(sip.flags & SIP_FLAG_READY, 0);
    assert_eq!((sip.flags & SIP_FLAG_EMPTY) != 0, ndv == 0);
    if ndv > 0 {
        assert_eq!((sip.flags & SIP_FLAG_HAS_EXACT) != 0, uniq.len() <= SIP_EXACT_MAX);
        assert_ne!(sip.flags & SIP_FLAG_HAS_RANGE, 0);
        assert_eq!((sip.min_key, sip.max_key), (uniq[0], uniq[uniq.len() - 1]));
    }
    if (sip.flags & SIP_FLAG_HAS_BLOOM) != 0 {
        assert!(sip.fpr() <= SIP_MAX_FPR);
    }

    // Merging 4 shards matches the single-builder bloom bits, count, and range.
    let mut merged = SipModel::new(est, cap);
    for p in &parts {
        merged.merge(p);
    }
    merged.finalize();
    assert_eq!(merged.blocks, sip.blocks);
    assert_eq!((merged.n_inserted, merged.min_key, merged.max_key), (sip.n_inserted, sip.min_key, sip.max_key));
    assert_eq!(merged.flags & SIP_FLAG_HAS_EXACT, 0);

    // Zone pruning never drops a present key, and exact filters prune every absent zone.
    for _ in 0..400 {
        let lo = base + (rng.next() % (span as u64 + 40)) as i64 - 20;
        let width = if (rng.next() % 3) != 0 { rng.next() % 8 } else { rng.next() % (span as u64 + 1) };
        let hi = lo + width as i64;
        let present = has_key_in(&uniq, lo, hi);
        let pass = sip.probe_granule(lo, hi);
        assert!(!(present && !pass));
        assert!(!((sip.flags & SIP_FLAG_EMPTY) != 0 && pass));
        if (sip.flags & SIP_FLAG_HAS_EXACT) != 0 {
            assert_eq!(present, pass);
        }
    }

    // Row probing preserves present keys and drops NULLs and inactive lanes.
    let n = 1 + (rng.next() as usize) % VEC_LEN;
    let mut vals = vec![0i64; n];
    let mut valid = [0u64; VEC_WORDS];
    let mut mask = [0u64; VEC_WORDS];
    for (i, slot) in vals.iter_mut().enumerate() {
        let hit = !uniq.is_empty() && (rng.next() & 1) != 0;
        let raw = if hit {
            uniq[(rng.next() as usize) % uniq.len()]
        } else {
            base + (rng.next() % (span as u64 * 3 + 7)) as i64 - span
        };
        *slot = if is_i32 { i64::from(raw as i32) } else { raw };
        if (rng.next() % 8) != 0 {
            valid[i >> 6] |= 1u64 << (i & 63);
        }
        if (rng.next() % 8) != 0 {
            mask[i >> 6] |= 1u64 << (i & 63);
        }
    }
    let before = mask;
    let left = sip.probe_ints(&vals, &valid, &mut mask);
    let pop: usize = (0..n).filter(|&i| bit_is_set(&mask, i)).count();
    assert_eq!(usize::from(left), pop);
    let (mut absent, mut fp) = (0usize, 0usize);
    for (i, &val) in vals.iter().enumerate() {
        let was = bit_is_set(&before, i);
        let is_val = bit_is_set(&valid, i);
        let now = bit_is_set(&mask, i);
        let key_in = has_key_in(&uniq, val, val);
        assert!(!(now && !was));
        assert!(!(now && !is_val));
        assert!(!(was && is_val && key_in && !now));
        if was && is_val && !key_in {
            absent += 1;
            fp += usize::from(now);
        }
    }
    assert!(!((sip.flags & SIP_FLAG_EMPTY) != 0 && left != 0));
    assert!(!((sip.flags & SIP_FLAG_HAS_EXACT) != 0 && fp != 0));
    if (sip.flags & SIP_FLAG_HAS_BLOOM) != 0 {
        assert!((fp as f64) <= (absent as f64) * (sip.fpr() * 2.0 + 0.05) + 8.0);
    }
}

#[test]
fn sip_randomized_properties_and_segment_sizing() {
    for seed in 1..=8u64 {
        let mut rng = Rng(seed);
        for _ in 0..8 {
            run_sip_case(&mut rng);
        }
    }

    for &dim in &[0usize, 1, 10, 64, 65, 1000, 4000] {
        const KEYS: usize = 5000;
        let mut member = [false; KEYS];
        let mut filter = SipModel::new((dim + usize::from(dim == 65)) as u64, sip_budget_for_kb(4096));
        for i in 1..=dim {
            let key = (i * 13) % KEYS;
            member[key] = true;
            filter.insert(key as i64);
        }
        filter.finalize();
        let (mut passed, mut absent, mut fp) = (0usize, 0usize, 0usize);
        for from in (0..KEYS).step_by(VEC_LEN) {
            let len = VEC_LEN.min(KEYS - from);
            let mut vals = vec![0i64; len];
            let mut valid = [0u64; VEC_WORDS];
            let mut mask = [0u64; VEC_WORDS];
            for (i, slot) in vals.iter_mut().enumerate() {
                let row = from + i + 1;
                *slot = ((row * 7919) % KEYS) as i64;
                if !row.is_multiple_of(17) {
                    valid[i >> 6] |= 1u64 << (i & 63);
                }
                mask[i >> 6] |= 1u64 << (i & 63);
            }
            passed += usize::from(filter.probe_ints(&vals, &valid, &mut mask));
            for (i, &v) in vals.iter().enumerate() {
                let pass = bit_is_set(&mask, i);
                let is_val = bit_is_set(&valid, i);
                let matched = member[v as usize];
                assert!(!pass || is_val);
                assert!(!is_val || !matched || pass);
                if is_val && !matched {
                    absent += 1;
                    fp += usize::from(pass);
                }
            }
        }
        assert!(passed < KEYS);
        if dim <= 64 {
            assert_eq!(fp, 0);
        } else {
            assert!(20 * fp < absent);
        }
    }

    for &mem_a in &[64u64, 1024, 65_536, 1_048_576] {
        for &ndv in &[1u64, 1000, 1_000_000, 100_000_000] {
            let built = sip_blocks_for(ndv, sip_budget_for_kb(mem_a));
            let again = sip_blocks_for(ndv, u64::from(built) * SBBF_BLOCK_BYTES as u64);
            assert_eq!(again, built);
        }
    }
}

fn check_sip_adapt(
    granules: usize,
    head: usize,
    head_match: u64,
    tail_match: u64,
) -> (u64, u64, u64, u32, u32, i64, bool, bool) {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    const MEMBERS: i64 = 10_000;
    const GRANULE_BATCHES: usize = 4;
    let mut sip = SipModel::new(MEMBERS as u64, sip_budget_for_kb(4096));
    for k in 0..MEMBERS {
        sip.insert(k);
    }
    sip.finalize();

    let (mut ewma, mut batches, mut skipped, mut disables, mut reenables) = (0.0f64, 0u32, 0u32, 0u32, 0u32);
    let (mut reprobe_in, mut reprobe_out) = (0u32, 0u32);
    let (mut vec_disabled, mut reprobing) = (false, false);
    let (mut probed, mut after_in, mut after_rej, mut missed) = (0u64, 0u64, 0u64, 0u64);
    let mut reenables_seen = 0u32;

    for g in 0..granules {
        let hit_pct = if g < head { head_match } else { tail_match };
        for _ in 0..GRANULE_BATCHES {
            let mut vals = vec![0i64; VEC_LEN];
            let mut is_member = [false; VEC_LEN];
            for i in 0..VEC_LEN {
                is_member[i] = (rng.next() % 100) < hit_pct;
                vals[i] = if is_member[i] {
                    (rng.next() % MEMBERS as u64) as i64
                } else {
                    MEMBERS + 1 + (rng.next() % 1_000_000) as i64
                };
            }
            let valid = [u64::MAX; VEC_WORDS];
            let mut mask = [u64::MAX; VEC_WORDS];
            if !(vec_disabled && !reprobing) {
                let left = sip.probe_ints(&vals, &valid, &mut mask);
                probed += VEC_LEN as u64;
                sip_adapt_update_batch(SipAdaptUpdateBatchArgs {
                    rows_in: VEC_LEN as u16,
                    left,
                    ewma_hit_rate: &mut ewma,
                    batches_probed: &mut batches,
                    reprobing,
                    reprobe_in: &mut reprobe_in,
                    reprobe_out: &mut reprobe_out,
                    vec_disabled: &mut vec_disabled,
                    granules_skipped_probe: &mut skipped,
                    auto_disables: &mut disables,
                    warmup_batches: 8,
                    disable_hit_rate: 0.70,
                });
            }
            for (i, &mem) in is_member.iter().enumerate() {
                let kept = bit_is_set(&mask, i);
                if mem && !kept {
                    missed += 1;
                }
                if reenables_seen > 0 && g >= head && !mem {
                    after_in += 1;
                    if !kept {
                        after_rej += 1;
                    }
                }
            }
        }
        sip_adapt_finish_granule(SipAdaptFinishGranuleArgs {
            reprobing: &mut reprobing,
            reprobe_in: &mut reprobe_in,
            reprobe_out: &mut reprobe_out,
            vec_disabled: &mut vec_disabled,
            ewma_hit_rate: &mut ewma,
            auto_reenables: &mut reenables,
            granules_skipped_probe: &mut skipped,
            reenable_hit_rate: 0.55,
            reprobe_granules: 64,
        });
        reenables_seen = reenables;
    }
    let prunes = !sip.probe_granule(MEMBERS + 10, MEMBERS + 20) && sip.probe_granule(5, 10);
    let rej_pct = if after_in > 0 { (after_rej * 100 / after_in) as i64 } else { -1 };
    let total = (granules * GRANULE_BATCHES * VEC_LEN) as u64;
    (probed, total, missed, disables, reenables, rej_pct, vec_disabled, prunes)
}

#[test]
fn sip_adaptive_probing_disables_and_reenables_on_drift() {
    let (probed, total, missed, disables, reenables, _, disabled, prunes) = check_sip_adapt(100, 100, 90, 90);
    assert!(probed <= 32_768 && probed * 100 / total == 3);
    assert_eq!((disables, reenables, disabled, prunes, missed), (1, 0, true, true, 0));

    let (probed, total, missed, disables, _, _, disabled, _) = check_sip_adapt(100, 100, 5, 5);
    assert_eq!((probed, disables, disabled, missed), (total, 0, false, 0));

    let (_, _, missed, disables, reenables, rej_pct, disabled, _) = check_sip_adapt(216, 16, 95, 2);
    assert!(disables == 1 && reenables >= 1 && !disabled && rej_pct >= 85 && missed == 0);

    let (probed, total, _, disables, reenables, _, disabled, _) = check_sip_adapt(300, 300, 80, 80);
    assert!(disables == 1 && reenables == 0 && disabled && probed * 100 / total < 10);
}
