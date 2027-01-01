use crate::col::dict_ser::perm_bits;
use crate::col::gorder::seek::{
    SIFT_CGORD_GRP_PACKED, SIFT_CGORD_POS, SIFT_CGORD_SEEK, SIFT_CGORD_SUB, SIFT_CGORD_SUBS, SiftCGOrdDirC,
    SiftCGOrdGrpC,
};
use crate::col::ktab::SIFT_COL_MAX_COLS;

use core::ptr;
use sift_abi::align::align8_u64;
use sift_abi::varint::unzigzag;
use sift_pg_base::abi::consts::SIFT_GQ_Q;
pub use sift_pg_col::host::types::{SiftCGOrdHdrC, SiftCGOrdSeekC, SiftCStrPosC};
pub use sift_table_f2::col_gorder_read_wire_types::{
    SIFT_CGORD_COMPACT, SIFT_CGORD_DIRENT, SIFT_CGORD_ENDS, SIFT_CGORD_GAPS, SIFT_CGORD_GRPENT, SIFT_CGORD_HDR,
    SIFT_CGORD_MAGIC, SIFT_CGORD_ROWS, SIFT_CGORD_ROWS_FINE, SIFT_CGORD_RUNS_SHIFT, SIFT_CGORD_STR_BLK,
    SIFT_CGORD_STR_MAX, SIFT_CGORD_TIES, SIFT_CGORD_VERSION, SIFT_CGORD_VERSION_COMPACT, SIFT_CGORD_VERSION_GROUP,
    SIFT_CGORD_VERSION_GROUPQ, SIFT_CGORD_VERSION_TEXT, SIFT_CGORD_VERSION_TEXTPERM, SiftCGOrdGrpRunC,
};
#[inline]
const fn grp_gbits(w7: u32) -> u32 {
    if (w7 & SIFT_CGORD_GRP_PACKED) != 0 { (w7 >> 17) & 63 } else { 0 }
}
#[inline]
const fn grp_sbits(w7: u32) -> u32 {
    if (w7 & SIFT_CGORD_GRP_PACKED) != 0 { (w7 >> 23) & 63 } else { 0 }
}
#[inline]
const fn grp_flags_bad(w7: u32) -> bool {
    if (w7 & SIFT_CGORD_GRP_PACKED) != 0 {
        let g = grp_gbits(w7);
        let s = grp_sbits(w7);
        g == 0 || g > 32 || s == 0 || s > 32
    } else {
        (w7 >> 17) != 0
    }
}
#[inline]
fn grp_bytes(ng: u32, gbits: u32, sbits: u32) -> u64 {
    if gbits == 0 {
        u64::from(ng) * SIFT_CGORD_GRPENT
    } else {
        align8_u64(16 + (u64::from(ng) * u64::from(gbits + sbits)).div_ceil(8))
    }
}
#[inline]
fn anchor_bytes(n: u32) -> u64 {
    if n == 0 { 0 } else { align8_u64(u64::from(n) * 2) + u64::from(n) * 8 }
}
#[inline]
fn get_varint_upto(b: &[u8], pos: usize, max_bits: u32) -> Option<(u64, usize)> {
    let mut v = 0u64;
    for (k, &byte) in b[pos..].iter().enumerate() {
        let sh = (k as u32) * 7;
        if sh >= max_bits {
            break;
        }
        v |= u64::from(byte & 0x7F) << sh;
        if (byte & 0x80) == 0 {
            return Some((v, pos + k + 1));
        }
    }
    None
}
fn read_4_u32(sec: &[u8], strbytes: u32) -> Option<[u32; 4]> {
    if strbytes < 16 || sec.len() < 16 {
        return None;
    }
    Some(core::array::from_fn(|i| sift_abi::bytes::u32_at(sec, 4 * i)))
}
pub fn sift_cgord_str_head(sec: &[u8], hr: &SiftCGOrdHdrC) -> Option<u32> {
    let [w0, w1, w2, w3] = read_4_u32(sec, hr.strbytes)?;
    if w1 != SIFT_CGORD_STR_BLK
        || w2 != w0.div_ceil(w1)
        || w3 != 0
        || 16 + (u64::from(w2) + 1) * 4 > u64::from(hr.strbytes)
    {
        return None;
    }
    Some(w0)
}
pub fn sift_cgord_perm_head(sec: &[u8], hr: &SiftCGOrdHdrC) -> Option<(u32, u32)> {
    let [w0, w1, w2, w3] = read_4_u32(sec, hr.strbytes)?;
    let expect = align8_u64(16 + (u64::from(w0) * u64::from(w1)).div_ceil(8));
    if w1 != perm_bits(w0) || w2 != 0 || w3 != 0 || u64::from(hr.strbytes) != expect {
        return None;
    }
    Some((w0, w1))
}
pub fn sift_cgord_str_get(
    bytes: &[u8],
    sr: &mut SiftCStrPosC,
    idx: u32,
    out_buf: &mut [u8; SIFT_CGORD_STR_MAX],
) -> Option<u32> {
    if idx + 1 < sr.next {
        *sr = SiftCStrPosC::default();
    }
    let (mut pos, mut olen, start) = (sr.pos as usize, sr.olen as usize, sr.next);

    for i in start..=idx {
        let Some((sh_v, p1)) = get_varint_upto(bytes, pos, 35) else {
            return None;
        };
        let Some((own_v, p2)) = get_varint_upto(bytes, p1, 35) else {
            return None;
        };
        let (shared, own) = (sh_v as usize, own_v as usize);
        pos = p2;
        if shared > olen || shared.saturating_add(own) >= SIFT_CGORD_STR_MAX || pos.saturating_add(own) > bytes.len() {
            return None;
        }
        if own > 0 {
            out_buf[shared..shared + own].copy_from_slice(&bytes[pos..pos + own]);
        }
        pos += own;
        olen = shared + own;
        *sr = SiftCStrPosC { next: i + 1, pos: pos as u32, olen: olen as u32 };
    }
    Some(olen as u32)
}
pub fn sift_cgord_head(b: &[u8], len: u64) -> Option<SiftCGOrdHdrC> {
    if b.len() < 32 || len < SIFT_CGORD_HDR {
        return None;
    }
    let mut w = [0u32; 8];
    for (i, slot) in w.iter_mut().enumerate() {
        *slot = u32::from_le_bytes([b[4 * i], b[4 * i + 1], b[4 * i + 2], b[4 * i + 3]]);
    }
    let grouped = w[1] == SIFT_CGORD_VERSION_GROUP || w[1] == SIFT_CGORD_VERSION_GROUPQ;
    let text = w[1] == SIFT_CGORD_VERSION_TEXT || w[1] == SIFT_CGORD_VERSION_TEXTPERM;
    if w[1] == SIFT_CGORD_VERSION_COMPACT {
        if w[5] != SIFT_CGORD_ROWS_FINE {
            return None;
        }
        let expect_chunks = u64::from(w[2]).div_ceil(u64::from(w[5])) as u32;
        if w[0] != SIFT_CGORD_MAGIC
            || w[3] > w[2]
            || w[6] < 1
            || w[6] > 16
            || w[7] != 0
            || w[4] != expect_chunks
            || SIFT_CGORD_HDR + u64::from(w[4]) * SIFT_CGORD_DIRENT > len
        {
            return None;
        }
        return Some(SiftCGOrdHdrC {
            entries: w[2],
            values: w[3],
            chunks: w[4],
            crows: w[5],
            ngroups: 0,
            gcol: -1,
            collid: 0,
            strbytes: 0,
            head: 0,
            vtotal: 0,
            quant: w[6],
            strperm: false,
            gbits: 0,
            sbits: 0,
        });
    }
    if w[0] != SIFT_CGORD_MAGIC
        || (w[1] != SIFT_CGORD_VERSION && !grouped && !text)
        || w[3] > w[2]
        || (w[5] != SIFT_CGORD_ROWS && w[5] != SIFT_CGORD_ROWS_FINE)
    {
        return None;
    }
    let spec_bad = if grouped {
        w[6] == 0
            || (w[7] & 0xFFFF) == 0
            || (w[7] & 0xFFFF) as usize > SIFT_COL_MAX_COLS
            || (w[7] >> 29) != 0
            || grp_flags_bad(w[7])
    } else if text {
        w[7] == 0 || !w[7].is_multiple_of(8)
    } else if w[7] == 0 {
        w[6] != 0
    } else {
        w[6] > w[3]
            || w[7] <= w[3]
            || w[3] - w[6] > SIFT_CGORD_ENDS
            || w[6] > SIFT_CGORD_ENDS
            || w[2] - w[3] > SIFT_CGORD_ENDS
    };
    let expect_chunks = u64::from(w[2]).div_ceil(u64::from(w[5])) as u32;
    let tail_bytes = if text {
        u64::from(w[7])
    } else if grouped {
        grp_bytes(w[6], grp_gbits(w[7]), grp_sbits(w[7]))
    } else {
        0
    };
    if spec_bad || w[4] != expect_chunks || SIFT_CGORD_HDR + u64::from(w[4]) * SIFT_CGORD_DIRENT + tail_bytes > len {
        return None;
    }
    Some(SiftCGOrdHdrC {
        entries: w[2],
        values: w[3],
        chunks: w[4],
        crows: w[5],
        ngroups: if grouped { w[6] } else { 0 },
        gcol: if grouped { (w[7] & 0xFFFF) as i32 - 1 } else { -1 },
        collid: if text { w[6] } else { 0 },
        strbytes: if text { w[7] } else { 0 },
        head: if !grouped && !text { w[6] } else { 0 },
        vtotal: if !grouped && !text { w[7] } else { 0 },
        quant: if w[1] == SIFT_CGORD_VERSION_GROUPQ { SIFT_GQ_Q } else { 0 },
        strperm: w[1] == SIFT_CGORD_VERSION_TEXTPERM,
        gbits: if grouped { grp_gbits(w[7]) as u8 } else { 0 },
        sbits: if grouped { grp_sbits(w[7]) as u8 } else { 0 },
    })
}
pub fn sift_cgord_groups_check(hr: &SiftCGOrdHdrC, sr: &mut SiftCGOrdGrpRunC, gs: &[SiftCGOrdGrpC]) -> bool {
    for g in gs {
        if (sr.started && g.group <= sr.prev)
            || g.vstart != sr.vnext
            || g.nstart != sr.nnext
            || (g.vcount == 0 && g.ncount == 0)
            || u64::from(g.vstart) + u64::from(g.vcount) > u64::from(hr.values)
            || u64::from(g.nstart) + u64::from(g.ncount) > u64::from(hr.entries)
        {
            return false;
        }
        sr.prev = g.group;
        sr.started = true;
        sr.vnext += g.vcount;
        sr.nnext += g.ncount;
    }
    true
}
pub fn sift_cgord_groups_done(h: &SiftCGOrdHdrC, st: &SiftCGOrdGrpRunC) -> bool {
    let (hr, sr) = (h, st);
    sr.vnext == hr.values && sr.nnext == hr.entries
}
pub fn sift_cgord_dirent(b: &[u8], hr: &SiftCGOrdHdrC, len: u64, c: u32) -> Option<SiftCGOrdDirC> {
    if c >= hr.chunks || b.len() < 24 {
        return None;
    }
    let dir = SiftCGOrdDirC {
        first: i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
        off: u32::from_le_bytes([b[8], b[9], b[10], b[11]]),
        klen: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
        alen: u32::from_le_bytes([b[16], b[17], b[18], b[19]]),
        pad: u32::from_le_bytes([b[20], b[21], b[22], b[23]]),
    };

    let pad = dir.pad;
    let allowed = SIFT_CGORD_GAPS
        | SIFT_CGORD_COMPACT
        | SIFT_CGORD_TIES
        | SIFT_CGORD_SEEK
        | if hr.gcol >= 0 { SIFT_CGORD_POS } else { 0 }
        | 0xF00u32
        | if hr.gcol >= 0 { 0xFF_0000u32 } else { 0 };
    let anchors = (pad >> SIFT_CGORD_RUNS_SHIFT) & 0xFF;
    let ob = (pad >> 8) & 0xF;
    let pad_ok = pad == 0
        || ((pad & !allowed) == 0
            && ((pad & SIFT_CGORD_POS) == 0
                || (pad == (SIFT_CGORD_POS | (1u32 << 8)) && dir.alen == 8 && hr.crows == SIFT_CGORD_ROWS_FINE))
            && (anchors == 0 || (pad & SIFT_CGORD_COMPACT) != 0)
            && !((pad & SIFT_CGORD_COMPACT) != 0 && ((pad & SIFT_CGORD_GAPS) != 0 || hr.quant == 0))
            && ((pad & SIFT_CGORD_TIES) == 0 || (pad & SIFT_CGORD_COMPACT) != 0)
            && ((pad & SIFT_CGORD_SEEK) == 0
                || ((pad & (SIFT_CGORD_GAPS | SIFT_CGORD_COMPACT | SIFT_CGORD_TIES)) == 0
                    && hr.crows == SIFT_CGORD_ROWS_FINE))
            && (1..=9).contains(&ob));
    let end =
        u64::from(dir.off) + align8_u64(u64::from(dir.klen)) + align8_u64(u64::from(dir.alen)) + anchor_bytes(anchors);
    (pad_ok
        && dir.off.is_multiple_of(8)
        && end <= len
        && u64::from(dir.off) >= SIFT_CGORD_HDR + u64::from(hr.chunks) * SIFT_CGORD_DIRENT)
        .then_some(dir)
}
pub fn sift_cgord_has_seek(bytes: &[u8], hr: &SiftCGOrdHdrC) -> bool {
    if (bytes.len() as u64) < SIFT_CGORD_HDR + u64::from(hr.chunks) * SIFT_CGORD_DIRENT {
        return false;
    }
    for c in 0..hr.chunks {
        let off = (SIFT_CGORD_HDR + u64::from(c) * SIFT_CGORD_DIRENT + 20) as usize;
        let pad = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
        if (pad & (SIFT_CGORD_SEEK | SIFT_CGORD_POS)) != 0 {
            return true;
        }
    }
    false
}
pub fn sift_cgord_grp_bytes(hr: &SiftCGOrdHdrC) -> u64 {
    grp_bytes(hr.ngroups, u32::from(hr.gbits), u32::from(hr.sbits))
}
pub fn sift_cgord_grp_span(hr: &SiftCGOrdHdrC, i: u32, n: u32) -> (u64, usize) {
    if n == 0 {
        return (0, 0);
    }
    let w = u64::from(hr.gbits) + u64::from(hr.sbits);
    let last = if i + n < hr.ngroups { i + n } else { i + n - 1 };
    let lo_byte = (u64::from(i) * w) >> 3;
    let hi_byte = (u64::from(last) * w) >> 3;
    (8 + lo_byte, (hi_byte - lo_byte) as usize + 8)
}
fn bits_get(win: &[u8], bit: u64, width: u32) -> u64 {
    if width == 0 {
        return 0;
    }
    let at = (bit >> 3) as usize;
    let shift = bit & 7;
    let mut word = [0u8; 16];
    let src = &win[at..];
    let n = src.len().min(16);
    word[..n].copy_from_slice(&src[..n]);
    ((u128::from_le_bytes(word) >> shift) & ((1u128 << width) - 1)) as u64
}
pub fn sift_cgord_grp_unpack(
    hr: &SiftCGOrdHdrC,
    first: i64,
    i: u32,
    win: &[u8],
    out_slice: &mut [SiftCGOrdGrpC],
) -> bool {
    if out_slice.is_empty() {
        return true;
    }
    if i >= hr.ngroups || out_slice.len() > (hr.ngroups - i) as usize || hr.gbits > 32 || hr.sbits > 32 {
        return false;
    }
    let (gb, sb) = (u32::from(hr.gbits), u32::from(hr.sbits));
    let w = u64::from(gb + sb);
    let mut bit = (u64::from(i) * w) & 7;
    let count = out_slice.len() as u64 + u64::from(i + (out_slice.len() as u32) < hr.ngroups);
    if bit + count * w > win.len() as u64 * 8 {
        return false;
    }
    let mut start = bits_get(win, bit + u64::from(gb), sb) as u32;

    for (k_idx, slot) in out_slice.iter_mut().enumerate() {
        let k = k_idx as u32;
        let next = if i + k + 1 < hr.ngroups { bits_get(win, bit + w + u64::from(gb), sb) as u32 } else { hr.values };
        let gdist = bits_get(win, bit, gb);
        *slot = SiftCGOrdGrpC {
            group: first.wrapping_add(gdist as i64),
            vstart: start,
            vcount: match next.checked_sub(start) {
                Some(n) => n,
                None => return false,
            },
            nstart: hr.values,
            ncount: 0,
        };
        start = next;
        bit += w;
    }
    true
}
fn seek_open_keys(s: &mut SiftCGOrdSeekC, bytes: &[u8], m: u32, first: i64) -> bool {
    let nb = m.div_ceil(SIFT_CGORD_SUB as u32);
    let klen = bytes.len();
    if m == 0 || nb as usize > SIFT_CGORD_SUBS || klen < 2 {
        return false;
    }
    let fw = u32::from(bytes[0]);
    let fzz = ((bytes[1] >> 1) & 1) != 0;
    s.scale = 1;
    let mut p = 2usize;
    if (bytes[1] & 1) != 0 {
        if (klen as usize) < p + 8 {
            return false;
        }
        s.scale = u64::from_le_bytes([
            bytes[p],
            bytes[p + 1],
            bytes[p + 2],
            bytes[p + 3],
            bytes[p + 4],
            bytes[p + 5],
            bytes[p + 6],
            bytes[p + 7],
        ]);
        p += 8;
        if s.scale < 2 {
            return false;
        }
    }
    s.kb = bytes.as_ptr();
    s.m = m;
    s.nb = nb;
    let kw_off = p;
    s.kw = bytes[kw_off..].as_ptr();
    p += nb as usize;
    let fence_bytes = ((u64::from(nb - 1) * u64::from(fw)).div_ceil(8)) as usize;
    if fw > 64 || p + fence_bytes > (klen as usize) {
        return false;
    }
    s.fence[0] = first;
    let fence_ptr = &bytes[p..];
    for b in 1..(nb as usize) {
        let v = bits_get(fence_ptr, ((b - 1) as u64) * u64::from(fw), fw);
        let delta = if fzz { unzigzag(v) as u64 } else { v.wrapping_mul(s.scale) };
        s.fence[b] = (s.fence[b - 1] as u64).wrapping_add(delta) as i64;
    }
    let kw_slice = &bytes[kw_off..kw_off + nb as usize];
    let mut at = (p + fence_bytes) as u32;
    for (b, &kw_byte) in kw_slice.iter().enumerate() {
        let n = (SIFT_CGORD_SUB as u32).min(m - (b as u32) * (SIFT_CGORD_SUB as u32));
        let w = u32::from(kw_byte & 0x7F);
        if w > 64 {
            return false;
        }
        s.koff[b] = at;
        at += ((u64::from(n - 1) * u64::from(w)).div_ceil(8)) as u32;
    }
    s.koff[nb as usize] = at;
    at as usize <= klen
}
pub fn sift_cgord_seek_open(sr: &mut SiftCGOrdSeekC, kb: &[u8], abytes: &[u8], pad: u32, m: u32, first: i64) -> bool {
    let nb = m.div_ceil(SIFT_CGORD_SUB as u32);
    if !seek_open_keys(sr, kb, m, first) || abytes.len() < (9 + 2 * nb) as usize {
        return false;
    }
    sr.ab = abytes.as_ptr();
    sr.ob = (pad >> 8) & 0xF;
    sr.wa = u32::from(abytes[0]);
    sr.amin =
        u64::from_le_bytes([abytes[1], abytes[2], abytes[3], abytes[4], abytes[5], abytes[6], abytes[7], abytes[8]]);
    sr.am = abytes[9..].as_ptr();
    if sr.wa > 56 {
        return false;
    }
    let mut at = 9 + 2 * nb;
    for b in 0..(nb as usize) {
        let gw = abytes[9 + 2 * b];
        if gw != 0xFF && gw > 56 {
            return false;
        }
        sr.aoff[b] = at;
        at += u32::from(abytes[9 + 2 * b + 1]);
    }
    sr.aoff[nb as usize] = at;
    at as usize <= abytes.len()
}
pub fn sift_cgord_seek_fence(s: &SiftCGOrdSeekC, lo: u32, hi: u32, key: i64, after: bool) -> u32 {
    lo + s.fence[lo as usize..hi as usize].partition_point(|&f| if after { f <= key } else { f < key }) as u32
}
pub fn sift_cgord_pos_open(s: &mut SiftCGOrdSeekC, kb: &[u8], ab: &[u8], m: u32) -> bool {
    if ab.len() != 8 {
        return false;
    }
    s.ab = ptr::null();
    seek_open_keys(s, kb, m, i64::from(sift_abi::bytes::u32_at(ab, 0)))
}
unsafe fn seek_decode_keys(s: &SiftCGOrdSeekC, b: usize, key: &mut [i64]) {
    unsafe {
        let kw = sift_pg_base::guard::opt_slice(s.kw, b + 1)[b];
        let w = u32::from(kw & 0x7F);
        let zz = (kw >> 7) != 0;
        let mut k = s.fence[b] as u64;
        let mut bit = 0u64;
        let p = sift_pg_base::guard::opt_slice(s.kb.byte_add(s.koff[b] as usize), (s.koff[b + 1] - s.koff[b]) as usize);
        key[0] = s.fence[b];
        for slot in &mut key[1..] {
            let v = bits_get(p, bit, w);
            let delta = if zz { unzigzag(v) as u64 } else { v.wrapping_mul(s.scale) };
            k = k.wrapping_add(delta);
            *slot = k as i64;
            bit += u64::from(w);
        }
    }
}
pub unsafe fn sift_cgord_pos_decode(s: &SiftCGOrdSeekC, b: u32, pos: &mut [i64]) {
    let base = b as usize * SIFT_CGORD_SUB;
    let end = (base + SIFT_CGORD_SUB).min(s.m as usize);
    unsafe {
        seek_decode_keys(s, b as usize, &mut pos[base..end]);
    }
}
unsafe fn seek_sub(s: &SiftCGOrdSeekC, b: usize, key: &mut [i64], addr: &mut [u64]) -> bool {
    unsafe {
        let am = sift_pg_base::guard::opt_slice(s.am, 2 * b + 2);
        let gw = u32::from(am[2 * b]);
        let max_bytes = u64::from(am[2 * b + 1]);
        let mask = (1u64 << s.ob) - 1;
        let p = sift_pg_base::guard::opt_slice(s.ab.byte_add(s.aoff[b] as usize), max_bytes as usize);
        seek_decode_keys(s, b, key);
        let (mut bit, mut prev) = (0u64, 0u64);
        for i in 0..key.len() {
            let same_key = i > 0 && key[i] == key[i - 1];
            let gap = gw != 0xFF && same_key;
            if bit + u64::from(if gap { gw } else { s.wa }) > max_bytes * 8 {
                return false;
            }
            if gap {
                prev = prev.wrapping_add(bits_get(p, bit, gw) + 1);
                bit += u64::from(gw);
            } else {
                prev = s.amin.wrapping_add(bits_get(p, bit, s.wa));
                bit += u64::from(s.wa);
            }
            addr[i] = ((prev >> s.ob) << 16) | (prev & mask);
        }
        bit <= max_bytes * 8
    }
}
pub unsafe fn sift_cgord_seek_decode(s: &SiftCGOrdSeekC, b: u32, keys: &mut [i64], addrs: &mut [u64]) -> bool {
    let base = b as usize * SIFT_CGORD_SUB;
    let end = (base + SIFT_CGORD_SUB).min(s.m as usize);
    if base >= end || end > keys.len() || end > addrs.len() {
        return false;
    }
    unsafe { seek_sub(s, b as usize, &mut keys[base..end], &mut addrs[base..end]) }
}
pub unsafe fn sift_cgord_seek_get(sr: &SiftCGOrdSeekC, i: u32) -> Option<(i64, u64)> {
    unsafe {
        if i >= sr.m {
            return None;
        }
        let mut k = [0i64; SIFT_CGORD_SUB];
        let mut a = [0u64; SIFT_CGORD_SUB];
        let (b, r) = ((i as usize) / SIFT_CGORD_SUB, (i as usize) % SIFT_CGORD_SUB);
        seek_sub(sr, b, &mut k[..=r], &mut a[..=r]).then_some((k[r], a[r]))
    }
}
