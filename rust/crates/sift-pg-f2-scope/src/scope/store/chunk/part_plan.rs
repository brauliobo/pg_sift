//! Live Rust FFI implementation replacing `src/col/f2/scope/chunk_part.c`.
//!
//! Splits HOT and COLD streams along exact section and key-range boundaries,
//! keeping descriptor footers in dedicated chunks outside payload ranges so
//! touching 1 key leaves >= 90% of compressed chunks byte-identical.

use core::ptr;

use sift_f2_scope_store::chunk_wire::{SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_CTREE_MAX_CHUNKS};
use sift_host::SiftError;

use crate::scope::store::CSiftScopeSection;
use crate::scope::store::SEC_SCOPE_DAYBLOCKS;
use crate::scope::store::SEC_SCOPE_EXCL;
use crate::scope::store::SEC_SCOPE_L0_SLICE;
use crate::scope::store::SEC_SCOPE_L1;
use crate::scope::store::SEC_SCOPE_L2;
use crate::scope::store::SEC_SCOPE_L2_YEAR;
use crate::scope::store::SEC_SCOPE_MONTHMAP;
use crate::scope::store::SEC_SCOPE_TOPK;
use crate::scope::store::SIFT_L1_REL_OFF;
use crate::scope::store::SIFT_L2_HAS_MONTHMAP;
use crate::scope::store::SIFT_L2_HAS_TOPK;
use crate::scope::store::SIFT_L2_REL_OFF;
use crate::scope::store::SIFT_PAGE_PAYLOAD;
use crate::scope::store::SIFT_SEC_FOOTER_OFF64;

use crate::f2::consts::L1_NODE_SIZE;
pub(crate) use crate::f2::consts::L2_ROOT_SIZE;
const YEAR_CELL_SIZE: u32 = 24;
const DAYBLOCK_ENTRY_SIZE: u32 = 32;
const EXCL_KEY_SIZE: u32 = 64;

/// Exact C ABI layout of `SiftScopeSecEntry` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeSecEntry {
    pub tag: u16,
    pub flags: u16,
    pub pad: u32,
    pub off: u64,
    pub len: u64,
}

/// Exact C ABI layout of `ScopeKeyLayout` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeKeyLayout {
    pub obj: *const CSiftScopeSection,
    pub nkeys: u32,
    pub pad0: u32,
    pub l2_roots_base: u64,
    pub l1_descs_base: u64,
    pub l1_hi_base: u64,
    pub l1_nnodes: u32,
    pub l1_off64: bool,
    pub pad1: [u8; 3],
}

/// Exact C ABI layout of `ScopeStreamSeg` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeStreamSeg {
    pub off: u64,
    pub len: u64,
    pub k0: u32,
    pub k1: u32,
    pub has_keys: bool,
    pub pad0: u8,
    pub reused: u16,
    pub pad1: u32,
}

pub(crate) use crate::scope::store::dj_rt::sift_f2b_hook_preserve_check;

#[inline]
pub(crate) fn ceil_div_u64(a: u64, b: u64) -> u64 {
    if a == 0 { 0 } else { (a - 1) / b + 1 }
}

#[inline]
pub(crate) fn le_u32(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
pub(crate) fn le_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

#[inline]
pub(crate) fn le_i64(b: &[u8], off: usize) -> i64 {
    i64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

pub(crate) fn raw_read(
    obj: *const CSiftScopeSection,
    off: u64,
    dst: &mut [u8],
) -> Result<(), SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        if dst.is_empty() {
            return Ok(());
        }
        let sec = &*obj;
        if !sec.p.is_null() {
            ptr::copy_nonoverlapping(sec.p.add(off as usize), dst.as_mut_ptr(), dst.len());

            return Ok(());
        }
        crate::scope::store::section_read_bytes(obj, off, dst)
    }
}

