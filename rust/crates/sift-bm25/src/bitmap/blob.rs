//! Elias-Fano `LIST` and `GROUPED` posting blob encoder (`src/bm25/blob.c`).

use sift_abi::varint::put_varint;
use sift_abi::varint::varint_len;
use sift_host::SiftError;

use crate::SIFT_SB_PAGES;
use crate::bitmap::{
    BlobKind, ContainerType, EncodeOpts, SIFT_BLOB_GROUPED, SIFT_BLOB_LIST, SIFT_F_POFF64, SIFT_F_TF, SIFT_GROUP_PAGES,
    SIFT_LIST_BLOCK, SiftTid, ef_highs, ef_l, ef_lows, grouped_table_bytes, key_of, ld_upto8, nbits64, packed_bytes,
    packed_type, sift_tid, tf_quant, tid_blk, tid_gid, tid_off, w_for,
};
use crate::segment::masks::PageMasksBuilder;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct EfBlock {
    pub first_key: u64,
    pub keys: u64,
    pub count: u32,
    pub low_bits: u32,
    lows: usize,
    highs: usize,
    pub end: usize,
}

impl EfBlock {
    pub fn read(bytes: &[u8], at: usize, prev: u64, remaining: u32, limit: u64) -> Result<Self, SiftError> {
        use crate::varint::get_varint_n;
        let overruns = || SiftError::corrupt_data(crate::damage::LIST_BLOCK_OVERRUNS_THE_BLOB);
        let count = remaining.min(SIFT_LIST_BLOCK as u32);
        let rest = bytes.get(at..).ok_or_else(overruns)?;
        let (gap, gap_len) = get_varint_n(rest).ok_or_else(overruns)?;
        let (span, span_len) = get_varint_n(&rest[gap_len..]).ok_or_else(overruns)?;
        let first_key = prev.saturating_add(gap);
        if count == 0 || span + 1 < u64::from(count) || first_key.saturating_add(span) >= limit {
            return Err(SiftError::corrupt_data(crate::damage::LIST_BLOCK_HEADER_IS_OUT_OF_BOUNDS));
        }
        let keys = span + 1;
        let low_bits = ef_l(keys, count);
        let lows = at + gap_len + span_len;
        let highs = lows + ef_lows(count, low_bits);
        let end = highs + ef_highs(keys, count, low_bits);
        if end > bytes.len() {
            return Err(overruns());
        }
        Ok(Self { first_key, keys, count, low_bits, lows, highs, end })
    }

    pub fn streams(self, bytes: &[u8]) -> (&[u8], &[u8]) {
        (&bytes[self.lows..self.highs], &bytes[self.highs..self.end])
    }

    pub fn last_key(self) -> u64 {
        self.first_key + self.keys - 1
    }
}

/// Packs one Elias-Fano block (`ef_pack` in `kern.h`).
pub(crate) fn ef_pack(tids: &[SiftTid], ob: u32, x0: u64, l: u32, lows: &mut [u8], highs: &mut [u8]) {
    let cnt = tids.len();
    let mask = if l == 64 { u64::MAX } else { (1u64 << l) - 1 };
    let mut lo_buf = [0u64; SIFT_LIST_BLOCK];
    let mut hi_buf = [0u64; SIFT_LIST_BLOCK];
    for k in 0..cnt {
        let v = key_of(tids[k], ob) - x0;
        lo_buf[k] = v & mask;
        hi_buf[k] = (v >> l) + (k as u64);
    }
    if l > 0 {
        let mut acc = 0u64;
        let mut nb = 0u32;
        let mut pos = 0usize;
        for &v in &lo_buf[..cnt] {
            if nb + l >= 64 {
                acc |= v << nb;
                lows[pos..pos + 8].copy_from_slice(&acc.to_le_bytes());
                pos += 8;
                acc = if nb == 0 { 0 } else { v >> (64 - nb) };
                nb = nb + l - 64;
            } else {
                acc |= v << nb;
                nb += l;
            }
        }
        while nb >= 8 {
            lows[pos] = acc as u8;
            pos += 1;
            acc >>= 8;
            nb -= 8;
        }
        if nb > 0 {
            lows[pos] = acc as u8;
        }
    }
    for &h in &hi_buf[..cnt] {
        let byte = (h >> 3) as usize;
        highs[byte] |= 1u8 << (h & 7);
    }
}

