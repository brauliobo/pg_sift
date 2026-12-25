//! Pure-Rust GPU codec blob unwrapper (`#![forbid(unsafe_code)]`).
//!
//! Unwraps zstd wrappers and decodes `DELTA_BYTE` / `BSS` nodes into `FORBYTE`
//! for Vulkan compute shaders (`src/col/f2/gpu/unwrap.c`).

use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
const BLOB_HEAD: usize = 24;
const BLOB_TAIL: usize = 8;
const NODE_HEAD: usize = 16;
const ROW_BLOCK: usize = 1024;
const SIFT_CC_MAXROWS: usize = 16_777_216;
const SIFT_CC_MAXDEPTH: i32 = 4;

const SIFT_CCN_CONST: u8 = 1;
const SIFT_CCN_FORBIT: u8 = 2;
const SIFT_CCN_FORBYTE: u8 = 3;
const SIFT_CCN_DELTA: u8 = 4;
const SIFT_CCN_RLE: u8 = 5;
const SIFT_CCN_DICT: u8 = 6;
const SIFT_CCN_ALP: u8 = 7;
const SIFT_CCN_WRAP: u8 = 8;
const SIFT_CCN_SCALE: u8 = 9;
const SIFT_CCN_DELTA_BYTE: u8 = 10;
const SIFT_CCN_BSS: u8 = 11;

/// Outcome of inspecting and optionally rewriting a Format 2 codec blob for GPU decode.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum BlobUnwrapOutcome {
    /// No zstd, `DELTA_BYTE`, or `BSS` nodes present; original blob can be used verbatim.
    Unchanged,
    /// Rewritten blob with all GPU-unsupported wrappers/byte-plane nodes expanded.
    Rewritten(Vec<u8>),
}

use sift_abi::align::align8_u64 as rup8;
use sift_abi::bytes::{u32_at, u64_at};

#[inline]
const fn bytes_for(range: u64) -> u32 {
    if range <= 0xFF {
        1
    } else if range <= 0xFFFF {
        2
    } else if range <= 0xFFFF_FFFF {
        4
    } else {
        8
    }
}

struct Unwrap<'a, F> {
    out: Option<&'a mut Vec<u8>>,
    zstd_decompress: &'a mut F,
    found: bool,
    rows: usize,
    depth: i32,
    why: Option<&'static str>,
}

