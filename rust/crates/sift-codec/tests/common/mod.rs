#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use core::sync::atomic::{AtomicUsize, Ordering};
use sift_abi::hash::fmix64;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_alloc::{BudgetClass, MemPressure};
use sift_codec::kernels::bit_words;
use sift_codec::{
    CC_HDRLEN, CC_MAGIC, CC_NHDR, CC_TRAILER, CC_VERSION, CcChunk, CcKind, CcOrder, f8_from_key,
};
use sift_host::{Host, MemHost, RelHandle, SiftError, TrackerHandle};

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        fmix64(self.0)
    }

    pub fn below(&mut self, n: u32) -> u32 {
        (((self.next() >> 32) * u64::from(n)) >> 32) as u32
    }

    pub fn unit(&mut self) -> f64 {
        ((self.next() >> 11) as f64) * (1.0 / ((1u64 << 53) as f64))
    }

    pub fn bits(&mut self, b: u32) -> i64 {
        if b >= 64 {
            self.next() as i64
        } else {
            (self.next() >> (64 - b)) as i64
        }
    }
}

/// Deterministic host double implementing a lossless RLE+literal codec for LZ4
/// and Zstd so integration tests exercise `WRAP`, `DELTA_BYTE`, `BSS`,
/// compressed `0xC6` string lists, and compressed `FLOAT_BSS`.
#[derive(Debug)]
pub struct MockCompressHost {
    inner: MemHost,
    lz4_ok: bool,
    zstd_ok: bool,
    compress_calls: AtomicUsize,
}

impl MockCompressHost {
    pub fn new(lz4_ok: bool, zstd_ok: bool) -> Self {
        Self {
            inner: MemHost::new(),
            lz4_ok,
            zstd_ok,
            compress_calls: AtomicUsize::new(0),
        }
    }

    pub fn compress_calls(&self) -> usize {
        self.compress_calls.load(Ordering::Relaxed)
    }

    pub fn reset_compress_calls(&self) {
        self.compress_calls.store(0, Ordering::Relaxed);
    }
}

fn rle_compress_bytes(src: &[u8], dst: &mut [u8], magic: u8) -> Result<usize, SiftError> {
    let mut out = Vec::with_capacity(src.len() + 4);
    out.push(magic);
    let mut i = 0usize;
    while i < src.len() {
        let mut run = 1usize;
        while i + run < src.len() && src[i + run] == src[i] && run < 130 {
            run += 1;
        }
        if run >= 3 {
            out.push(0x80 | ((run - 3) as u8));
            out.push(src[i]);
            i += run;
        } else {
            let lit_start = i;
            let mut lit_len = 0usize;
            while i < src.len() && lit_len < 128 {
                let mut r = 1usize;
                while i + r < src.len() && src[i + r] == src[i] && r < 3 {
                    r += 1;
                }
                if r >= 3 {
                    break;
                }
                i += 1;
                lit_len += 1;
            }
            out.push((lit_len - 1) as u8);
            out.extend_from_slice(&src[lit_start..lit_start + lit_len]);
        }
    }
    if out.len() > dst.len() {
        return Err(SiftError::InvalidParam {
            msg: "dst too small".to_owned(),
        });
    }
    dst[..out.len()].copy_from_slice(&out);
    Ok(out.len())
}