impl EfBlock {
    #[inline]
    fn visit(
        self,
        bytes: &[u8],
        mut k: u32,
        mut pos: u64,
        count: u32,
        mut emit: impl FnMut(u64) -> Result<(), SiftError>,
    ) -> Result<u64, SiftError> {
        let highs = self.streams(bytes).1;
        // The mask drops what a load takes past the low bits, so a load may run on into the high bits.
        let lows = &bytes[self.lows..];
        let mask = (1u64 << self.low_bits) - 1;
        let end = k + count;
        let start = (pos / 64) as usize;
        for wi in start..highs.len().div_ceil(8) {
            if k == end {
                break;
            }
            let mut word = ld_upto8(&highs[8 * wi..]);
            if wi == start {
                word &= u64::MAX << (pos % 64);
            }
            while word != 0 && k < end {
                let bit = (64 * wi) as u64 + u64::from(word.trailing_zeros());
                let lp = u64::from(k) * u64::from(self.low_bits);
                let low = (ld_upto8(&lows[(lp >> 3) as usize..]) >> (lp & 7)) & mask;
                emit(self.first_key + (((bit - u64::from(k)) << self.low_bits) | low))?;
                pos = bit + 1;
                word &= word - 1;
                k += 1;
            }
        }
        if k != end {
            return Err(SiftError::corrupt_data("LIST block high bits do not count its postings"));
        }
        Ok(pos)
    }

    pub fn decode_slice(
        self,
        bytes: &[u8],
        ob: u32,
        k: u32,
        pos: u64,
        count: u32,
        mut emit: impl FnMut(SiftTid),
    ) -> Result<u64, SiftError> {
        let omask = (1u64 << ob) - 1;
        self.visit(bytes, k, pos, count, |x| {
            emit(sift_tid((x >> ob) as u32, ((x & omask) + 1) as u16));
            Ok(())
        })
    }

    pub(crate) fn decode_masks(self, bytes: &[u8], ob: u32, masks: &mut PageMasksBuilder<'_>) -> Result<(), SiftError> {
        let omask = (1u64 << ob) - 1;
        let page_mask = (SIFT_SB_PAGES as u32) - 1;
        self.visit(bytes, 0, 0, self.count, |x| {
            if !masks.add(((x >> ob) as u32) & page_mask, (x & omask) as u32) {
                return Err(SiftError::corrupt_data(crate::damage::GROUPED_ARRAY_ENTRY_LIES_OUTSIDE_ITS_PAGE_BITMAP));
            }
            Ok(())
        })?;
        Ok(())
    }
}

/// Incremental `LIST` encoder matching `sift_list_enc` / `sift_list_head` / `sift_list_block`.
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct ListEncoder {
    pub ob: u32,
    pub prev: u64,
}

impl ListEncoder {
    pub(crate) fn write_head(&mut self, n: u32, maxoff: u32, out: &mut Vec<u8>) -> usize {
        self.ob = nbits64(u64::from(maxoff.saturating_sub(1)));
        self.prev = 0;
        let start = out.len();
        out.push(SIFT_BLOB_LIST);
        out.push(self.ob as u8);
        put_varint(out, u64::from(n));
        out.len() - start
    }

    pub(crate) fn head_len(&mut self, n: u32, maxoff: u32) -> usize {
        self.ob = nbits64(u64::from(maxoff.saturating_sub(1)));
        self.prev = 0;
        2 + varint_len(u64::from(n))
    }

    pub(crate) fn block_len(&mut self, tids: &[SiftTid]) -> usize {
        let cnt = tids.len() as u32;
        let x0 = key_of(tids[0], self.ob);
        let u = key_of(tids[tids.len() - 1], self.ob) - x0 + 1;
        let prev = self.prev;
        let l = ef_l(u, cnt);
        self.prev = x0 + u - 1;
        varint_len(x0 - prev) + varint_len(u - 1) + ef_lows(cnt, l) + ef_highs(u, cnt, l)
    }