impl<F> Unwrap<'_, F>
where
    F: FnMut(&[u8], &mut [u8]) -> Result<(), &'static str>,
{
    fn fail(&mut self, msg: &'static str) -> bool {
        self.why = Some(msg);
        false
    }

    fn put(&mut self, bytes: &[u8]) {
        if let Some(ref mut buf) = self.out {
            buf.extend_from_slice(bytes);
        }
    }

    fn out_len(&self) -> usize {
        self.out.as_ref().map_or(0, |b| b.len())
    }

    fn byte_values(&mut self, p: &[u8], v: &mut [i64]) -> bool {
        let n = self.rows;
        let bw = usize::from(p[1]);
        let base = u64_at(p, 8);
        if p[0] == SIFT_CCN_BSS {
            if !(2..=8).contains(&bw)
                || (NODE_HEAD as u64) + rup8((n as u64) * (bw as u64)) > p.len() as u64
            {
                return self.fail("a byte plane node of a chunk is shorter than its rows");
            }
            for (i, dst) in v.iter_mut().enumerate().take(n) {
                let mut x = 0u64;
                for b in 0..bw {
                    x |= u64::from(p[NODE_HEAD + b * n + i]) << (8 * b);
                }
                *dst = base.wrapping_add(x) as i64;
            }
            return true;
        }
        let ckpts = (n - 1) / ROW_BLOCK;
        let res_off = NODE_HEAD + 8 + 8 * ckpts;
        if !(1..=4).contains(&bw)
            || (res_off as u64) + rup8((n as u64) * (bw as u64)) > p.len() as u64
        {
            return self.fail("a byte delta node of a chunk is shorter than its rows");
        }
        let mind = u64_at(p, NODE_HEAD);
        let mut cur = base;
        v[0] = cur as i64;
        for (i, dst) in v.iter_mut().enumerate().take(n).skip(1) {
            let mut x_bytes = [0u8; 8];
            let at = res_off + i * bw;
            x_bytes[..bw].copy_from_slice(&p[at..at + bw]);
            let x = u64::from_ne_bytes(x_bytes);
            cur = cur.wrapping_add(mind).wrapping_add(x);
            *dst = cur as i64;
        }
        true
    }

    fn node_bytes(&mut self, p: &[u8]) -> bool {
        if self.rows < 2 {
            return self.fail("a chunk has a byte node of fewer than two values");
        }
        self.found = true;
        if self.out.is_none() {
            return true;
        }
        let mut v = vec![0i64; self.rows];
        if !self.byte_values(p, &mut v) {
            return false;
        }
        let mut lo = v[0];
        let mut hi = v[0];
        for &val in &v[1..] {
            lo = lo.min(val);
            hi = hi.max(val);
        }
        let bw = bytes_for((hi as u64).wrapping_sub(lo as u64)) as usize;
        let hdr = [SIFT_CCN_FORBYTE, bw as u8, 0, 0, 0, 0, 0, 0];
        self.put(&hdr);
        self.put(&lo.to_ne_bytes());
        for &val in &v {
            let diff = (val as u64).wrapping_sub(lo as u64);
            self.put(&diff.to_ne_bytes()[..bw]);
        }
        let raw_len = (self.rows as u64) * (bw as u64);
        let pad = (rup8(raw_len) - raw_len) as usize;
        let zero = [0u8; 8];
        self.put(&zero[..pad]);
        true
    }

    #[allow(clippy::too_many_arguments)]
    fn node_children(
        &mut self,
        p: &[u8],
        head: usize,
        len_off: usize,
        two: bool,
        rows_a: usize,
        rows_b: usize,
    ) -> bool {
        if head > p.len() {
            return self.fail("a node of a chunk is shorter than its head");
        }
        let na = u32_at(p, len_off) as usize;
        let nb = if two {
            u32_at(p, len_off + 4) as usize
        } else {
            0
        };
        if (head as u64) + (na as u64) + (nb as u64) > p.len() as u64 {
            return self.fail("a node of a chunk is longer than its parent says");
        }
        if rows_a > SIFT_CC_MAXROWS || rows_b > SIFT_CC_MAXROWS {
            return self.fail("a node of a chunk has a child of more rows than a chunk holds");
        }
        let saved_rows = self.rows;
        let start = self.out_len();
        self.put(&p[..head]);
        self.rows = rows_a;
        let mark_a = self.out_len();
        if !self.node(&p[head..head + na]) {
            return false;
        }
        let fresh_a = (self.out_len() - mark_a) as u32;
        if let Some(ref mut buf) = self.out {
            buf[start + len_off..start + len_off + 4].copy_from_slice(&fresh_a.to_ne_bytes());
        }
        if two {
            self.rows = rows_b;
            let mark_b = self.out_len();
            if !self.node(&p[head + na..head + na + nb]) {
                return false;
            }
            let fresh_b = (self.out_len() - mark_b) as u32;
            if let Some(ref mut buf) = self.out {
                buf[start + len_off + 4..start + len_off + 8]
                    .copy_from_slice(&fresh_b.to_ne_bytes());
            }
        }
        self.rows = saved_rows;
        self.put(&p[head + na + nb..]);
        true
    }

    fn node_wrap(&mut self, p: &[u8]) -> bool {
        let rawlen = u32_at(p, 4) as usize;
        let clen = u32_at(p, 8) as usize;
        if p[1] == SIFT_CC_ALG_LZ4 {
            self.put(p);
            return true;
        }
        if p[1] != SIFT_CC_ALG_ZSTD {
            return self.fail("a chunk has a wrapper that is neither LZ4 nor zstd");
        }
        if 16u64 + (clen as u64) > p.len() as u64 {
            return self.fail("a wrapper of a chunk is longer than its parent says");
        }
        if rawlen < NODE_HEAD
            || (rawlen & 7) != 0
            || (rawlen as u64) > (self.rows as u64) * 9 + 4096 + 64
        {
            return self.fail("a wrapper of a chunk unwraps to a length out of range");
        }
        self.found = true;
        if self.out.is_none() {
            return true;
        }
        let mut buf = vec![0u8; rawlen];
        if let Err(msg) = (self.zstd_decompress)(&p[16..16 + clen], &mut buf) {
            return self.fail(msg);
        }
        if !self.node(&buf) {
            if self.why.is_none() {
                self.why = Some("a zstd wrapper of a chunk does not unwrap");
            }
            return false;
        }
        true
    }

    fn node_at(&mut self, p: &[u8]) -> bool {
        match p[0] {
            SIFT_CCN_CONST | SIFT_CCN_FORBIT | SIFT_CCN_FORBYTE | SIFT_CCN_DELTA => {
                self.put(p);
                true
            }
            SIFT_CCN_RLE | SIFT_CCN_DICT => {
                let ra = u32_at(p, 4) as usize;
                let rb = if p[0] == SIFT_CCN_RLE { ra } else { self.rows };
                self.node_children(p, 16, 8, true, ra, rb)
            }
            SIFT_CCN_ALP => {
                let rb = u32_at(p, 4) as usize;
                self.node_children(p, 32, 8, true, self.rows, rb)
            }
            SIFT_CCN_SCALE => self.node_children(p, 24, 4, false, self.rows, 0),
            SIFT_CCN_WRAP => self.node_wrap(p),
            SIFT_CCN_DELTA_BYTE | SIFT_CCN_BSS => self.node_bytes(p),
            _ => self.fail("a chunk has a node the device does not know"),
        }
    }

    fn node(&mut self, p: &[u8]) -> bool {
        if self.depth > SIFT_CC_MAXDEPTH {
            return self.fail("the nodes of a chunk are nested too deep");
        }
        if p.len() < NODE_HEAD {
            return self.fail("a node of a chunk is shorter than its head");
        }
        self.depth += 1;
        let ok = self.node_at(p);
        self.depth -= 1;
        ok
    }
}

