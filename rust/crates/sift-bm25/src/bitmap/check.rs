//! Exhaustive posting blob validator and group/list decoders (`src/bm25/blob.c` & `bitmap.c`).

use sift_abi::bytes::u32_at;
use sift_host::SiftError;

use crate::bitmap::blob::ef_decode;
use crate::bitmap::chunk::grp_tids;
use crate::bitmap::{
    PACKED_TYPE, SIFT_BLOB_GROUPED, SIFT_BLOB_LIST, SIFT_F_POFF64, SIFT_F_TF, SIFT_GROUP_PAGES,
    SIFT_LIST_BLOCK, SIFT_LIST_OB_MAX, SiftGrp, SiftTid, ef_highs, ef_l, ef_lows, group_width_ok,
    grouped_table_bytes, ld_upto8, packed_bytes, packed_w_of, pages_count, popcount,
};
use crate::varint::{get_varint_n, get_varint_upto};

/// Returns the posting count stored in a `LIST` or `GROUPED` blob (`sift_blob_n`).
pub fn blob_n(blob: &[u8]) -> Result<u32, SiftError> {
    if blob.len() < 3 {
        return Err(SiftError::CorruptData {
            msg: "blob header too short".to_owned(),
            detail: String::new(),
        });
    }
    match blob[0] & 0x0F {
        SIFT_BLOB_GROUPED => {
            if blob.len() < 8 {
                return Err(SiftError::CorruptData {
                    msg: "GROUPED header too short".to_owned(),
                    detail: String::new(),
                });
            }
            Ok(u32::from_le_bytes([blob[4], blob[5], blob[6], blob[7]]))
        }
        SIFT_BLOB_LIST => {
            let (n, _) = get_varint_upto(&blob[2..], 56).ok_or_else(|| SiftError::CorruptData {
                msg: "LIST count varint corrupt".to_owned(),
                detail: String::new(),
            })?;
            u32::try_from(n).map_err(|_| SiftError::CorruptData {
                msg: "LIST count exceeds u32".to_owned(),
                detail: String::new(),
            })
        }
        _ => Err(SiftError::CorruptData {
            msg: "unknown blob kind".to_owned(),
            detail: String::new(),
        }),
    }
}

/// Returns the kind (`SIFT_BLOB_LIST` or `SIFT_BLOB_GROUPED`).
#[inline]
pub fn blob_kind(blob: &[u8]) -> u8 {
    blob[0] & 0x0F
}

fn ef_block_ok(lows: &[u8], highs: &[u8], u: u64, cnt: u32, l: u32) -> bool {
    let mut prev = 0u64;
    let mut k = 0u32;
    for (byte_idx, &byte) in highs.iter().enumerate() {
        let mut bits = byte;
        while bits != 0 {
            let tz = bits.trailing_zeros();
            let mut low = 0u64;
            for (pos, b) in (u64::from(k) * u64::from(l)..).zip(0..l) {
                if ((lows[(pos >> 3) as usize] >> (pos & 7)) & 1) != 0 {
                    low |= 1u64 << b;
                }
            }
            let high_bit = (byte_idx as u64) * 8 + u64::from(tz);
            if high_bit < u64::from(k) {
                return false;
            }
            let v = ((high_bit - u64::from(k)) << l) | low;
            if k > 0 {
                if v <= prev {
                    return false;
                }
            } else if v != 0 {
                return false;
            }
            prev = v;
            bits &= bits - 1;
            k += 1;
        }
    }
    k == cnt && prev == u - 1
}

