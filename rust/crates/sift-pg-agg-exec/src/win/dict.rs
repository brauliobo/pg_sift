use crate::c::sift_host_free;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::VARHDRSZ;
use sift_abi::{HostBufFile, HostMemCtx};
use sift_agg_exec::win::carry::{
    pg_varlena_header, win_dict_insert_slot, win_dict_probe, win_dict_rehash,
};
use sift_ht::hash::hash_bytes;
/// C-ABI mirror of `SiftWinDict` (`src/agg/win/dict.h`, size 72).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinDict {
    pub vals: *mut *mut u8,
    pub len: *mut u32,
    pub hashes: *mut u64,
    pub ht: *mut u32,
    pub n: u32,
    pub cap: u32,
    pub ht_cap: u32,
    pub _pad: u32,
    pub bytes: u64,
    pub hits: u64,
    pub entries: u64,
}
pub use crate::win::frame::CSiftWinVarLoc;
#[inline]
unsafe fn varlena_meta(t: *const u8) -> (usize, usize) {
    unsafe {
        let b0 = *t;
        if (b0 & 1) != 0 {
            pg_varlena_header([b0, 0, 0, 0])
        } else {
            let hdr = *(t.cast::<[u8; 4]>());
            pg_varlena_header(hdr)
        }
    }
}
pub fn sift_win_dict_reset(d: &mut CSiftWinDict) {
    let dict = &mut *d;
    dict.vals = ptr::null_mut();
    dict.len = ptr::null_mut();
    dict.hashes = ptr::null_mut();
    dict.ht = ptr::null_mut();
    dict.n = 0;
    dict.cap = 0;
    dict.ht_cap = 0;
    dict.bytes = 0;
}
fn dict_find(d: &CSiftWinDict, needle: &[u8], h: u64) -> Option<u32> {
    unsafe {
        if d.ht_cap == 0 || d.ht.is_null() {
            return None;
        }
        let (ht, hashes, lens, vals) = {
            let n = d.n as usize;
            (
                crate::guard::opt_slice(d.ht, d.ht_cap as usize),
                crate::guard::opt_slice(d.hashes, n),
                crate::guard::opt_slice(d.len, n),
                crate::guard::opt_slice(d.vals, n),
            )
        };
        win_dict_probe(ht, hashes, lens, h, needle.len() as u32, |c| {
            let t = vals[c];
            let (hdr_len, total) = varlena_meta(t);
            crate::guard::opt_slice(t.add(hdr_len), total.saturating_sub(hdr_len)) == needle
        })
    }
}
pub unsafe fn sift_win_dict_extra_bytes(d: &CSiftWinDict, p: *const u8, len: u32) -> u64 {
    unsafe {
        let bytes = if len > 0 {
            crate::guard::opt_slice(p, len as usize)
        } else {
            &[]
        };
        let h = hash_bytes(bytes);
        if (dict_find(d, bytes, h)).is_some() {
            0
        } else {
            (VARHDRSZ as u64)
                + u64::from(len)
                + (size_of::<usize>() + size_of::<u32>() + size_of::<u64>()) as u64
        }
    }
}
pub unsafe fn sift_rs_win_dict_intern_prep(
    d_ptr: &mut CSiftWinDict,
    cx: *mut HostMemCtx,
    p: *const u8,
    len: u32,
) -> Result<(u32, u64, bool), sift_host::SiftError> {
    unsafe {
        let (d, bytes) = {
            let bytes = if len > 0 {
                crate::guard::opt_slice(p, len as usize)
            } else {
                &[]
            };
            (d_ptr, bytes)
        };
        let h = hash_bytes(bytes);
        if let Some(code) = dict_find(d, bytes, h) {
            d.hits += 1;
            return Ok((code, 0, true));
        }
        let mut inc = 0u64;
        if d.n == d.cap {
            let ncap = if d.cap != 0 { d.cap * 2 } else { 32 };
            let elem = (size_of::<*mut u8>() + size_of::<u32>() + size_of::<u64>()) as u64;
            let ncap_u = ncap as usize;
            let new_vals = if d.vals.is_null() {
                crate::common::pg_alloc_bytes(cx, ncap_u * size_of::<*mut u8>(), 8, false)?
            } else {
                crate::common::pg_realloc_bytes(d.vals.cast(), ncap_u * size_of::<*mut u8>())?
            };
            let new_len = if d.len.is_null() {
                crate::common::pg_alloc_bytes(cx, ncap_u * size_of::<u32>(), 8, false)?
            } else {
                crate::common::pg_realloc_bytes(d.len.cast(), ncap_u * size_of::<u32>())?
            };
            let new_hashes = if d.hashes.is_null() {
                crate::common::pg_alloc_bytes(cx, ncap_u * size_of::<u64>(), 8, false)?
            } else {
                crate::common::pg_realloc_bytes(d.hashes.cast(), ncap_u * size_of::<u64>())?
            };
            d.vals = new_vals.cast();
            d.len = new_len.cast();
            d.hashes = new_hashes.cast();
            inc += (u64::from(ncap) - u64::from(d.cap)) * elem;
            d.cap = ncap;
        }
        if u64::from(d.n + 1) * 10 >= u64::from(d.ht_cap) * 7 {
            let nht_cap = if d.ht_cap != 0 { d.ht_cap * 2 } else { 64 };
            let nht =
                crate::common::pg_alloc_bytes(cx, (nht_cap as usize) * 4, 8, true)?.cast::<u32>();
            let hashes = if d.n == 0 {
                &[]
            } else {
                crate::guard::opt_slice(d.hashes, d.n as usize)
            };
            win_dict_rehash(hashes, crate::guard::opt_slice_mut(nht, nht_cap as usize));
            if !d.ht.is_null() {
                sift_host_free(d.ht);
            }
            d.ht = nht;
            inc += u64::from(nht_cap - d.ht_cap) * 4;
            d.ht_cap = nht_cap;
        }
        let code = d.n;
        d.n += 1;
        *d.len.add(code as usize) = len;
        *d.hashes.add(code as usize) = h;
        win_dict_insert_slot(
            crate::guard::opt_slice_mut(d.ht, d.ht_cap as usize),
            h,
            code,
        );
        inc += (VARHDRSZ as u64) + u64::from(len);
        d.bytes += inc;
        d.entries += 1;
        Ok((code, inc, false))
    }
}
pub unsafe fn sift_rs_win_dict_spill(
    d: &CSiftWinDict,
    cx: *mut HostMemCtx,
    var_spill: *mut HostBufFile,
    var_off: &mut i64,
) -> Result<*mut CSiftWinVarLoc, sift_host::SiftError> {
    unsafe {
        let n = d.n as usize;
        let locs_ptr =
            crate::common::pg_alloc_bytes(cx, n * size_of::<CSiftWinVarLoc>(), 8, false)?
                .cast::<CSiftWinVarLoc>();
        let vals = if n == 0 {
            &[]
        } else {
            crate::guard::opt_slice(d.vals, n)
        };
        let locs = crate::guard::opt_slice_mut(locs_ptr, n);
        let mut off = *var_off;
        for c in 0..n {
            let t = vals[c];
            let (_, sz) = varlena_meta(t);
            crate::leaf::direct::buffile_write(var_spill, t, sz)?;
            locs[c] = CSiftWinVarLoc {
                off,
                len: sz as u32,
            };
            off += sz as i64;
        }
        *var_off = off;
        Ok(locs_ptr)
    }
}