    pub(crate) fn write_block(&mut self, tids: &[SiftTid], out: &mut Vec<u8>) -> usize {
        let start = out.len();
        let cnt = tids.len() as u32;
        let x0 = key_of(tids[0], self.ob);
        let u = key_of(tids[tids.len() - 1], self.ob) - x0 + 1;
        let prev = self.prev;
        let l = ef_l(u, cnt);
        self.prev = x0 + u - 1;
        put_varint(out, x0 - prev);
        put_varint(out, u - 1);
        let lows_len = ef_lows(cnt, l);
        let highs_len = ef_highs(u, cnt, l);
        let base = out.len();
        out.resize(base + lows_len + highs_len, 0);
        let (lows, highs) = out[base..].split_at_mut(lows_len);
        ef_pack(tids, self.ob, x0, l, lows, highs);
        out.len() - start
    }
}

#[derive(Copy, Clone, Debug)]
struct GrpInfo {
    i: usize,
    j: usize,
    npages: u32,
    w: usize,
    ob: u32,
    array: bool,
    packed: bool,
}

fn grp_scan(tids: &[SiftTid], start: usize, ctype: ContainerType) -> GrpInfo {
    let gid = tid_gid(tids[start]);
    let mut j = start;
    let mut npages = 0u32;
    let mut maxoff = 0u32;
    let mut last_pg = u32::MAX;
    for &tid in &tids[start..] {
        if tid_gid(tid) != gid {
            break;
        }
        let pg = tid_blk(tid) & ((SIFT_GROUP_PAGES as u32) - 1);
        let o = tid_off(tid);
        if pg != last_pg {
            npages += 1;
            last_pg = pg;
        }
        if o > maxoff {
            maxoff = o;
        }
        j += 1;
    }
    let w = w_for(maxoff);
    let nb = nbits64(u64::from(maxoff.saturating_sub(1)));
    let ob = if nb == 0 { 1 } else { nb };
    let cnt = (j - start) as u32;
    let bm = 32 + (npages as usize) * w;
    let ar = (cnt as usize) * if w <= 32 { 2 } else { 4 };
    let mut array =
        ctype == ContainerType::Array || (matches!(ctype, ContainerType::Auto | ContainerType::Packed) && ar < bm);
    let mut packed = false;
    if ctype == ContainerType::Packed && packed_bytes(cnt, ob) < (if array { ar } else { bm }) {
        array = false;
        packed = true;
    }
    GrpInfo { i: start, j, npages, w, ob, array, packed }
}

fn grp_bytes(g: &GrpInfo) -> usize {
    let cnt = (g.j - g.i) as u32;
    if g.packed {
        packed_bytes(cnt, g.ob)
    } else if g.array {
        (cnt as usize) * if g.w <= 32 { 2 } else { 4 }
    } else {
        32 + (g.npages as usize) * g.w
    }
}

fn list_size(tids: &[SiftTid]) -> usize {
    let maxoff = tids.iter().map(|&t| tid_off(t)).max().unwrap_or(1);
    let mut enc = ListEncoder::default();
    let mut s = enc.head_len(tids.len() as u32, maxoff);
    for chunk in tids.chunks(SIFT_LIST_BLOCK) {
        s += enc.block_len(chunk);
    }
    s
}

fn grouped_size(tids: &[SiftTid], ctype: ContainerType, poff64: bool) -> (usize, u32) {
    let mut s = if poff64 { 24 } else { 20 };
    let mut ng = 0u32;
    let mut i = 0;
    while i != tids.len() {
        let g = grp_scan(tids, i, ctype);
        s += (if poff64 { 16 } else { 12 }) + grp_bytes(&g);
        ng += 1;
        i = g.j;
    }
    (s, ng)
}

fn write_packed(tids: &[SiftTid], g: &GrpInfo, out: &mut Vec<u8>) {
    let n = (g.j - g.i) as u32;
    let mut pages = [0u64; 4];
    let offs_len = ((n as u64) * (g.ob as u64)).div_ceil(8) as usize;
    let last_len = (n as usize).div_ceil(8);
    let base = out.len();
    out.resize(base + 33 + offs_len + last_len, 0);
    out[base] = g.ob as u8;
    for k in 0..n as usize {
        let x = tids[g.i + k];
        let pg = (tid_blk(x) & ((SIFT_GROUP_PAGES as u32) - 1)) as usize;
        let o = tid_off(x) - 1;
        pages[pg >> 6] |= 1u64 << (pg & 63);
        for (bit, b) in ((k as u64) * u64::from(g.ob)..).zip(0..g.ob) {
            if ((o >> b) & 1) != 0 {
                out[base + 33 + (bit >> 3) as usize] |= 1u8 << (bit & 7);
            }
        }
        let next_diff =
            k + 1 == n as usize || ((tid_blk(tids[g.i + k + 1]) & ((SIFT_GROUP_PAGES as u32) - 1)) as usize) != pg;
        if next_diff {
            out[base + 33 + offs_len + (k >> 3)] |= 1u8 << (k & 7);
        }
    }
    for (wi, &pw) in pages.iter().enumerate() {
        out[base + 1 + wi * 8..base + 1 + (wi + 1) * 8].copy_from_slice(&pw.to_le_bytes());
    }
}