/// Exhaustive posting blob validator (`sift_blob_check` in `src/bm25/blob.c`).
pub fn check_blob(blob: &[u8]) -> Result<(), SiftError> {
    let corrupt = |m: &str| {
        Err(SiftError::CorruptData {
            msg: m.to_owned(),
            detail: String::new(),
        })
    };
    if blob.len() < 4 || ((blob[0] >> 4) & !(SIFT_F_TF | SIFT_F_POFF64)) != 0 {
        return corrupt("blob header is invalid");
    }
    let kind = blob[0] & 0x0F;
    let wtf = ((blob[0] >> 4) & SIFT_F_TF) != 0;
    let p64 = ((blob[0] >> 4) & SIFT_F_POFF64) != 0;
    if kind == SIFT_BLOB_LIST {
        if p64 {
            return corrupt("blob header is invalid");
        }
        let ob = blob[1];
        if ob > SIFT_LIST_OB_MAX {
            return corrupt("LIST offset bits out of range");
        }
        let lim = 1u64 << (32 + u32::from(ob));
        let Some((n, used)) = get_varint_n(&blob[2..]) else {
            return corrupt("LIST header overruns the blob");
        };
        if n == 0 || n > u64::from(u32::MAX) {
            return corrupt("LIST header overruns the blob");
        }
        let mut pos = 2 + used;
        if wtf {
            if pos >= blob.len() {
                return corrupt("LIST header overruns the blob");
            }
            pos += 1;
        }
        let mut prev = 0u64;
        let mut i = 0u64;
        while i < n {
            let cnt = (n - i).min(SIFT_LIST_BLOCK as u64) as u32;
            let Some((d, u1_off)) = get_varint_n(&blob[pos..]) else {
                return corrupt("LIST block header overruns the blob");
            };
            pos += u1_off;
            let Some((u1, u2_off)) = get_varint_n(&blob[pos..]) else {
                return corrupt("LIST block header overruns the blob");
            };
            pos += u2_off;
            if d >= lim
                || u1 >= lim
                || u1 + 1 < u64::from(cnt)
                || prev.saturating_add(d).saturating_add(u1) >= lim
                || (i > 0 && d == 0)
            {
                return corrupt("LIST block range is out of bounds");
            }
            let l = ef_l(u1 + 1, cnt);
            let lows_len = ef_lows(cnt, l);
            let highs_len = ef_highs(u1 + 1, cnt, l);
            if blob.len() - pos < lows_len + highs_len {
                return corrupt("LIST block overruns the blob");
            }
            let lows = &blob[pos..pos + lows_len];
            let highs = &blob[pos + lows_len..pos + lows_len + highs_len];
            if popcount(highs) != u64::from(cnt) {
                return corrupt("LIST block high bits do not count its postings");
            }
            if !ef_block_ok(lows, highs, u1 + 1, cnt, l) {
                return corrupt("LIST block postings are not strictly increasing");
            }
            pos += lows_len + highs_len;
            prev += d + u1;
            i += u64::from(cnt);
        }
        if wtf && blob.len() - pos < (n as usize).div_ceil(2) {
            return corrupt("LIST tf stream overruns the blob");
        }
        Ok(())
    } else if kind == SIFT_BLOB_GROUPED {
        if blob.len() < 12 {
            return corrupt("GROUPED header overruns the blob");
        }
        let n = u32::from_le_bytes([blob[4], blob[5], blob[6], blob[7]]);
        let ng = u32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]);
        if n == 0 || ng == 0 || ng > n {
            return corrupt("GROUPED group count is out of range");
        }
        let tables = grouped_table_bytes(ng, p64);
        if tables > blob.len() {
            return corrupt("GROUPED tables overrun the blob");
        }
        let layout = crate::bitmap::GroupedTableLayout::new(ng, p64);
        let (key_off, base_off) = (layout.key_off, layout.base_off);
        let read_u32 = |o: usize| u32_at(blob, o);
        let read_poff = |idx: usize| layout.read_poff(blob, idx);
        let plen = read_poff(ng as usize);
        if plen > (blob.len() - tables) as u64 {
            return corrupt("GROUPED payload overruns the blob");
        }
        if wtf
            && (blob.len() - tables - plen as usize) < 9 * (ng as usize) + (n as usize).div_ceil(2)
        {
            return corrupt("GROUPED payload overruns the blob");
        }
        if read_poff(0) != 0
            || read_u32(base_off) != 0
            || read_u32(base_off + 4 * (ng as usize)) != n
        {
            return corrupt("GROUPED offsets do not start at zero and end at the count");
        }
        let payload = &blob[tables..];
        let mut prev_gid = 0u32;
        for g in 0..ng as usize {
            let k = read_u32(key_off + 4 * g);
            let gid = k >> 8;
            if g > 0 && gid <= prev_gid {
                return corrupt("GROUPED groups are out of order");
            }
            prev_gid = gid;
            let ctype = (k & 0xFF) as u8;
            let packed = ctype >= PACKED_TYPE;
            let w = if packed {
                packed_w_of(ctype)
            } else {
                usize::from(ctype & 0x7F)
            };
            if !group_width_ok(w) {
                return corrupt("GROUPED group width is invalid");
            }
            let lo = read_poff(g);
            let hi = read_poff(g + 1);
            let b0 = read_u32(base_off + 4 * g);
            let b1 = read_u32(base_off + 4 * (g + 1));
            if lo > hi || hi > plen || hi - lo > u64::from(u32::MAX) || b1 <= b0 || b1 > n {
                return corrupt("GROUPED group extents are out of order");
            }
            let cnt = b1 - b0;
            let gp = &payload[lo as usize..hi as usize];
            if packed {
                check_packed(gp, cnt, w)?;
            } else if (ctype & 0x80) != 0 {
                let es = if w <= 32 { 2usize } else { 4usize };
                if gp.len() != (cnt as usize) * es {
                    return corrupt("GROUPED array group has the wrong size");
                }
                let mut prev_e = 0u32;
                for i in 0..cnt as usize {
                    let e = if es == 2 {
                        u32::from(u16::from_le_bytes([gp[2 * i], gp[2 * i + 1]]))
                    } else {
                        u32::from_le_bytes([gp[4 * i], gp[4 * i + 1], gp[4 * i + 2], gp[4 * i + 3]])
                    };
                    let (pg, o) = if es == 2 {
                        (e >> 8, e & 0xFF)
                    } else {
                        (e >> 16, e & 0xFFFF)
                    };
                    if (o as usize) >= 8 * w || (pg as usize) >= SIFT_GROUP_PAGES {
                        return corrupt("GROUPED array entry lies outside its page bitmap");
                    }
                    if i > 0 && e <= prev_e {
                        return corrupt("GROUPED array entries are not strictly increasing");
                    }
                    prev_e = e;
                }
            } else {
                if gp.len() < 32 {
                    return corrupt("GROUPED bitmap group is shorter than its page mask");
                }
                let np = popcount(&gp[..32]) as usize;
                if gp.len() - 32 != np * w {
                    return corrupt("GROUPED bitmap group does not match its page mask");
                }
                let mut bits = 0u64;
                for row in gp[32..].chunks_exact(w) {
                    let c = popcount(row);
                    if c == 0 {
                        return corrupt("GROUPED bitmap group has an empty page");
                    }
                    bits += c;
                }
                if bits != u64::from(cnt) {
                    return corrupt("GROUPED bitmap group does not hold its posting count");
                }
            }
        }
        Ok(())
    } else {
        corrupt("blob kind is unknown")
    }
}

