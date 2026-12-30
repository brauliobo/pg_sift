mod common;

use common::TestLz4Host;
use sift_f2_cube::sec_hdr_cache::{SEC_HDR_CACHE_CAP, SecHdrCache, SecHdrKey};
use sift_host::Host;
use std::collections::BTreeMap;
use std::hint::black_box;
use std::time::Instant;

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct SyntheticFooter {
    count: u32,
    recs_off: u64,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct SyntheticEmHdr {
    nentries: u32,
    nfences: u32,
    npart_ids: u32,
    fences_off: u64,
    entries_off: u64,
}

fn decode_footer_bytes(buf: &[u8; 16], sec_len: u64, rec_sz: u64) -> Option<SyntheticFooter> {
    let count = u32::from_le_bytes(buf[0..4].try_into().ok()?);
    let flags = u32::from_le_bytes(buf[4..8].try_into().ok()?);
    let pool = u64::from_le_bytes(buf[8..16].try_into().ok()?);
    let extra = if (flags & 1) != 0 {
        u64::from(count) * 4
    } else {
        0
    };
    let need = u64::from(count)
        .saturating_mul(rec_sz)
        .saturating_add(extra)
        .saturating_add(16);
    if need > sec_len || pool > sec_len {
        return None;
    }
    let recs_off = sec_len - 16 - extra - u64::from(count) * rec_sz;
    if recs_off >= pool {
        Some(SyntheticFooter { count, recs_off })
    } else {
        None
    }
}

fn encode_footer_bytes(count: u32, pool: u64) -> [u8; 16] {
    let mut out = [0u8; 16];
    out[0..4].copy_from_slice(&count.to_le_bytes());
    out[4..8].copy_from_slice(&0u32.to_le_bytes());
    out[8..16].copy_from_slice(&pool.to_le_bytes());
    out
}

#[test]
fn sec_hdr_cache_hit_rate_invalidation_and_bounds() {
    let mut cache: SecHdrCache<SyntheticFooter> = SecHdrCache::new();
    assert!(cache.is_empty());

    // 4 published scope objects x 2 sections (dayblocks + l2_year) = 8 hot sections.
    let mut sections = Vec::new();
    for obj_i in 0..4u64 {
        for kind in 0..2u64 {
            let rec_sz = if kind == 0 { 24u64 } else { 32u64 };
            let count = (obj_i as u32 + 1) * 128 + (kind as u32) * 17;
            let pool = 4096 + obj_i * 1024;
            let sec_len = pool + u64::from(count) * rec_sz + 16;
            let raw = encode_footer_bytes(count, pool);
            let key = SecHdrKey::new(
                0,
                0x1000_0000usize + (obj_i as usize) * 0x1000,
                8192 + kind * 65_536,
                sec_len,
                100 + obj_i,
                rec_sz,
            );
            sections.push((key, raw, sec_len, rec_sz));
        }
    }

    let mut rng = SplitMix64(0x1234_5678_9ABC_DEF0);
    let probes = 20_000usize;
    let mut miss_reads = 0usize;
    for _ in 0..probes {
        let idx = (rng.next_u64() as usize) % sections.len();
        let (key, raw, sec_len, rec_sz) = sections[idx];
        let expected = decode_footer_bytes(&raw, sec_len, rec_sz).unwrap();
        let got = cache
            .get_or_try_insert(key, || -> Result<Option<SyntheticFooter>, ()> {
                miss_reads += 1;
                Ok(decode_footer_bytes(&raw, sec_len, rec_sz))
            })
            .unwrap()
            .unwrap();
        assert_eq!(got, expected);
    }

    let hit_rate = (cache.hits() as f64) / ((cache.hits() + cache.misses()) as f64);
    assert!(
        hit_rate >= 0.99,
        "expected >=99% hit rate on 8 hot sections, got {:.4}",
        hit_rate
    );
    assert_eq!(miss_reads, cache.misses() as usize);
    assert!(cache.len() <= SEC_HDR_CACHE_CAP);

    // Every field of SecHdrKey must instantly invalidate a cached entry.
    let base_key = sections[0].0;
    assert!(cache.get(base_key).is_some());
    let mutated = [
        (
            "sec_p",
            SecHdrKey {
                sec_p: base_key.sec_p + 16,
                ..base_key
            },
        ),
        (
            "sec_arg",
            SecHdrKey {
                sec_arg: base_key.sec_arg + 16,
                ..base_key
            },
        ),
        (
            "sec_off",
            SecHdrKey {
                sec_off: base_key.sec_off + 8,
                ..base_key
            },
        ),
        (
            "sec_len",
            SecHdrKey {
                sec_len: base_key.sec_len + 16,
                ..base_key
            },
        ),
        (
            "meta_epoch",
            SecHdrKey {
                meta_epoch: base_key.meta_epoch + 1,
                ..base_key
            },
        ),
        (
            "tag",
            SecHdrKey {
                tag: base_key.tag + 8,
                ..base_key
            },
        ),
    ];
    for (field, mk) in mutated {
        assert!(
            cache.get(mk).is_none(),
            "mutating {field} must miss cache immediately"
        );
    }

    // Eviction stays strictly bounded at SEC_HDR_CACHE_CAP (32 slots).
    for i in 0..256u64 {
        let k = SecHdrKey::new(0, 0x2000_0000, i * 128, 4096 + i, i, 24);
        cache.insert(
            k,
            SyntheticFooter {
                count: i as u32,
                recs_off: i * 16,
            },
        );
    }
    assert!(cache.len() <= SEC_HDR_CACHE_CAP);
    cache.clear();
    assert!(cache.is_empty());
}

#[test]
fn sec_hdr_cache_bench_uncached_vs_cached() {
    let mut cache: SecHdrCache<SyntheticEmHdr> = SecHdrCache::new();
    let n_sections = 6usize;
    let mut backing = Vec::with_capacity(n_sections);
    for i in 0..n_sections {
        let mut raw = [0u8; 40];
        let nentries = 1024u32 + (i as u32) * 31;
        let nfences = nentries.div_ceil(64);
        let npart_ids = 8u32;
        let fences_off = 4096u64;
        let entries_off = 8192u64;
        raw[4..8].copy_from_slice(&nentries.to_le_bytes());
        raw[8..12].copy_from_slice(&nfences.to_le_bytes());
        raw[12..16].copy_from_slice(&npart_ids.to_le_bytes());
        raw[16..24].copy_from_slice(&fences_off.to_le_bytes());
        raw[24..32].copy_from_slice(&entries_off.to_le_bytes());
        let key = SecHdrKey::new(0, 0x4000_0000 + i * 0x200, 16_384, 65_536 + i as u64, 7, 1);
        backing.push((key, raw));
    }

    let parse_raw = |raw: &[u8; 40]| -> SyntheticEmHdr {
        // Simulate uncached bytes_read copy + header parse + validation.
        let mut tmp = [0u8; 40];
        tmp.copy_from_slice(black_box(raw));
        SyntheticEmHdr {
            nentries: u32::from_le_bytes(tmp[4..8].try_into().unwrap()),
            nfences: u32::from_le_bytes(tmp[8..12].try_into().unwrap()),
            npart_ids: u32::from_le_bytes(tmp[12..16].try_into().unwrap()),
            fences_off: u64::from_le_bytes(tmp[16..24].try_into().unwrap()),
            entries_off: u64::from_le_bytes(tmp[24..32].try_into().unwrap()),
        }
    };

    let probes = 50_000usize;
    let mut uncached_reads = 0usize;
    let t0 = Instant::now();
    let mut acc0 = 0u64;
    for i in 0..probes {
        let (_, raw) = &backing[i % n_sections];
        uncached_reads += 1;
        let h = parse_raw(raw);
        acc0 = acc0.wrapping_add(u64::from(h.nentries));
    }
    let dt_uncached = t0.elapsed();

    let mut cached_reads = 0usize;
    let t1 = Instant::now();
    let mut acc1 = 0u64;
    for i in 0..probes {
        let (key, raw) = &backing[i % n_sections];
        let h = cache
            .get_or_try_insert(*key, || -> Result<Option<SyntheticEmHdr>, ()> {
                cached_reads += 1;
                Ok(Some(parse_raw(raw)))
            })
            .unwrap()
            .unwrap();
        acc1 = acc1.wrapping_add(u64::from(h.nentries));
    }
    let dt_cached = t1.elapsed();

    assert_eq!(acc0, acc1);
    assert_eq!(uncached_reads, probes);
    assert_eq!(cached_reads, n_sections);
    eprintln!(
        "[bench sec_hdr_cache] probes={} uncached_reads={} ({:?}) cached_reads={} ({:?}) hit_rate={:.4}%",
        probes,
        uncached_reads,
        dt_uncached,
        cached_reads,
        dt_cached,
        100.0 * (cache.hits() as f64) / (probes as f64),
    );
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SyntheticCube {
    row_count: u64,
    sum_m1: i64,
    sum_m2: i64,
    min_m1: i64,
    max_m1: i64,
    dim1_bins: [u64; 16],
}

impl SyntheticCube {
    fn new() -> Self {
        Self {
            row_count: 0,
            sum_m1: 0,
            sum_m2: 0,
            min_m1: i64::MAX,
            max_m1: i64::MIN,
            dim1_bins: [0; 16],
        }
    }

    fn add_row(&mut self, m1: i64, m2: i64, dim1: usize) {
        self.row_count += 1;
        self.sum_m1 = self.sum_m1.wrapping_add(m1);
        self.sum_m2 = self.sum_m2.wrapping_add(m2);
        if m1 < self.min_m1 {
            self.min_m1 = m1;
        }
        if m1 > self.max_m1 {
            self.max_m1 = m1;
        }
        self.dim1_bins[dim1 & 15] += 1;
    }

    fn merge(&mut self, other: &Self) {
        if other.row_count == 0 {
            return;
        }
        self.row_count += other.row_count;
        self.sum_m1 = self.sum_m1.wrapping_add(other.sum_m1);
        self.sum_m2 = self.sum_m2.wrapping_add(other.sum_m2);
        self.min_m1 = self.min_m1.min(other.min_m1);
        self.max_m1 = self.max_m1.max(other.max_m1);
        for (dst, src) in self.dim1_bins.iter_mut().zip(other.dim1_bins.iter()) {
            *dst += *src;
        }
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(40 + 16 * 8);
        out.extend_from_slice(&self.row_count.to_le_bytes());
        out.extend_from_slice(&self.sum_m1.to_le_bytes());
        out.extend_from_slice(&self.sum_m2.to_le_bytes());
        out.extend_from_slice(&self.min_m1.to_le_bytes());
        out.extend_from_slice(&self.max_m1.to_le_bytes());
        for &b in &self.dim1_bins {
            out.extend_from_slice(&b.to_le_bytes());
        }
        out
    }

    fn decode(raw: &[u8]) -> Self {
        let mut c = Self::new();
        c.row_count = u64::from_le_bytes(raw[0..8].try_into().unwrap());
        c.sum_m1 = i64::from_le_bytes(raw[8..16].try_into().unwrap());
        c.sum_m2 = i64::from_le_bytes(raw[16..24].try_into().unwrap());
        c.min_m1 = i64::from_le_bytes(raw[24..32].try_into().unwrap());
        c.max_m1 = i64::from_le_bytes(raw[32..40].try_into().unwrap());
        for i in 0..16 {
            let off = 40 + i * 8;
            c.dim1_bins[i] = u64::from_le_bytes(raw[off..off + 8].try_into().unwrap());
        }
        c
    }
}

struct EncodedL1Node {
    months: Vec<(i32, Vec<u8>, usize)>,
}

fn build_synthetic_l1_nodes(
    host: &TestLz4Host,
    n_nodes: usize,
    months_per_node: usize,
) -> Vec<EncodedL1Node> {
    let mut rng = SplitMix64(0xDEAD_BEEF_CAFE_0001);
    let mut nodes = Vec::with_capacity(n_nodes);
    for ni in 0..n_nodes {
        let mut months = Vec::with_capacity(months_per_node);
        for mi in 0..months_per_node {
            let mut acc = SyntheticCube::new();
            let month_id = 600 + ((ni + mi) % 12) as i32;
            for _ in 0..64 {
                let m1 = (rng.next_u64() % 1000) as i64;
                let m2 = (rng.next_u64() % 500) as i64;
                let dim1 = (rng.next_u64() % 16) as usize;
                acc.add_row(m1, m2, dim1);
            }
            let raw = acc.encode();
            let mut comp = vec![0u8; raw.len() + raw.len() / 255 + 16];
            let clen = host.lz4_compress(&raw, &mut comp).unwrap();
            comp.truncate(clen);
            months.push((month_id, comp, raw.len()));
        }
        nodes.push(EncodedL1Node { months });
    }
    nodes
}

fn decode_node_months(
    host: &TestLz4Host,
    node: &EncodedL1Node,
    decomp_count: &mut usize,
) -> Vec<(i32, SyntheticCube)> {
    let mut out = Vec::with_capacity(node.months.len());
    for (mid, comp, raw_len) in &node.months {
        let mut raw = vec![0u8; *raw_len];
        host.lz4_decompress(comp, &mut raw).unwrap();
        *decomp_count += 1;
        out.push((*mid, SyntheticCube::decode(&raw)));
    }
    out
}

fn merge_month_map(dst: &mut BTreeMap<i32, SyntheticCube>, src: &BTreeMap<i32, SyntheticCube>) {
    for (&mid, cube) in src {
        dst.entry(mid)
            .or_insert_with(SyntheticCube::new)
            .merge(cube);
    }
}

#[test]
fn l2_from_l1_fused_coalesce_parity_and_bench() {
    let host = TestLz4Host::default();
    let nodes = build_synthetic_l1_nodes(&host, 64, 8);
    let run_size = 8usize;

    // BEFORE (2-pass): Pass 1 decodes all nodes for L2; Pass 2 decodes all nodes again for coalescing.
    let mut decomp_2pass = 0usize;
    let t0 = Instant::now();
    let mut l2_before: BTreeMap<i32, SyntheticCube> = BTreeMap::new();
    for node in &nodes {
        for (mid, cube) in decode_node_months(&host, node, &mut decomp_2pass) {
            l2_before
                .entry(mid)
                .or_insert_with(SyntheticCube::new)
                .merge(&cube);
        }
    }
    let mut coal_before: Vec<BTreeMap<i32, SyntheticCube>> = Vec::new();
    for chunk in nodes.chunks(run_size) {
        let mut c_months: BTreeMap<i32, SyntheticCube> = BTreeMap::new();
        for node in chunk {
            for (mid, cube) in decode_node_months(&host, node, &mut decomp_2pass) {
                c_months
                    .entry(mid)
                    .or_insert_with(SyntheticCube::new)
                    .merge(&cube);
            }
        }
        coal_before.push(c_months);
    }
    let dt_2pass = t0.elapsed();

    // AFTER (1-pass fused): Single decode per node feeds coalesced run, then folds run months into L2.
    let mut decomp_1pass = 0usize;
    let t1 = Instant::now();
    let mut l2_after: BTreeMap<i32, SyntheticCube> = BTreeMap::new();
    let mut coal_after: Vec<BTreeMap<i32, SyntheticCube>> = Vec::new();
    for chunk in nodes.chunks(run_size) {
        let mut c_months: BTreeMap<i32, SyntheticCube> = BTreeMap::new();
        for node in chunk {
            for (mid, cube) in decode_node_months(&host, node, &mut decomp_1pass) {
                c_months
                    .entry(mid)
                    .or_insert_with(SyntheticCube::new)
                    .merge(&cube);
            }
        }
        merge_month_map(&mut l2_after, &c_months);
        coal_after.push(c_months);
    }
    let dt_1pass = t1.elapsed();

    assert_eq!(l2_before, l2_after);
    assert_eq!(coal_before, coal_after);
    assert_eq!(decomp_2pass, 2 * decomp_1pass);
    eprintln!(
        "[bench l2_from_l1_fuse] 2-pass decomp={} ({:?}) 1-pass decomp={} ({:?}) speedup={:.2}x",
        decomp_2pass,
        dt_2pass,
        decomp_1pass,
        dt_1pass,
        dt_2pass.as_secs_f64() / dt_1pass.as_secs_f64().max(1e-9),
    );
}