/// Validates and unwraps zstd/`DELTA_BYTE`/`BSS` nodes in a codec blob for Vulkan GPU decode.
///
/// Returns `Ok(BlobUnwrapOutcome::Unchanged)` when the blob needs no rewriting.
pub fn unwrap_codec_blob<F>(
    bytes: &[u8],
    mut zstd_decompress: F,
) -> Result<BlobUnwrapOutcome, &'static str>
where
    F: FnMut(&[u8], &mut [u8]) -> Result<(), &'static str>,
{
    if bytes.len() < BLOB_HEAD + NODE_HEAD + BLOB_TAIL {
        return Err("a blob of a chunk is shorter than its header");
    }
    let rows = u32_at(bytes, 4) as usize;
    if rows > SIFT_CC_MAXROWS {
        return Err("a blob of a chunk has more rows than a chunk holds");
    }
    let root = &bytes[BLOB_HEAD..bytes.len() - BLOB_TAIL];
    let mut look = Unwrap {
        out: None,
        zstd_decompress: &mut zstd_decompress,
        found: false,
        rows,
        depth: 0,
        why: None,
    };
    if !look.node(root) {
        return Err(look.why.unwrap_or("invalid GPU chunk blob"));
    }
    if !look.found {
        return Ok(BlobUnwrapOutcome::Unchanged);
    }
    let mut tmp = Vec::with_capacity(bytes.len());
    tmp.extend_from_slice(&bytes[..BLOB_HEAD]);
    let mut work = Unwrap {
        out: Some(&mut tmp),
        zstd_decompress: &mut zstd_decompress,
        found: false,
        rows,
        depth: 0,
        why: None,
    };
    if !work.node(root) {
        return Err(work.why.unwrap_or("failed to unwrap GPU chunk blob"));
    }
    tmp.extend_from_slice(&bytes[bytes.len() - BLOB_TAIL..]);
    Ok(BlobUnwrapOutcome::Rewritten(tmp))
}