fn check_packed(p: &[u8], n: u32, w: usize) -> Result<(), SiftError> {
    let corrupt = |m: &str| Err(SiftError::corrupt_data(m));
    if p.len() < 33 {
        return corrupt("GROUPED packed group has the wrong size");
    }
    let ob = u32::from(p[0]);
    if ob == 0 || (ob as usize) > 8 * w || ob > 16 || p.len() != packed_bytes(n, ob) {
        return corrupt("GROUPED packed group has the wrong size");
    }
    let offs_len = ((n as u64) * (ob as u64)).div_ceil(8) as usize;
    let offs = &p[33..33 + offs_len];
    let last = &p[33 + offs_len..];
    let pages = popcount(&p[1..33]) as u32;
    let last_idx = (n - 1) as usize;
    if ((last[last_idx >> 3] >> (last_idx & 7)) & 1) == 0 {
        return corrupt("GROUPED packed group does not end a page with its last posting");
    }
    let mut np = 0u32;
    for i in 0..n as usize {
        np += u32::from((last[i >> 3] >> (i & 7)) & 1);
    }
    if np != pages {
        return corrupt("GROUPED packed group does not match its page mask");
    }
    let mut k = false;
    let mut prev = 0u32;
    for i in 0..n as usize {
        let mut v = 0u32;
        for (bit, b) in ((i as u64) * u64::from(ob)..).zip(0..ob) {
            if ((offs[(bit >> 3) as usize] >> (bit & 7)) & 1) != 0 {
                v |= 1u32 << b;
            }
        }
        if (v as usize) >= 8 * w || (k && v <= prev) {
            return corrupt(
                "GROUPED packed offsets are outside their page bitmap or not ascending",
            );
        }
        prev = v;
        k = ((last[i >> 3] >> (i & 7)) & 1) == 0;
    }
    Ok(())
}