fn rle_decompress_bytes(src: &[u8], dst: &mut [u8], magic: u8) -> Result<(), SiftError> {
    if src.is_empty() || src[0] != magic {
        return Err(SiftError::CorruptData {
            msg: "bad mock stream magic".to_owned(),
            detail: String::new(),
        });
    }
    let mut si = 1usize;
    let mut di = 0usize;
    while si < src.len() {
        let tag = src[si];
        si += 1;
        if (tag & 0x80) != 0 {
            let run = usize::from(tag & 0x7F) + 3;
            if si >= src.len() || di + run > dst.len() {
                return Err(SiftError::CorruptData {
                    msg: "truncated mock run".to_owned(),
                    detail: String::new(),
                });
            }
            let val = src[si];
            si += 1;
            dst[di..di + run].fill(val);
            di += run;
        } else {
            let lit = usize::from(tag) + 1;
            if si + lit > src.len() || di + lit > dst.len() {
                return Err(SiftError::CorruptData {
                    msg: "truncated mock literal".to_owned(),
                    detail: String::new(),
                });
            }
            dst[di..di + lit].copy_from_slice(&src[si..si + lit]);
            si += lit;
            di += lit;
        }
    }
    if di != dst.len() {
        return Err(SiftError::CorruptData {
            msg: "mock decompressed size mismatch".to_owned(),
            detail: String::new(),
        });
    }
    Ok(())
}

impl Host for MockCompressHost {
    fn interrupt_pending(&self) -> bool {
        self.inner.interrupt_pending()
    }
    fn check_interrupts_slow(&self) -> Result<(), SiftError> {
        self.inner.check_interrupts_slow()
    }
    fn mem_pressure(&self, tracker: Option<TrackerHandle>, exact: bool) -> MemPressure {
        self.inner.mem_pressure(tracker, exact)
    }
    fn mem_budget_bytes(&self, class: BudgetClass, npart: i32, nops: i32) -> usize {
        self.inner.mem_budget_bytes(class, npart, nops)
    }
    fn pin_heap(&self) {
        self.inner.pin_heap();
    }
    fn read_page(
        &self,
        rel: RelHandle,
        blkno: u32,
        dst: &mut [u8; SIFT_RS_BLCKSZ],
    ) -> Result<(), SiftError> {
        self.inner.read_page(rel, blkno, dst)
    }
    fn hash_bytes_ext(&self, data: &[u8], seed: u64) -> u64 {
        self.inner.hash_bytes_ext(data, seed)
    }
    fn hash_u32_ext(&self, k: u32, seed: u64) -> u64 {
        self.inner.hash_u32_ext(k, seed)
    }
    fn lz4_compress(&self, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
        self.compress_calls.fetch_add(1, Ordering::Relaxed);
        if !self.lz4_ok {
            return Err(SiftError::unsupported("no lz4", "enable lz4"));
        }
        rle_compress_bytes(src, dst, 0x4C)
    }
    fn lz4_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        if !self.lz4_ok {
            return Err(SiftError::unsupported("no lz4", "enable lz4"));
        }
        rle_decompress_bytes(src, dst, 0x4C)
    }
    fn zstd_compress(&self, src: &[u8], _level: i32, dst: &mut [u8]) -> Result<usize, SiftError> {
        self.compress_calls.fetch_add(1, Ordering::Relaxed);
        if !self.zstd_ok {
            return Err(SiftError::unsupported("no zstd", "enable zstd"));
        }
        rle_compress_bytes(src, dst, 0x5A)
    }
    fn zstd_decompress(&self, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
        if !self.zstd_ok {
            return Err(SiftError::unsupported("no zstd", "enable zstd"));
        }
        rle_decompress_bytes(src, dst, 0x5A)
    }
    fn log(&self, level: u8, msg: &str) {
        self.inner.log(level, msg);
    }
}

