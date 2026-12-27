use crate::{SiftPosBlk, SiftPosBytes};
use core::slice;
use sift_abi::varint::put_varint;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::posting::posblk::{SIFT_POS_EVERY, br_get, br_load64, br_unary, posblk_put};
use sift_bm25::varint::get_varint_u32;
use sift_host::SiftError;
const BLK_WIDTH_MASK: u8 = 0x3F;
const BLK_MULTI: u8 = 0x40;
use crate::consts::BLK_RAW;
const RICE_BITS: usize = 4;
#[inline]
fn leb_unchecked(p: &mut usize, src: &[u8]) -> u32 {
    if let Some((v, used)) = get_varint_u32(&src[*p..]) {
        *p += used;
        v
    } else {
        *p = src.len();
        0
    }
}
pub unsafe fn sift_posblk_open(bk: *mut SiftPosBlk, b: *const u8, len: u32, k: u32) -> bool {
    if bk.is_null() || b.is_null() || len < 1 || k == 0 || (k as usize) > SIFT_POS_EVERY {
        return false;
    }
    let (ku, nbits) = (k as usize, u64::from(len) * 8);
    let (bytes, out) = unsafe { (slice::from_raw_parts(b, len as usize), &mut *bk) };
    if (bytes[0] & BLK_RAW) != 0 {
        if bytes[0] != BLK_RAW {
            return false;
        }
        out.b = b;
        out.nbits = nbits;
        out.k = k;
        out.wf = 0;
        out.multi = 0;
        out.uck_valid = 0;
        let mut q = 1usize;
        for i in 0..ku {
            out.gofs[i] = q as u64;
            let Some((v, u)) = get_varint_u32(&bytes[q..]) else {
                return false;
            };
            q += u;
            let mut cnt = 1u32;
            if (v & 1) != 0 {
                let Some((n2, u2)) = get_varint_u32(&bytes[q..]) else {
                    return false;
                };
                q += u2;
                if u64::from(n2) + 1 > (bytes.len() - q) as u64 {
                    return false;
                }
                cnt = n2 + 2;
                for _ in 1..cnt {
                    let Some((_, ug)) = get_varint_u32(&bytes[q..]) else {
                        return false;
                    };
                    q += ug;
                }
            }
            out.cnt[i] = cnt;
        }
        out.gofs[ku] = q as u64;
        out.end_bp = nbits;
        return q == bytes.len();
    }
    let wf = u32::from(bytes[0] & BLK_WIDTH_MASK);
    if wf > 32 {
        return false;
    }
    out.b = b;
    out.nbits = nbits;
    out.k = k;
    out.wf = wf;
    out.uck_valid = 0;
    let mut bp = 8u64;
    let has_multi = (bytes[0] & BLK_MULTI) != 0;
    let multi = if has_multi {
        let m = br_get(bytes, bp, ku) as u32;
        bp += u64::from(k);
        m
    } else {
        0
    };
    out.multi = multi;
    out.first_bp = bp;
    bp += u64::from(k) * u64::from(wf);
    out.end_bp = bp;
    if bp > nbits || has_multi != (multi != 0) {
        return false;
    }
    if multi != 0 {
        if bp + (RICE_BITS as u64) > nbits {
            return false;
        }
        out.kr = br_get(bytes, bp, RICE_BITS) as u32;
        bp += RICE_BITS as u64;
        let mut gaps = 0u64;
        for i in 0..ku {
            out.gofs[i] = gaps;
            out.cnt[i] = 1;
            if ((multi >> i) & 1) == 0 {
                continue;
            }
            let Some(nb) = br_unary(bytes, &mut bp, nbits) else {
                return false;
            };
            if nb > 31 {
                return false;
            }
            let x = (1u32 << nb) | (br_get(bytes, bp, nb as usize) as u32);
            bp += u64::from(nb);
            if bp > nbits || u64::from(x) > nbits || x == u32::MAX {
                return false;
            }
            out.cnt[i] = x + 1;
            gaps += u64::from(x);
        }
        out.gofs[ku] = gaps;
        out.rb = bp;
        out.ub = bp + gaps * u64::from(out.kr);
        out.upos = out.ub;
        out.ug = 0;
        if out.ub + gaps > nbits {
            return false;
        }
    } else {
        for i in 0..ku {
            out.cnt[i] = 1;
        }
        out.gofs.fill(0);
    }
    true
}
fn unary_seek_in_place(bk: &mut SiftPosBlk, bytes: &[u8], g: u64) -> bool {
    if g < bk.ug {
        bk.upos = bk.ub;
        bk.ug = 0;
        for c in (0..4).rev() {
            if ((bk.uck_valid >> c) & 1) != 0 && bk.uck_g[c] <= g {
                bk.upos = bk.uck_pos[c];
                bk.ug = bk.uck_g[c];
                break;
            }
        }
    }
    let mut skip = g - bk.ug;
    bk.ug = g;
    while skip > 0 {
        if bk.upos >= bk.nbits {
            return false;
        }
        let sh = bk.upos & 7;
        let mut x = br_load64(bytes, (bk.upos >> 3) as usize) >> sh;
        let c = u64::from(swar_popcount64(x));
        if c < skip {
            skip -= c;
            bk.upos += 64 - sh;
            continue;
        }
        while skip > 1 {
            x &= x - 1;
            skip -= 1;
        }
        bk.upos += u64::from(x.trailing_zeros()) + 1;
        skip = 0;
    }
    bk.upos <= bk.nbits
}
#[inline]
const fn swar_popcount64(mut x: u64) -> u32 {
    x -= (x >> 1) & 0x5555_5555_5555_5555;
    x = (x & 0x3333_3333_3333_3333) + ((x >> 2) & 0x3333_3333_3333_3333);
    (((x + (x >> 4)) & 0x0F0F_0F0F_0F0F_0F0F).wrapping_mul(0x0101_0101_0101_0101) >> 56) as u32
}
#[inline]
fn next_gap_in_place(bk: &mut SiftPosBlk, bytes: &[u8], rbp: &mut u64) -> Option<u32> {
    let x = br_load64(bytes, (bk.upos >> 3) as usize) >> (bk.upos & 7);
    let q = if x != 0 {
        let z = x.trailing_zeros();
        bk.upos += u64::from(z) + 1;
        z
    } else {
        br_unary(bytes, &mut bk.upos, bk.nbits)?
    };
    let rem = br_get(bytes, *rbp, bk.kr as usize) as u32;
    *rbp += u64::from(bk.kr);
    if bk.upos <= bk.nbits {
        Some((q << bk.kr) | rem)
    } else {
        None
    }
}
pub unsafe extern "C" fn sift_posblk_get(bk: *mut SiftPosBlk, i: u32, v: *mut u32) -> bool {
    unsafe {
        if bk.is_null() || v.is_null() {
            return false;
        }
        let bk = &mut *bk;
        let idx = i as usize;
        if idx >= bk.k as usize || bk.b.is_null() {
            return false;
        }
        let byte_len = (bk.nbits / 8) as usize;
        let bytes = slice::from_raw_parts(bk.b, byte_len);
        let n = bk.cnt[idx] as usize;
        let out = slice::from_raw_parts_mut(v, n);
        if (bytes[0] & BLK_RAW) != 0 {
            let mut q = bk.gofs[idx] as usize;
            let mut pos = leb_unchecked(&mut q, bytes) >> 1;
            out[0] = pos;
            if n > 1 {
                let _ = leb_unchecked(&mut q, bytes);
                for slot in out.iter_mut().skip(1) {
                    pos = pos.wrapping_add(leb_unchecked(&mut q, bytes) + 1);
                    *slot = pos;
                }
            }
            return true;
        }
        let mut pos = br_get(
            bytes,
            bk.first_bp + u64::from(i) * u64::from(bk.wf),
            bk.wf as usize,
        ) as u32;
        out[0] = pos;
        if n == 1 {
            return true;
        }
        if !unary_seek_in_place(bk, bytes, bk.gofs[idx]) {
            return false;
        }
        if (i & 7) == 0 {
            let c = (i >> 3) as usize;
            bk.uck_g[c] = bk.ug;
            bk.uck_pos[c] = bk.upos;
            bk.uck_valid |= 1u8 << c;
        }
        let mut rbp = bk.rb + bk.gofs[idx] * u64::from(bk.kr);
        for slot in out.iter_mut().skip(1) {
            let Some(g) = next_gap_in_place(bk, bytes, &mut rbp) else {
                return false;
            };
            pos = pos.wrapping_add(g + 1);
            *slot = pos;
        }
        bk.ug += (n - 1) as u64;
        true
    }
}
pub unsafe extern "C" fn sift_rs_posblk_encode(
    p: *const u8,
    len: usize,
    k: u32,
    out_vec: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            if p.is_null() || out_vec.is_null() || out_len.is_null() || out_cap.is_null() {
                return Err(SiftError::InvalidParam {
                    msg: "sift_rs_posblk_encode: null pointer".to_owned(),
                });
            }
            let raw = slice::from_raw_parts(p, len);
            let mut buf = Vec::with_capacity(len.min(4096) + 16);
            posblk_put(raw, k as usize, &mut buf)?;
            let blen = buf.len();
            let bcap = buf.capacity();
            let bptr = buf.as_mut_ptr();
            core::mem::forget(buf);
            *out_vec = bptr;
            *out_len = blen;
            *out_cap = bcap;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe extern "C" fn sift_rs_vec_u8_free(ptr: *mut u8, len: usize, cap: usize) {
    if !ptr.is_null() {
        let _ = unsafe { Vec::from_raw_parts(ptr, len, cap) };
    }
}
pub unsafe extern "C" fn sift_rs_posblk_record_vec(
    bk: *mut SiftPosBlk,
    i: u32,
    out_vec: *mut *mut u8,
    out_len: *mut usize,
    out_cap: *mut usize,
) -> bool {
    unsafe {
        if bk.is_null() || out_vec.is_null() || out_len.is_null() || out_cap.is_null() {
            return false;
        }
        let bk = &mut *bk;
        let idx = i as usize;
        if idx >= bk.k as usize || bk.b.is_null() {
            return false;
        }
        let byte_len = (bk.nbits / 8) as usize;
        let bytes = slice::from_raw_parts(bk.b, byte_len);
        let mut rec = Vec::new();
        if (bytes[0] & BLK_RAW) != 0 {
            let start = bk.gofs[idx] as usize;
            let end = bk.gofs[idx + 1] as usize;
            if end > bytes.len() || start > end {
                return false;
            }
            rec.extend_from_slice(&bytes[start..end]);
        } else {
            let n = bk.cnt[idx];
            let first = br_get(
                bytes,
                bk.first_bp + u64::from(i) * u64::from(bk.wf),
                bk.wf as usize,
            );
            put_varint(&mut rec, (first << 1) | u64::from(n > 1));
            if n > 1 {
                if !unary_seek_in_place(bk, bytes, bk.gofs[idx]) {
                    return false;
                }
                put_varint(&mut rec, u64::from(n - 2));
                let mut rbp = bk.rb + bk.gofs[idx] * u64::from(bk.kr);
                for _ in 1..n {
                    let Some(g) = next_gap_in_place(bk, bytes, &mut rbp) else {
                        return false;
                    };
                    if g < 0x80 {
                        rec.push(g as u8);
                    } else {
                        put_varint(&mut rec, u64::from(g));
                    }
                }
                bk.ug += u64::from(n - 1);
            }
            if i + 1 == bk.k {
                if bk.multi != 0 && !unary_seek_in_place(bk, bytes, bk.gofs[bk.k as usize]) {
                    return false;
                }
                let end_bits = if bk.multi != 0 { bk.upos } else { bk.end_bp };
                if end_bits.div_ceil(8) != bk.nbits / 8 {
                    return false;
                }
            }
        }
        let rlen = rec.len();
        let rcap = rec.capacity();
        let rptr = rec.as_mut_ptr();
        core::mem::forget(rec);
        *out_vec = rptr;
        *out_len = rlen;
        *out_cap = rcap;
        true
    }
}
const _: () = {
    assert!(core::mem::size_of::<SiftPosBytes>() == 4 * core::mem::size_of::<usize>());
};