/// Decodes a `GROUPED` group payload (`BITMAP`, `ARRAY`, or `PACKED`) into a [`SiftGrp`].
pub fn decode_group_payload(
    gid: u32,
    ctype: u8,
    base: u32,
    n: u32,
    payload: &[u8],
) -> Result<SiftGrp, SiftError> {
    let packed = ctype >= PACKED_TYPE;
    let w = if packed {
        packed_w_of(ctype)
    } else {
        usize::from(ctype & 0x7F)
    };
    if !group_width_ok(w) {
        return Err(SiftError::CorruptData {
            msg: format!("invalid group width {w}"),
            detail: String::new(),
        });
    }
    if packed {
        check_packed(payload, n, w)?;
        let ob = u32::from(payload[0]);
        let pages = crate::bitmap::read_pages4(&payload[1..33]);
        let np = pages_count(&pages) as usize;
        let mut off = vec![0u8; np * w];
        let offs_len = ((n as u64) * (ob as u64)).div_ceil(8) as usize;
        let offs = &payload[33..33 + offs_len];
        let last = &payload[33 + offs_len..];
        let omask = (1u64 << ob) - 1;
        let mut k = 0usize;
        let mut row_idx = 0usize;
        for &pw in &pages {
            let mut m = pw;
            while m != 0 {
                let row = &mut off[row_idx * w..(row_idx + 1) * w];
                loop {
                    let bit = (k as u64) * u64::from(ob);
                    let o =
                        ((ld_upto8(&offs[(bit >> 3) as usize..]) >> (bit & 7)) & omask) as usize;
                    row[o >> 3] |= 1u8 << (o & 7);
                    let is_end = ((last[k >> 3] >> (k & 7)) & 1) != 0;
                    k += 1;
                    if is_end || k >= n as usize {
                        break;
                    }
                }
                row_idx += 1;
                m &= m - 1;
            }
        }
        return Ok(SiftGrp {
            gid,
            w,
            base,
            n,
            pages,
            off,
        });
    }
    if (ctype & 0x80) == 0 {
        if payload.len() < 32 {
            return Err(SiftError::CorruptData {
                msg: "GROUPED bitmap group shorter than page mask".to_owned(),
                detail: String::new(),
            });
        }
        let pages = crate::bitmap::read_pages4(&payload[..32]);
        let np = pages_count(&pages) as usize;
        if payload.len() - 32 != np * w {
            return Err(SiftError::CorruptData {
                msg: "GROUPED bitmap group does not match its page mask".to_owned(),
                detail: String::new(),
            });
        }
        return Ok(SiftGrp {
            gid,
            w,
            base,
            n,
            pages,
            off: payload[32..].to_vec(),
        });
    }

    // ARRAY
    let es = if w <= 32 { 2usize } else { 4usize };
    if payload.len() != (n as usize) * es {
        return Err(SiftError::CorruptData {
            msg: "GROUPED array group has the wrong size".to_owned(),
            detail: String::new(),
        });
    }
    let mut pages = [0u64; 4];
    let mut off = Vec::new();
    let mut last_pg = u32::MAX;
    let mut row_start = 0usize;
    for k in 0..n as usize {
        let e = if es == 2 {
            u32::from(u16::from_le_bytes([payload[2 * k], payload[2 * k + 1]]))
        } else {
            u32::from_le_bytes([
                payload[4 * k],
                payload[4 * k + 1],
                payload[4 * k + 2],
                payload[4 * k + 3],
            ])
        };
        let (pg, o) = if es == 2 {
            (e >> 8, (e & 0xFF) as usize)
        } else {
            (e >> 16, (e & 0xFFFF) as usize)
        };
        if (pg as usize) >= SIFT_GROUP_PAGES || o >= 8 * w {
            return Err(SiftError::CorruptData {
                msg: "GROUPED array entry outside page bitmap".to_owned(),
                detail: String::new(),
            });
        }
        if pg != last_pg {
            if last_pg != u32::MAX && pg < last_pg {
                return Err(SiftError::CorruptData {
                    msg: "postings of a group are not in page order".to_owned(),
                    detail: String::new(),
                });
            }
            row_start = off.len();
            off.resize(row_start + w, 0);
            last_pg = pg;
            pages[(pg >> 6) as usize] |= 1u64 << (pg & 63);
        }
        off[row_start + (o >> 3)] |= 1u8 << (o & 7);
    }
    Ok(SiftGrp {
        gid,
        w,
        base,
        n,
        pages,
        off,
    })
}

