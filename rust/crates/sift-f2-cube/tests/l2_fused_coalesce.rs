mod common;

use common::TestLz4Host;
use sift_host::Host;
use std::collections::BTreeMap;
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
        Self { row_count: 0, sum_m1: 0, sum_m2: 0, min_m1: i64::MAX, max_m1: i64::MIN, dim1_bins: [0; 16] }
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

fn build_synthetic_l1_nodes(host: &TestLz4Host, n_nodes: usize, months_per_node: usize) -> Vec<EncodedL1Node> {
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

fn decode_node_months(host: &TestLz4Host, node: &EncodedL1Node, decomp_count: &mut usize) -> Vec<(i32, SyntheticCube)> {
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
        dst.entry(mid).or_insert_with(SyntheticCube::new).merge(cube);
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
            l2_before.entry(mid).or_insert_with(SyntheticCube::new).merge(&cube);
        }
    }
    let mut coal_before: Vec<BTreeMap<i32, SyntheticCube>> = Vec::new();
    for chunk in nodes.chunks(run_size) {
        let mut c_months: BTreeMap<i32, SyntheticCube> = BTreeMap::new();
        for node in chunk {
            for (mid, cube) in decode_node_months(&host, node, &mut decomp_2pass) {
                c_months.entry(mid).or_insert_with(SyntheticCube::new).merge(&cube);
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
                c_months.entry(mid).or_insert_with(SyntheticCube::new).merge(&cube);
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