pub fn assert_chunk_parity<H: Host>(
    blob: &[u8],
    kind: CcKind,
    expected: &[i64],
    host: &H,
    rng: &mut Rng,
) {
    let n = expected.len();
    assert!(blob.len() >= CC_HDRLEN + CC_NHDR + CC_TRAILER);
    assert_eq!(blob.len() % 8, 0);
    assert_eq!(blob[0], CC_MAGIC);
    assert_eq!(blob[1], CC_VERSION);
    assert_eq!(blob[2], kind as u8);

    let cc = CcChunk::open_rows(blob, true, n as u32, host).unwrap();
    assert_eq!(cc.kind(), kind);
    assert_eq!(cc.nrows(), n as u32);

    let mut got = vec![0i64; n];
    cc.decode(&mut got).unwrap();
    assert_eq!(got, expected, "full decode mismatch (tag={:?})", cc.tag());

    for &w in &[0u32, 1, 7, 31, 32, 33, 64, 1024, n as u32, n as u32 + 10] {
        let cnt = (w as usize).min(n);
        let mut head = vec![0i64; cnt];
        cc.decode_head(w, &mut head).unwrap();
        assert_eq!(head, expected[..cnt], "decode_head({w}) mismatch");
    }

    let mut got32 = vec![0u32; n];
    cc.decode_u32(&mut got32).unwrap();
    for i in 0..n {
        assert_eq!(got32[i], expected[i] as u32, "decode_u32[{i}] mismatch");
    }

    let mut off32 = vec![0u32; n];
    let fits = cc.decode_off32(&mut off32).unwrap();
    assert_eq!(fits, cc.is_off32());
    if fits && n > 0 {
        let bound = cc.off32_bound();
        let mn = cc.min();
        for i in 0..n {
            let exp_off = (expected[i] as u64).wrapping_sub(mn as u64) as u32;
            assert_eq!(off32[i], exp_off);
            assert!(off32[i] <= bound);
        }
    }

    if kind != CcKind::Int {
        let mut f8 = vec![0.0f64; n];
        cc.decode_f8(&mut f8).unwrap();
        for i in 0..n {
            assert_eq!(
                f8[i].to_bits(),
                f8_from_key(expected[i]).to_bits(),
                "decode_f8[{i}] bit mismatch"
            );
        }
    }

    if n > 0 {
        for &row in &[0usize, n / 2, n - 1] {
            assert_eq!(cc.get(row as u32).unwrap(), expected[row]);
        }
        assert!(cc.get(n as u32).is_err());

        for _ in 0..5 {
            let s = rng.below(n as u32) as usize;
            let len = (rng.below((n - s) as u32 + 1) as usize).min(200);
            let mut rbuf = vec![0i64; len];
            cc.decode_range(s as u32, &mut rbuf).unwrap();
            assert_eq!(rbuf, expected[s..s + len]);
        }

        let m = n.min(32);
        let mut idx = Vec::with_capacity(m);
        for _ in 0..m {
            idx.push(rng.below(n as u32));
        }
        let mut sbuf = vec![0i64; m];
        cc.decode_sel(&idx, &mut sbuf).unwrap();
        for (k, &r) in idx.iter().enumerate() {
            assert_eq!(sbuf[k], expected[r as usize]);
        }

        let run_len = n.min(40);
        let run_start = n - run_len;
        let run_idx: Vec<u32> = (run_start as u32..(run_start + run_len) as u32).collect();
        let mut rsel = vec![0i64; run_len];
        cc.decode_sel(&run_idx, &mut rsel).unwrap();
        assert_eq!(rsel, expected[run_start..run_start + run_len]);

        if n >= 64 {
            let mut mixed: Vec<u32> = (0..20).collect();
            mixed.push(35);
            mixed.extend(40..60);
            let mut msel = vec![0i64; mixed.len()];
            cc.decode_sel(&mixed, &mut msel).unwrap();
            for (k, &r) in mixed.iter().enumerate() {
                assert_eq!(msel[k], expected[r as usize]);
            }
        }
    }

    match cc.order() {
        CcOrder::Ascending => {
            for w in expected.windows(2) {
                assert!(w[0] <= w[1]);
            }
        }
        CcOrder::Descending => {
            for w in expected.windows(2) {
                assert!(w[0] >= w[1]);
            }
        }
        CcOrder::FastRange | CcOrder::Unordered => {}
    }

    let nw = bit_words(n as u32);
    let mut bits = vec![0u64; nw];
    let mut live = vec![0u64; nw];
    for i in 0..n {
        if i % 3 != 0 && (i / 1024) % 2 == 0 {
            live[i / 64] |= 1u64 << (i % 64);
        }
    }

    let mut queries = vec![
        (i64::MIN, i64::MAX),
        (1, 0),
        (cc.min(), cc.min()),
        (cc.max(), cc.max()),
        (cc.min().saturating_sub(1), cc.min().saturating_sub(1)),
        (cc.max().saturating_add(1), cc.max().saturating_add(1)),
    ];
    if n > 0 {
        let mid = expected[n / 2];
        let q1 = expected[rng.below(n as u32) as usize];
        let q2 = expected[rng.below(n as u32) as usize];
        queries.push((mid, mid));
        queries.push((q1.min(q2), q1.max(q2)));
        queries.push((cc.min(), mid));
        queries.push((mid, cc.max()));
    }

    for &(lo, hi) in &queries {
        cc.filter(lo, hi, &mut bits).unwrap();
        for (i, &val) in expected.iter().enumerate() {
            let got_hit = ((bits[i / 64] >> (i % 64)) & 1) != 0;
            let exp_hit = lo <= hi && val >= lo && val <= hi;
            assert_eq!(
                got_hit,
                exp_hit,
                "filter([{lo}, {hi}]) mismatch at row {i} val={val} tag={:?}",
                cc.tag()
            );
        }
        if n > 0 && !n.is_multiple_of(64) {
            assert_eq!(bits[nw - 1] >> (n % 64), 0);
        }

        cc.filter_live(lo, hi, Some(&live), &mut bits).unwrap();
        for (i, &val) in expected.iter().enumerate() {
            if ((live[i / 64] >> (i % 64)) & 1) != 0 {
                let got_hit = ((bits[i / 64] >> (i % 64)) & 1) != 0;
                let exp_hit = lo <= hi && val >= lo && val <= hi;
                assert_eq!(got_hit, exp_hit, "filter_live mismatch at row {i}");
            }
        }
    }

    if n > 0 {
        let targets = vec![expected[0], expected[n / 2], expected[n - 1], 123_456_789];
        cc.filter_in(&targets, &mut bits).unwrap();
        for (i, &val) in expected.iter().enumerate() {
            let got_hit = ((bits[i / 64] >> (i % 64)) & 1) != 0;
            let exp_hit = targets.contains(&val);
            assert_eq!(got_hit, exp_hit, "filter_in mismatch at row {i}");
        }

        let nmember = 256u32;
        let mut member = vec![0u64; bit_words(nmember)];
        for v in (0..nmember).step_by(3) {
            member[(v / 64) as usize] |= 1u64 << (v % 64);
        }
        cc.filter_member(&member, nmember, &mut bits).unwrap();
        for (i, &val) in expected.iter().enumerate() {
            let got_hit = ((bits[i / 64] >> (i % 64)) & 1) != 0;
            let exp_hit = val >= 0
                && val < i64::from(nmember)
                && ((member[(val / 64) as usize] >> (val % 64)) & 1) != 0;
            assert_eq!(got_hit, exp_hit, "filter_member mismatch at row {i}");
        }
    }

    let (cnt_all, sum_all) = cc.sum(None).unwrap();
    let exp_sum_all: i64 = expected
        .iter()
        .fold(0u64, |acc, &x| acc.wrapping_add(x as u64)) as i64;
    assert_eq!(cnt_all, n as u64);
    assert_eq!(sum_all, exp_sum_all);

    let (cnt_mask, sum_mask) = cc.sum(Some(&live)).unwrap();
    let mut exp_cnt = 0u64;
    let mut exp_sum = 0u64;
    for (i, &x) in expected.iter().enumerate() {
        if ((live[i / 64] >> (i % 64)) & 1) != 0 {
            exp_cnt += 1;
            exp_sum = exp_sum.wrapping_add(x as u64);
        }
    }
    assert_eq!(cnt_mask, exp_cnt);
    assert_eq!(sum_mask, exp_sum as i64);
}