/// Decodes all TIDs from a `LIST` or `GROUPED` blob in ascending order.
pub fn decode_blob_tids(blob: &[u8]) -> Result<Vec<SiftTid>, SiftError> {
    if blob.is_empty() {
        return Ok(Vec::new());
    }
    match blob_kind(blob) {
        SIFT_BLOB_LIST => decode_keylist(blob),
        SIFT_BLOB_GROUPED => {
            check_blob(blob)?;
            let ng = u32_at(blob, 8);
            let wide = ((blob[0] >> 4) & SIFT_F_POFF64) != 0;
            let layout = crate::bitmap::GroupedTableLayout::new(ng, wide);
            let payload = &blob[grouped_table_bytes(ng, wide)..];
            let mut out = Vec::new();
            for i in 0..ng as usize {
                let key = u32_at(blob, layout.key_off + 4 * i);
                let base = u32_at(blob, layout.base_off + 4 * i);
                let end = u32_at(blob, layout.base_off + 4 * (i + 1));
                let lo = layout.read_poff(blob, i) as usize;
                let hi = layout.read_poff(blob, i + 1) as usize;
                let group =
                    decode_group_payload(key >> 8, key as u8, base, end - base, &payload[lo..hi])?;
                grp_tids(&group, None, &mut out);
            }
            Ok(out)
        }
        _ => Err(SiftError::CorruptData {
            msg: "unknown blob kind".to_owned(),
            detail: String::new(),
        }),
    }
}

/// Decodes all TIDs of a `LIST` blob (`sift_keylist_decode`).
pub fn decode_keylist(blob: &[u8]) -> Result<Vec<SiftTid>, SiftError> {
    if blob.len() < 3 || blob_kind(blob) != SIFT_BLOB_LIST || blob[1] > SIFT_LIST_OB_MAX {
        return Err(SiftError::CorruptData {
            msg: "LIST blob header is invalid".to_owned(),
            detail: String::new(),
        });
    }
    let ob = u32::from(blob[1]);
    let lim = 1u64 << (32 + ob);
    let wtf = ((blob[0] >> 4) & SIFT_F_TF) != 0;
    let (n64, used) = get_varint_n(&blob[2..]).ok_or_else(|| SiftError::CorruptData {
        msg: "LIST header overruns the blob".to_owned(),
        detail: String::new(),
    })?;
    let n = u32::try_from(n64).map_err(|_| SiftError::CorruptData {
        msg: "LIST count exceeds u32".to_owned(),
        detail: String::new(),
    })?;
    let mut pos = 2 + used;
    if wtf {
        if pos >= blob.len() {
            return Err(SiftError::CorruptData {
                msg: "LIST header overruns the blob".to_owned(),
                detail: String::new(),
            });
        }
        pos += 1;
    }
    let mut out = Vec::with_capacity(n as usize);
    let mut prev = 0u64;
    let mut i = 0u32;
    while i < n {
        let cnt = (n - i).min(SIFT_LIST_BLOCK as u32);
        let (d, dlen) = get_varint_n(&blob[pos..]).ok_or_else(|| SiftError::CorruptData {
            msg: "LIST block header overruns the blob".to_owned(),
            detail: String::new(),
        })?;
        pos += dlen;
        let (u1, ulen) = get_varint_n(&blob[pos..]).ok_or_else(|| SiftError::CorruptData {
            msg: "LIST block header overruns the blob".to_owned(),
            detail: String::new(),
        })?;
        pos += ulen;
        let x0 = prev.saturating_add(d);
        if u1 + 1 < u64::from(cnt) || x0.saturating_add(u1) >= lim {
            return Err(SiftError::CorruptData {
                msg: "LIST block header is out of bounds".to_owned(),
                detail: String::new(),
            });
        }
        let u = u1 + 1;
        let l = ef_l(u, cnt);
        let lows_len = ef_lows(cnt, l);
        let highs_len = ef_highs(u, cnt, l);
        if blob.len() - pos < lows_len + highs_len {
            return Err(SiftError::CorruptData {
                msg: "LIST block overruns the blob".to_owned(),
                detail: String::new(),
            });
        }
        ef_decode(
            x0,
            cnt,
            l,
            ob,
            &blob[pos..pos + lows_len],
            &blob[pos + lows_len..pos + lows_len + highs_len],
            &mut out,
        )?;
        pos += lows_len + highs_len;
        prev = x0 + u - 1;
        i += cnt;
    }
    Ok(out)
}
