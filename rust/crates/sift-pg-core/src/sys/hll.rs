use super::root::host_alloc_in;
use crate::c::{CAbiHost, sift_host_free};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLK_SCALAR, SIFT_COLS_INT, SIFT_COLS_STR, SIFT_COLS_VAR, SIFT_COLT_DATE, SIFT_COLT_INT2,
    SIFT_COLT_INT4, SIFT_COLT_INT8, SIFT_COLT_TEXT, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ, SIFT_COLT_UUID,
};
use sift_simd::hll::{hll_count_zeros, hll_merge_max, hll_merge_packed6, hll_pack_6bit};
use sift_sketches::hll::{
    HLL_DENSE_BLOB_LEN, HLL_DENSE_PAYLOAD_LEN, HLL_FORM_DENSE, HLL_FORM_LIST, HLL_HDR_LEN, HLL_M, HLL_MAX_RANK, HLL_P,
    HLL_SPARSE_LIMIT, Hll, estimate_from_rank_counts, hash_bytes, hash_i32, hash_i64,
};
const LINEAR_CUTOVER: f64 = 3.5;
/// C-ABI mirror of `SiftHll` in `src/col/hll.h`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftHll {
    cxt: *mut HostMemCtx,
    n: u32,
    cap: u32,
    e: *mut u32,
    r: *mut u8,
}
/// C-ABI mirror of `SiftColDef` in `src/col/api/leaf.h`.
pub use crate::abi::sift_types::SiftColDef;
#[inline]
const fn pack_ent(reg: u32, rank: u32) -> u32 {
    (reg << 6) | rank
}
impl SiftHll {
    /// # Safety
    /// The sketch's host context is still live and owns its allocations.
    pub unsafe fn reset(&mut self) {
        unsafe {
            crate::guard::free_opt(self.e);
            crate::guard::free_opt(self.r);
            sift_hll_init(self, self.cxt);
        }
    }
    fn update_register(&mut self, reg: u32, rank: u32) {
        let regs = unsafe { sift_pg_base::guard::opt_slice_mut(self.r, HLL_M) };
        if let Some(slot) = regs.get_mut(reg as usize) {
            *slot = (*slot).max(rank as u8);
        }
    }
}
fn compact(h: &mut SiftHll) {
    if h.n <= 1 || h.e.is_null() {
        return;
    }
    let len = h.n as usize;
    let entries = unsafe { sift_pg_base::guard::opt_slice_mut(h.e, len) };
    entries.sort_unstable();
    let mut d = 0usize;
    for i in 0..len {
        if i + 1 < len && (entries[i + 1] >> 6) == (entries[i] >> 6) {
            continue;
        }
        entries[d] = entries[i];
        d += 1;
    }
    h.n = d as u32;
}
fn densify(h: &mut SiftHll) {
    unsafe {
        if !h.r.is_null() {
            return;
        }
        let r = host_alloc_in(h.cxt, HLL_M, 16, true).cast::<u8>();
        if r.is_null() {
            return;
        }
        let regs = sift_pg_base::guard::opt_slice_mut(r, HLL_M);
        if !h.e.is_null() && h.n > 0 {
            let entries = sift_pg_base::guard::opt_slice(h.e, h.n as usize);
            for &ent in entries {
                let reg = (ent >> 6) as usize;
                let rank = (ent & 63) as u8;
                if reg < HLL_M && rank > regs[reg] {
                    regs[reg] = rank;
                }
            }
        }
        if !h.e.is_null() {
            sift_host_free(h.e);
        }
        h.r = r;
        h.e = ptr::null_mut();
        h.n = 0;
        h.cap = 0;
    }
}
fn put(h: &mut SiftHll, reg: u32, rank: u32) {
    unsafe {
        if !h.r.is_null() {
            h.update_register(reg, rank);
            return;
        }
        if h.n == h.cap {
            if h.cap > 0 {
                compact(h);
            }
            if (h.n as usize) > HLL_SPARSE_LIMIT {
                densify(h);
                h.update_register(reg, rank);
                return;
            }
            if h.n >= h.cap / 2 {
                let new_cap = if h.cap != 0 { (h.cap * 2).min((2 * HLL_SPARSE_LIMIT) as u32) } else { 32 };
                let bytes = (new_cap as usize) * core::mem::size_of::<u32>();
                let new_e = host_alloc_in(h.cxt, bytes, 8, false).cast::<u32>();
                if new_e.is_null() {
                    return;
                }
                if !h.e.is_null() && h.n > 0 {
                    sift_pg_base::guard::copy_opt(h.e, new_e, h.n as usize);
                }
                if !h.e.is_null() {
                    sift_host_free(h.e);
                }
                h.e = new_e;
                h.cap = new_cap;
            }
        }
        if !h.e.is_null() && h.n < h.cap {
            *h.e.add(h.n as usize) = pack_ent(reg, rank);
            h.n += 1;
        }
    }
}
pub extern "C" fn sift_hll_simd_init() {}
pub unsafe extern "C" fn sift_hll_init(h: *mut SiftHll, cxt: *mut HostMemCtx) {
    if h.is_null() {
        return;
    }
    unsafe {
        ptr::write(h, SiftHll { cxt, n: 0, cap: 0, e: ptr::null_mut(), r: ptr::null_mut() });
    }
}
pub unsafe extern "C" fn sift_hll_add(h: *mut SiftHll, hash: u64) {
    if h.is_null() {
        return;
    }
    let reg = (hash >> (64 - u32::from(HLL_P))) as u32;
    let w = hash << HLL_P;
    let rank = if w != 0 { w.leading_zeros() + 1 } else { u32::from(HLL_MAX_RANK) };
    unsafe { put(&mut *h, reg, rank) };
}
pub unsafe extern "C" fn sift_hll_merge(h: *mut SiftHll, o: *const SiftHll) {
    unsafe {
        if h.is_null() || o.is_null() {
            return;
        }
        let dst = &mut *h;
        let src = &*o;
        if !src.r.is_null() {
            densify(dst);
            if !dst.r.is_null() {
                let dst_regs = sift_pg_base::guard::opt_slice_mut(dst.r, HLL_M);
                let src_regs = sift_pg_base::guard::opt_slice(src.r, HLL_M);
                hll_merge_max(dst_regs, src_regs);
            }
        } else if !src.e.is_null() && src.n > 0 {
            let entries = sift_pg_base::guard::opt_slice(src.e, src.n as usize);
            for &ent in entries {
                put(dst, ent >> 6, ent & 63);
            }
        }
    }
}
pub unsafe extern "C" fn sift_hll_merge_blob(h: *mut SiftHll, blob: *const u8) {
    unsafe {
        if h.is_null() || blob.is_null() {
            return;
        }
        let dst = &mut *h;
        let hdr = sift_pg_base::guard::opt_slice(blob, HLL_HDR_LEN);
        let n = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        if hdr[0] == HLL_FORM_LIST {
            let payload = sift_pg_base::guard::opt_slice(blob.add(HLL_HDR_LEN), n * 3);
            for i in 0..n {
                let off = 3 * i;
                let ent =
                    u32::from(payload[off]) | (u32::from(payload[off + 1]) << 8) | (u32::from(payload[off + 2]) << 16);
                put(dst, ent >> 6, ent & 63);
            }
            return;
        }
        densify(dst);
        if !dst.r.is_null() {
            let dst_regs = sift_pg_base::guard::opt_slice_mut(dst.r, HLL_M);
            let payload = sift_pg_base::guard::opt_slice(blob.add(HLL_HDR_LEN), HLL_DENSE_PAYLOAD_LEN);
            hll_merge_packed6(dst_regs, payload);
        }
    }
}
pub unsafe extern "C" fn sift_hll_estimate(h: *mut SiftHll) -> i64 {
    unsafe {
        if h.is_null() {
            return 0;
        }
        let h = &mut *h;
        let m_f = HLL_M as f64;
        let mut cnt = [0u32; HLL_MAX_RANK as usize + 1];
        if !h.r.is_null() {
            let regs = sift_pg_base::guard::opt_slice(h.r, HLL_M);
            let zeros = hll_count_zeros(regs);
            if zeros as usize == HLL_M {
                return 0;
            }
            if zeros > 0 {
                let lc = m_f * (m_f / f64::from(zeros)).ln();
                if lc <= LINEAR_CUTOVER * m_f {
                    return lc.round() as i64;
                }
            }
            for &r in regs {
                let idx = (r as usize).min(HLL_MAX_RANK as usize);
                cnt[idx] += 1;
            }
        } else {
            if h.n > 1 {
                compact(h);
            }
            cnt[0] = (HLL_M as u32).saturating_sub(h.n);
            if !h.e.is_null() && h.n > 0 {
                let entries = sift_pg_base::guard::opt_slice(h.e, h.n as usize);
                for &ent in entries {
                    let rank = ((ent & 63) as usize).min(HLL_MAX_RANK as usize);
                    cnt[rank] += 1;
                }
            }
        }
        estimate_from_rank_counts(&cnt) as i64
    }
}
pub unsafe extern "C" fn sift_hll_encode_buf(h: *mut SiftHll, out: *mut u8, cap: u32) -> u32 {
    unsafe {
        if h.is_null() || out.is_null() {
            return 0;
        }
        let h = &mut *h;
        if h.r.is_null() {
            if h.n > 1 {
                compact(h);
            }
            if (h.n as usize) > HLL_SPARSE_LIMIT {
                densify(h);
            }
        }
        let n = if !h.r.is_null() {
            let regs = sift_pg_base::guard::opt_slice(h.r, HLL_M);
            (HLL_M as u32) - hll_count_zeros(regs)
        } else {
            h.n
        };
        if n == 0 {
            return 0;
        }
        let is_list = (n as usize) <= HLL_SPARSE_LIMIT;
        let total = if is_list { HLL_HDR_LEN + 3 * (n as usize) } else { HLL_DENSE_BLOB_LEN };
        if (cap as usize) < total {
            return 0;
        }
        let dst = sift_pg_base::guard::opt_slice_mut(out, total);
        dst[0] = if is_list { HLL_FORM_LIST } else { HLL_FORM_DENSE };
        dst[1] = HLL_P;
        dst[2] = 0;
        dst[3] = 0;
        dst[4..8].copy_from_slice(&n.to_le_bytes());
        if is_list {
            let mut pos = HLL_HDR_LEN;
            if !h.r.is_null() {
                let regs = sift_pg_base::guard::opt_slice(h.r, HLL_M);
                for (reg, &rank) in regs.iter().enumerate() {
                    if rank != 0 {
                        let ent = pack_ent(reg as u32, u32::from(rank));
                        dst[pos] = ent as u8;
                        dst[pos + 1] = (ent >> 8) as u8;
                        dst[pos + 2] = (ent >> 16) as u8;
                        pos += 3;
                    }
                }
            } else if !h.e.is_null() {
                let entries = sift_pg_base::guard::opt_slice(h.e, n as usize);
                for &ent in entries {
                    dst[pos] = ent as u8;
                    dst[pos + 1] = (ent >> 8) as u8;
                    dst[pos + 2] = (ent >> 16) as u8;
                    pos += 3;
                }
            }
            return total as u32;
        }
        let regs = sift_pg_base::guard::opt_slice(h.r, HLL_M);
        hll_pack_6bit(&mut dst[HLL_HDR_LEN..], regs);
        total as u32
    }
}
pub unsafe extern "C" fn sift_hll_check(blob: *const u8, len: u32) -> bool {
    if blob.is_null() || (len as usize) < HLL_HDR_LEN {
        return false;
    }
    let bytes = unsafe { sift_pg_base::guard::opt_slice(blob, len as usize) };
    Hll::check_blob(bytes).is_ok()
}
pub fn sift_hll_hash_i32(v: i32) -> u64 {
    hash_i32(&CAbiHost, v)
}
pub extern "C" fn sift_hll_hash_i64(v: i64) -> u64 {
    hash_i64(&CAbiHost, v)
}
pub fn sift_hll_hash_bytes(bytes: &[u8]) -> u64 {
    hash_bytes(&CAbiHost, bytes)
}
pub unsafe extern "C" fn sift_hll_leaf_ok(_s: *const sift_abi::handles::SiftColSchema, d: *const SiftColDef) -> bool {
    unsafe {
        if d.is_null() {
            return false;
        }
        let def = &*d;
        if def.kind != SIFT_COLK_SCALAR || def.parent >= 0 {
            return false;
        }
        let has_path = !def.path_bytes().is_empty();
        let has_kinds = def.store != SIFT_COLS_VAR && has_path && def.lane == 0 && (def.flags & SIFT_COLD_DERIVED) == 0;
        match def.col_type {
            SIFT_COLT_INT2
            | SIFT_COLT_INT4
            | SIFT_COLT_INT8
            | SIFT_COLT_DATE
            | SIFT_COLT_TIMESTAMP
            | SIFT_COLT_TIMESTAMPTZ => def.store == SIFT_COLS_INT && !has_kinds,
            SIFT_COLT_TEXT | SIFT_COLT_UUID => def.store == SIFT_COLS_STR,
            _ => false,
        }
    }
}
pub fn sift_hll_build_buf(
    def: &SiftColDef,
    keys: &[i64],
    nulls: &[u64],
    dict: Option<(&[u32], &[u8])>,
) -> Option<Vec<u8>> {
    let wide = matches!(def.col_type, SIFT_COLT_INT8 | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ);
    let mut hll = Hll::new();
    for (i, &k) in keys.iter().enumerate() {
        if nulls.get(i / 64).is_some_and(|word| word & (1 << (i % 64)) != 0) {
            continue;
        }
        let hash = if def.store == SIFT_COLS_STR {
            let (off, bytes) = dict?;
            let pair = off.get(usize::try_from(k).ok()?..)?.get(..2)?;
            sift_hll_hash_bytes(bytes.get(pair[0] as usize..pair[1] as usize)?)
        } else if wide {
            sift_hll_hash_i64(k)
        } else {
            sift_hll_hash_i32(k as i32)
        };
        hll.add_hash(hash);
    }
    hll.encode()
}