pub(crate) fn read_footer_meta_inner(
    obj: *const CSiftScopeSection,
    e: CSiftScopeSecEntry,
    rec_size: u32,
) -> Result<Option<(u32, u64, u64, bool)>, SiftError> {
    if e.len < 16 {
        return Ok(None);
    }
    let mut tail = [0u8; 16];
    raw_read(obj, e.off + e.len - 16, &mut tail)?;
    let nrec = le_u32(&tail, 0);
    let flags = le_u32(&tail, 4);
    let pool = le_u64(&tail, 8);
    let off64 = (flags & SIFT_SEC_FOOTER_OFF64) != 0;
    let extra = if off64 { u64::from(nrec) * 4 } else { 0 };
    let rbytes = u64::from(nrec) * u64::from(rec_size);
    if rbytes > e.len - 16 || extra > e.len - 16 - rbytes || pool > e.len - 16 - extra - rbytes {
        return Ok(None);
    }
    let recs_off = e.off + e.len - 16 - extra - rbytes;
    Ok(Some((nrec, recs_off, pool, off64)))
}

#[derive(Copy, Clone, Default)]
pub(crate) struct SecPlan {
    pub(crate) sec: CSiftScopeSecEntry,
    pub(crate) span_end: u64,
    pub(crate) payload_len: u64,
    pub(crate) footer_len: u64,
    pub(crate) recs_off: u64,
    pub(crate) nrec: u32,
    pub(crate) key_split: bool,
    pub(crate) has_footer: bool,
    pub(crate) chunks: u32,
    pub(crate) footer_chunks: u32,
    pub(crate) bin_first: u32,
    pub(crate) nbins: u32,
}

#[derive(Copy, Clone, Default)]
pub(crate) struct KeyBin {
    pub(crate) k0: u32,
    pub(crate) k1: u32,
    pub(crate) b0: u64,
    pub(crate) b1: u64,
    pub(crate) slots: u32,
    pub(crate) oversize_key: bool,
}

#[derive(Copy, Clone)]
pub(crate) enum SlotTarget {
    Bin(usize),
    SecFooter(usize),
    SecWhole(usize),
}

#[derive(Copy, Clone)]
pub(crate) struct PlanItem {
    pub(crate) bytes: u64,
    pub(crate) target: SlotTarget,
    pub(crate) max_slots: u32,
}