fn write_group(tids: &[SiftTid], g: &GrpInfo, out: &mut Vec<u8>) {
    if g.packed {
        write_packed(tids, g, out);
        return;
    }
    if g.array {
        for &t in &tids[g.i..g.j] {
            let pg = tid_blk(t) & ((SIFT_GROUP_PAGES as u32) - 1);
            let o = tid_off(t) - 1;
            if g.w <= 32 {
                let e = ((pg as u16) << 8) | (o as u16);
                out.extend_from_slice(&e.to_le_bytes());
            } else {
                let e = (pg << 16) | o;
                out.extend_from_slice(&e.to_le_bytes());
            }
        }
        return;
    }
    let mut pages = [0u64; 4];
    let base = out.len();
    out.resize(base + 32, 0);
    let mut last = u32::MAX;
    let mut row_off = 0usize;
    for &t in &tids[g.i..g.j] {
        let pg = tid_blk(t) & ((SIFT_GROUP_PAGES as u32) - 1);
        let o = (tid_off(t) - 1) as usize;
        if pg != last {
            row_off = out.len();
            out.resize(row_off + g.w, 0);
            last = pg;
            pages[(pg >> 6) as usize] |= 1u64 << (pg & 63);
        }
        out[row_off + (o >> 3)] |= 1u8 << (o & 7);
    }
    for (wi, &pw) in pages.iter().enumerate() {
        out[base + wi * 8..base + (wi + 1) * 8].copy_from_slice(&pw.to_le_bytes());
    }
}

fn choose_blob_plan(tids: &[SiftTid], tf: Option<&[u8]>, opts: &EncodeOpts) -> (BlobKind, usize, u32, usize, bool) {
    let (gs, ng) = if opts.kind == Some(BlobKind::List) { (0, 0) } else { grouped_size(tids, opts.ctype, opts.poff64) };
    let ls = if opts.kind == Some(BlobKind::Grouped) { 0 } else { list_size(tids) };
    let bias = if opts.bias > 0.0 { opts.bias } else { 1.0 };
    let kind = opts.kind.unwrap_or(if (gs as f64) <= bias * (ls as f64) { BlobKind::Grouped } else { BlobKind::List });
    let wtf = opts.store_tf && tf.is_some();
    (kind, gs, ng, ls, wtf)
}

/// Computes the exact encoded byte length of `encode_blob` without allocating the blob.
pub fn encode_blob_size(tids: &[SiftTid], tf: Option<&[u8]>, opts: &EncodeOpts) -> usize {
    let n = tids.len() as u32;
    let (kind, gs, ng, ls, wtf) = choose_blob_plan(tids, tf, opts);
    let base = match kind {
        BlobKind::List => ls,
        BlobKind::Grouped => gs,
    };
    if wtf {
        let extra = match kind {
            BlobKind::Grouped => 9 * (ng as usize),
            BlobKind::List => 1,
        };
        base + extra + (n as usize).div_ceil(2)
    } else {
        base
    }
}