fn key_off_in_sec(kl: &CScopeKeyLayout, sp: &SecPlan, key_ord: u32) -> Result<u64, SiftError> {
    if key_ord == 0 {
        return Ok(0);
    }
    if key_ord >= kl.nkeys {
        return Ok(sp.payload_len);
    }
    match sp.sec.tag {
        SEC_SCOPE_L2 => {
            let mut r = [0u8; L2_ROOT_SIZE as usize];
            raw_read(
                kl.obj,
                kl.l2_roots_base + u64::from(key_ord) * u64::from(L2_ROOT_SIZE),
                &mut r,
            )?;
            let flags = le_u32(&r, 28);
            let all_cube_off = le_u32(&r, 48);
            let res1_1 = le_u64(&r, 96);
            let base = if (flags & SIFT_L2_REL_OFF) != 0 {
                ((res1_1 >> 32) << 32) | u64::from(all_cube_off)
            } else {
                u64::from(all_cube_off)
            };
            Ok(base.min(sp.payload_len))
        }
        SEC_SCOPE_L1 | SEC_SCOPE_TOPK | SEC_SCOPE_MONTHMAP => {
            for k in key_ord..kl.nkeys {
                let mut r = [0u8; L2_ROOT_SIZE as usize];
                raw_read(
                    kl.obj,
                    kl.l2_roots_base + u64::from(k) * u64::from(L2_ROOT_SIZE),
                    &mut r,
                )?;
                let found = match sp.sec.tag {
                    SEC_SCOPE_L1 => {
                        let (l1_first, l1_count) = (le_u32(&r, 20), le_u32(&r, 24));
                        if l1_count > 0 && l1_first < kl.l1_nnodes {
                            let mut nd = [0u8; L1_NODE_SIZE as usize];
                            raw_read(
                                kl.obj,
                                kl.l1_descs_base + u64::from(l1_first) * u64::from(L1_NODE_SIZE),
                                &mut nd,
                            )?;
                            let (node_id, nd_flags, ref_off) =
                                (le_u32(&nd, 0), le_u32(&nd, 12), le_u32(&nd, 56));
                            Some(if (nd_flags & SIFT_L1_REL_OFF) != 0 && kl.l1_off64 {
                                let mut hi_b = [0u8; 4];
                                raw_read(
                                    kl.obj,
                                    kl.l1_hi_base + u64::from(node_id) * 4,
                                    &mut hi_b,
                                )?;
                                (u64::from(le_u32(&hi_b, 0)) << 32) | u64::from(ref_off)
                            } else {
                                u64::from(ref_off)
                            })
                        } else {
                            None
                        }
                    }
                    SEC_SCOPE_TOPK => ((le_u32(&r, 28) & SIFT_L2_HAS_TOPK) != 0)
                        .then(|| (u64::from(le_u32(&r, 76)) << 32) | u64::from(le_u32(&r, 64))),
                    _ => ((le_u32(&r, 28) & SIFT_L2_HAS_MONTHMAP) != 0).then(|| {
                        ((le_u64(&r, 96) & 0xFFFF_FFFF) << 32) | u64::from(le_u32(&r, 68))
                    }),
                };
                if let Some(off) = found {
                    return Ok(off.min(sp.payload_len));
                }
            }
            Ok(sp.payload_len)
        }
        SEC_SCOPE_L2_YEAR | SEC_SCOPE_DAYBLOCKS | SEC_SCOPE_EXCL => {
            let (rec_sz, off_field) = match sp.sec.tag {
                SEC_SCOPE_L2_YEAR => (YEAR_CELL_SIZE as usize, 8usize),
                SEC_SCOPE_DAYBLOCKS => (DAYBLOCK_ENTRY_SIZE as usize, 16usize),
                _ => (EXCL_KEY_SIZE as usize, 8usize),
            };
            let mut lo = 0u32;
            let mut hi = sp.nrec;
            let mut buf = [0u8; 64];
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                raw_read(
                    kl.obj,
                    sp.recs_off + u64::from(mid) * (rec_sz as u64),
                    &mut buf[..rec_sz],
                )?;
                if le_u32(&buf, 0) < key_ord {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo < sp.nrec {
                raw_read(
                    kl.obj,
                    sp.recs_off + u64::from(lo) * (rec_sz as u64),
                    &mut buf[..rec_sz],
                )?;
                return Ok(le_u64(&buf, off_field).min(sp.payload_len));
            }
            Ok(sp.payload_len)
        }
        _ => Ok(sp.payload_len),
    }
}

pub(crate) fn emit_byte_split(
    segs: &mut [CScopeStreamSeg],
    mut nsegs: u16,
    off: u64,
    len: u64,
    mut n: u32,
    eff_max: u64,
    k0: u32,
    k1: u32,
    has_keys: bool,
) -> u16 {
    if len == 0 {
        return nsegs;
    }
    let chunk_b = SIFT_SCOPE_CHUNK_BYTES as u64;
    let nb = ceil_div_u64(len, chunk_b);
    let max_b = (eff_max / chunk_b).max(1);
    let min_n = ceil_div_u64(nb, max_b).max(1) as u32;
    if n < min_n {
        n = min_n;
    }
    if u64::from(n) > nb {
        n = nb as u32;
    }
    let mut pos = 0u64;
    for j in 0..n {
        let b_end = if j + 1 == n {
            len
        } else {
            (((nb * u64::from(j + 1)) / u64::from(n)) * chunk_b).min(len)
        };
        segs[usize::from(nsegs)] = CScopeStreamSeg {
            off: off + pos,
            len: b_end - pos,
            k0,
            k1,
            has_keys,
            pad0: 0,
            reused: 0,
            pad1: 0,
        };
        nsegs += 1;
        pos = b_end;
    }
    nsegs
}

pub(crate) fn footer_rec_size(tag: u16) -> u32 {
    match tag {
        SEC_SCOPE_L1 => L1_NODE_SIZE,
        SEC_SCOPE_L2 => L2_ROOT_SIZE,
        SEC_SCOPE_L2_YEAR => YEAR_CELL_SIZE,
        SEC_SCOPE_DAYBLOCKS => DAYBLOCK_ENTRY_SIZE,
        SEC_SCOPE_EXCL => EXCL_KEY_SIZE,
        _ => 0,
    }
}

pub(crate) fn emit_footer_split(
    segs: &mut [CScopeStreamSeg],
    mut nsegs: u16,
    sp: &SecPlan,
    mut n: u32,
    eff_max: u64,
) -> u16 {
    let foff = sp.sec.off + sp.payload_len;
    let flen = sp.footer_len;
    let rec_size = footer_rec_size(sp.sec.tag);
    if flen == 0 {
        return nsegs;
    }
    if n <= 1 || rec_size == 0 || sp.nrec <= 1 || sp.recs_off < foff {
        return emit_byte_split(segs, nsegs, foff, flen, n, eff_max, 0, 0, false);
    }
    let recs_rel = sp.recs_off - foff;
    let recs_end = recs_rel + u64::from(sp.nrec) * u64::from(rec_size);
    if recs_end > flen {
        return emit_byte_split(segs, nsegs, foff, flen, n, eff_max, 0, 0, false);
    }
    if n > sp.nrec {
        n = sp.nrec;
    }
    let mut stride = ((2 * SIFT_PAGE_PAYLOAD as u64) / u64::from(rec_size)).max(1);
    while ceil_div_u64(u64::from(sp.nrec), stride) > u64::from(n) && stride <= u64::MAX / 2 {
        stride *= 2;
    }
    let nchunks = ceil_div_u64(u64::from(sp.nrec), stride);
    let mut pos = 0u64;
    for j in 0..nchunks {
        let r1 = u64::from(sp.nrec).min((j + 1) * stride);
        let b_end = if j + 1 == nchunks {
            flen
        } else {
            (recs_rel + r1 * u64::from(rec_size)).min(flen)
        };
        if b_end > pos && b_end - pos > eff_max {
            return emit_byte_split(segs, nsegs, foff, flen, n, eff_max, 0, 0, false);
        }
        pos = b_end;
    }
    pos = 0;
    for j in 0..nchunks {
        let r1 = u64::from(sp.nrec).min((j + 1) * stride);
        let b_end = if j + 1 == nchunks {
            flen
        } else {
            (recs_rel + r1 * u64::from(rec_size)).min(flen)
        };
        if b_end <= pos {
            continue;
        }
        segs[usize::from(nsegs)] = CScopeStreamSeg {
            off: foff + pos,
            len: b_end - pos,
            k0: 0,
            k1: 0,
            has_keys: false,
            pad0: 0,
            reused: 0,
            pad1: 0,
        };
        nsegs += 1;
        pos = b_end;
    }
    nsegs
}

fn plan_key_bins(
    kl: &CScopeKeyLayout,
    sp: &SecPlan,
    eff_max: u64,
    bins: &mut [KeyBin],
    cap: usize,
) -> Result<Option<(u32, u32)>, SiftError> {
    if sp.payload_len <= eff_max {
        if cap == 0 {
            return Ok(None);
        }
        bins[0] = KeyBin {
            k0: 0,
            k1: kl.nkeys,
            b0: 0,
            b1: sp.payload_len,
            slots: 1,
            oversize_key: false,
        };
        return Ok(Some((1, 1)));
    }
    let mut k = 0u32;
    let mut nb = 0usize;
    let mut total_slots = 0u32;
    let mut off = 0u64;
    while k < kl.nkeys && off < sp.payload_len {
        if sp.payload_len - off <= eff_max {
            if nb >= cap || (total_slots as usize) + 1 > cap {
                return Ok(None);
            }
            bins[nb] = KeyBin {
                k0: k,
                k1: kl.nkeys,
                b0: off,
                b1: sp.payload_len,
                slots: 1,
                oversize_key: false,
            };
            nb += 1;
            total_slots += 1;
            break;
        }
        let mut lo = k;
        let mut hi = kl.nkeys;
        while lo < hi {
            let mid = lo + (hi - lo).div_ceil(2);
            let moff = key_off_in_sec(kl, sp, mid)?.max(off);
            if moff - off <= eff_max {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        if lo > k {
            let next_off = key_off_in_sec(kl, sp, lo)?.clamp(off, sp.payload_len);
            if next_off == off {
                k = lo;
                continue;
            }
            if nb >= cap || (total_slots as usize) + 1 > cap {
                return Ok(None);
            }
            bins[nb] = KeyBin {
                k0: k,
                k1: lo,
                b0: off,
                b1: next_off,
                slots: 1,
                oversize_key: false,
            };
            nb += 1;
            total_slots += 1;
            k = lo;
            off = next_off;
        } else {
            let next_off = key_off_in_sec(kl, sp, k + 1)?.clamp(off, sp.payload_len);
            let klen = next_off - off;
            let sub = ceil_div_u64(klen, eff_max).max(1) as u32;
            if nb >= cap || (total_slots as usize) + (sub as usize) > cap {
                return Ok(None);
            }
            bins[nb] = KeyBin {
                k0: k,
                k1: k + 1,
                b0: off,
                b1: next_off,
                slots: sub,
                oversize_key: klen > eff_max,
            };
            nb += 1;
            total_slots += sub;
            k += 1;
            off = next_off;
        }
    }
    Ok(Some((total_slots, nb as u32)))
}

pub(crate) fn emit_key_bin(
    kl: &CScopeKeyLayout,
    sp: &SecPlan,
    bin: &KeyBin,
    segs: &mut [CScopeStreamSeg],
    mut nsegs: u16,
) -> Result<u16, SiftError> {
    let nkeys = bin.k1 - bin.k0;
    if bin.slots <= 1 || nkeys <= 1 {
        segs[usize::from(nsegs)] = CScopeStreamSeg {
            off: sp.sec.off + bin.b0,
            len: bin.b1 - bin.b0,
            k0: bin.k0,
            k1: bin.k1,
            has_keys: nkeys > 0,
            pad0: 0,
            reused: 0,
            pad1: 0,
        };
        return Ok(nsegs + 1);
    }
    let slots = bin.slots.min(nkeys);
    let mut cur_b = bin.b0;
    for j in 0..slots {
        let k0 = bin.k0 + ((u64::from(nkeys) * u64::from(j)) / u64::from(slots)) as u32;
        let k1 = bin.k0 + ((u64::from(nkeys) * u64::from(j + 1)) / u64::from(slots)) as u32;
        let next_b = if j + 1 == slots {
            bin.b1
        } else {
            key_off_in_sec(kl, sp, k1)?.clamp(cur_b, bin.b1)
        };
        segs[usize::from(nsegs)] = CScopeStreamSeg {
            off: sp.sec.off + cur_b,
            len: next_b - cur_b,
            k0,
            k1,
            has_keys: k1 > k0,
            pad0: 0,
            reused: 0,
            pad1: 0,
        };
        nsegs += 1;
        cur_b = next_b;
    }
    Ok(nsegs)
}

pub(crate) fn plan_stream_items(
    kl: &CScopeKeyLayout,
    sp: &mut [SecPlan],
    eff_max: u64,
    stable: bool,
    split_footers: bool,
    all_bins: &mut Vec<KeyBin>,
    items: &mut Vec<PlanItem>,
) -> Result<Option<u32>, SiftError> {
    all_bins.clear();
    items.clear();
    let mut nfixed = 0u32;
    for (i, plan) in sp.iter_mut().enumerate() {
        plan.chunks = 0;
        plan.footer_chunks = 0;
        plan.bin_first = 0;
        plan.nbins = 0;
        if plan.key_split {
            let cap = SIFT_SCOPE_CTREE_MAX_CHUNKS - all_bins.len();
            let mut tmp = vec![KeyBin::default(); cap];
            let Some((min_s, nb)) = plan_key_bins(kl, plan, eff_max, &mut tmp, cap)? else {
                return Ok(None);
            };
            if (nfixed as usize) + (min_s as usize) > SIFT_SCOPE_CTREE_MAX_CHUNKS {
                return Ok(None);
            }
            let bin_first = all_bins.len();
            plan.bin_first = bin_first as u32;
            plan.nbins = nb;
            let boost_l2 = !stable && plan.sec.tag == SEC_SCOPE_L2;
            for (b, &kb) in tmp.iter().enumerate().take(nb as usize) {
                let blen = kb.b1 - kb.b0;
                let max_s = if kb.oversize_key {
                    kb.slots
                } else {
                    kb.k1 - kb.k0
                };
                let weight = if boost_l2 {
                    blen.saturating_mul(4)
                } else {
                    blen
                };
                if items.len() >= SIFT_SCOPE_CTREE_MAX_CHUNKS {
                    return Ok(None);
                }
                all_bins.push(kb);
                items.push(PlanItem {
                    bytes: if stable { u64::from(max_s) } else { weight },
                    target: SlotTarget::Bin(bin_first + b),
                    max_slots: kb.slots.max(max_s),
                });
            }
            nfixed += min_s;
            if plan.has_footer {
                let fmin = ceil_div_u64(plan.footer_len, eff_max).max(1) as u32;
                let frec = footer_rec_size(plan.sec.tag);
                let mut fmax = fmin;
                let two_pages = 2 * SIFT_PAGE_PAYLOAD;
                if split_footers && frec > 0 && plan.nrec > 1 && plan.footer_len > two_pages as u64
                {
                    let by_chunk = ceil_div_u64(plan.footer_len, two_pages as u64);
                    fmax = fmin.max(
                        u64::from(plan.nrec).min(by_chunk.min(SIFT_SCOPE_CTREE_MAX_CHUNKS as u64))
                            as u32,
                    );
                }
                if (nfixed as usize) + (fmin as usize) > SIFT_SCOPE_CTREE_MAX_CHUNKS
                    || items.len() >= SIFT_SCOPE_CTREE_MAX_CHUNKS
                {
                    return Ok(None);
                }
                plan.footer_chunks = fmin;
                let mut fw = if stable {
                    u64::from(plan.nrec).max(1)
                } else {
                    plan.footer_len
                };
                if plan.sec.tag == SEC_SCOPE_L2 && fw <= u64::MAX / 4 {
                    fw *= 4;
                }
                items.push(PlanItem {
                    bytes: fw,
                    target: SlotTarget::SecFooter(i),
                    max_slots: fmax,
                });
                nfixed += fmin;
            }
        } else if plan.span_end > plan.sec.off {
            let slen = plan.span_end - plan.sec.off;
            let smin = ceil_div_u64(slen, eff_max).max(1) as u32;
            if (nfixed as usize) + (smin as usize) > SIFT_SCOPE_CTREE_MAX_CHUNKS
                || items.len() >= SIFT_SCOPE_CTREE_MAX_CHUNKS
            {
                return Ok(None);
            }
            plan.chunks = smin;
            let max_slots = if plan.sec.tag == SEC_SCOPE_L0_SLICE || plan.sec.tag == SEC_SCOPE_TOPK
            {
                ceil_div_u64(slen, SIFT_SCOPE_CHUNK_BYTES as u64)
                    .min(SIFT_SCOPE_CTREE_MAX_CHUNKS as u64) as u32
            } else {
                smin
            };
            items.push(PlanItem {
                bytes: if stable {
                    u64::from(kl.nkeys).max(1)
                } else {
                    slen
                },
                target: SlotTarget::SecWhole(i),
                max_slots,
            });
            nfixed += smin;
        }
    }
    Ok(Some(nfixed))
}