/// Encodes sorted, unique `tids` into a `LIST` or `GROUPED` blob (`sift_encode`).
pub fn encode_blob(tids: &[SiftTid], tf: Option<&[u8]>, ub: Option<&[u8]>, opts: &EncodeOpts) -> Vec<u8> {
    let n = tids.len() as u32;
    let (kind, _gs, ng, _ls, wtf) = choose_blob_plan(tids, tf, opts);
    let mut out = Vec::with_capacity(encode_blob_size(tids, tf, opts));

    match kind {
        BlobKind::List => {
            let maxoff = tids.iter().map(|&t| tid_off(t)).max().unwrap_or(1);
            let mut enc = ListEncoder::default();
            enc.write_head(n, maxoff, &mut out);
            if wtf {
                out[0] |= SIFT_F_TF << 4;
                let max_ub = ub.map(|u| u.iter().copied().max().unwrap_or(0)).unwrap_or(255);
                out.push(max_ub);
            }
            for chunk in tids.chunks(SIFT_LIST_BLOCK) {
                enc.write_block(chunk, &mut out);
            }
        }
        BlobKind::Grouped => {
            let p64 = opts.poff64;
            let flags = (if wtf { SIFT_F_TF } else { 0 }) | (if p64 { SIFT_F_POFF64 } else { 0 });
            let tables = grouped_table_bytes(ng, p64);
            out.resize(tables, 0);
            out[0] = SIFT_BLOB_GROUPED | (flags << 4);
            out[4..8].copy_from_slice(&n.to_le_bytes());
            out[8..12].copy_from_slice(&ng.to_le_bytes());
            let layout = crate::bitmap::GroupedTableLayout::new(ng, p64);
            let (key_off, base_off, poff_off) = (layout.key_off, layout.base_off, layout.poff_off);
            let payload_start = tables;
            let mut gi = 0usize;
            let mut i = 0usize;
            while i != tids.len() {
                let g = grp_scan(tids, i, opts.ctype);
                let ctype_byte = if g.packed { packed_type(g.w) } else { (g.w as u8) | if g.array { 0x80 } else { 0 } };
                let key_word = (tid_gid(tids[i]) << 8) | u32::from(ctype_byte);
                out[key_off + 4 * gi..key_off + 4 * (gi + 1)].copy_from_slice(&key_word.to_le_bytes());
                let rel_poff = (out.len() - payload_start) as u64;
                if p64 {
                    out[poff_off + 8 * gi..poff_off + 8 * (gi + 1)].copy_from_slice(&rel_poff.to_le_bytes());
                } else {
                    out[poff_off + 4 * gi..poff_off + 4 * (gi + 1)].copy_from_slice(&(rel_poff as u32).to_le_bytes());
                }
                out[base_off + 4 * gi..base_off + 4 * (gi + 1)].copy_from_slice(&(i as u32).to_le_bytes());
                write_group(tids, &g, &mut out);
                i = g.j;
                gi += 1;
            }
            let total_plen = (out.len() - payload_start) as u64;
            if p64 {
                out[poff_off + 8 * (ng as usize)..poff_off + 8 * (ng as usize + 1)]
                    .copy_from_slice(&total_plen.to_le_bytes());
            } else {
                out[poff_off + 4 * (ng as usize)..poff_off + 4 * (ng as usize + 1)]
                    .copy_from_slice(&(total_plen as u32).to_le_bytes());
            }
            out[base_off + 4 * (ng as usize)..base_off + 4 * (ng as usize + 1)].copy_from_slice(&n.to_le_bytes());

            if wtf {
                let mut ub_arr = Vec::with_capacity(ng as usize);
                let mut blk_arr = Vec::with_capacity(8 * (ng as usize));
                let mut idx = 0usize;
                for grp in tids.chunk_by(|&a, &b| tid_gid(a) == tid_gid(b)) {
                    let mut m = 0u32;
                    let mut bm = [0u32; 16];
                    for (off, &tid) in grp.iter().enumerate() {
                        let u = u32::from(ub.map_or(255, |u| u[idx + off]));
                        let b = ((tid_blk(tid) & ((SIFT_GROUP_PAGES as u32) - 1)) / 16) as usize;
                        if u > m {
                            m = u;
                        }
                        if u > bm[b] {
                            bm[b] = u;
                        }
                    }
                    ub_arr.push(m as u8);
                    for pair in bm.chunks_exact(2) {
                        let q0 = (15 * pair[0]).checked_div(m).map_or(0, |_| (15 * pair[0]).div_ceil(m));
                        let q1 = (15 * pair[1]).checked_div(m).map_or(0, |_| (15 * pair[1]).div_ceil(m));
                        blk_arr.push((q0 as u8) | ((q1 as u8) << 4));
                    }
                    idx += grp.len();
                }
                out.extend_from_slice(&ub_arr);
                out.extend_from_slice(&blk_arr);
            }
        }
    }

    if wtf && let Some(tf_slice) = tf {
        for chunk in tf_slice.chunks(2) {
            let lo = tf_quant(chunk[0]);
            let hi = if chunk.len() > 1 { tf_quant(chunk[1]) << 4 } else { 0 };
            out.push(lo | hi);
        }
    }
    out
}
