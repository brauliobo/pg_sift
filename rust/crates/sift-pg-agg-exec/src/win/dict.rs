use crate::c::{sift_host_buffile_write, sift_host_free};
use crate::common::{alloc_pg_bytes, realloc_pg_bytes};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::pg::VARHDRSZ;
use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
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
                slice::from_raw_parts(d.ht, d.ht_cap as usize),
                slice::from_raw_parts(d.hashes, n),
                slice::from_raw_parts(d.len, n),
                slice::from_raw_parts(d.vals, n),
            )
        };
        win_dict_probe(ht, hashes, lens, h, needle.len() as u32, |c| {
            let t = vals[c];
            let (hdr_len, total) = varlena_meta(t);
            slice::from_raw_parts(t.add(hdr_len), total.saturating_sub(hdr_len)) == needle
        })
    }
}
pub unsafe fn sift_win_dict_extra_bytes(d: &CSiftWinDict, p: *const u8, len: u32) -> u64 {
    unsafe {
        let bytes = if len > 0 {
            slice::from_raw_parts(p, len as usize)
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
#[derive(Debug)]
pub struct SiftRsWinDictInternPrepArgs<'a0, 'a1, 'a2, 'a3> {
    pub d_ptr: &'a0 mut CSiftWinDict,
    pub cx: *mut HostMemCtx,
    pub p: *const u8,
    pub len: u32,
    pub code_out: &'a1 mut u32,
    pub added_out: &'a2 mut u64,
    pub found_out: &'a3 mut bool,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_win_dict_intern_prep(
    SiftRsWinDictInternPrepArgs {
        d_ptr,
        cx,
        p,
        len,
        code_out,
        added_out,
        found_out,
        err,
    }: SiftRsWinDictInternPrepArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let (d, bytes) = {
            let bytes = if len > 0 {
                slice::from_raw_parts(p, len as usize)
            } else {
                &[]
            };
            (&mut *d_ptr, bytes)
        };
        let h = hash_bytes(bytes);
        if let Some(code) = dict_find(d, bytes, h) {
            d.hits += 1;
            *code_out = code;
            *added_out = 0;
            *found_out = true;
            return SiftStatus::Ok;
        }
        let mut inc = 0u64;
        if d.n == d.cap {
            let ncap = if d.cap != 0 { d.cap * 2 } else { 32 };
            let elem = (size_of::<*mut u8>() + size_of::<u32>() + size_of::<u64>()) as u64;
            let ncap_u = ncap as usize;
            let ok = {
                let new_vals = if d.vals.is_null() {
                    alloc_pg_bytes(cx, ncap_u * size_of::<*mut u8>(), 8, false, err)
                } else {
                    realloc_pg_bytes(d.vals.cast(), ncap_u * size_of::<*mut u8>(), err)
                };
                let new_len = if d.len.is_null() {
                    alloc_pg_bytes(cx, ncap_u * size_of::<u32>(), 8, false, err)
                } else {
                    realloc_pg_bytes(d.len.cast(), ncap_u * size_of::<u32>(), err)
                };
                let new_hashes = if d.hashes.is_null() {
                    alloc_pg_bytes(cx, ncap_u * size_of::<u64>(), 8, false, err)
                } else {
                    realloc_pg_bytes(d.hashes.cast(), ncap_u * size_of::<u64>(), err)
                };
                if new_vals.is_null() || new_len.is_null() || new_hashes.is_null() {
                    false
                } else {
                    d.vals = new_vals.cast();
                    d.len = new_len.cast();
                    d.hashes = new_hashes.cast();
                    true
                }
            };
            if !ok {
                return SiftStatus::ErrOom;
            }
            inc += (u64::from(ncap) - u64::from(d.cap)) * elem;
            d.cap = ncap;
        }
        if u64::from(d.n + 1) * 10 >= u64::from(d.ht_cap) * 7 {
            let nht_cap = if d.ht_cap != 0 { d.ht_cap * 2 } else { 64 };
            let ok = {
                let nht = alloc_pg_bytes(cx, (nht_cap as usize) * 4, 8, true, err).cast::<u32>();
                if nht.is_null() {
                    false
                } else {
                    let hashes = if d.n == 0 {
                        &[]
                    } else {
                        slice::from_raw_parts(d.hashes, d.n as usize)
                    };
                    win_dict_rehash(hashes, slice::from_raw_parts_mut(nht, nht_cap as usize));
                    if !d.ht.is_null() {
                        sift_host_free(d.ht);
                    }
                    d.ht = nht;
                    true
                }
            };
            if !ok {
                return SiftStatus::ErrOom;
            }
            inc += u64::from(nht_cap - d.ht_cap) * 4;
            d.ht_cap = nht_cap;
        }
        let code = d.n;
        d.n += 1;
        *d.len.add(code as usize) = len;
        *d.hashes.add(code as usize) = h;
        win_dict_insert_slot(slice::from_raw_parts_mut(d.ht, d.ht_cap as usize), h, code);
        inc += (VARHDRSZ as u64) + u64::from(len);
        d.bytes += inc;
        d.entries += 1;
        *code_out = code;
        *added_out = inc;
        *found_out = false;
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_win_dict_spill(
    d: &CSiftWinDict,
    cx: *mut HostMemCtx,
    var_spill: *mut HostBufFile,
    var_off: &mut i64,
    locs_out: *mut *mut CSiftWinVarLoc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (n, vals, locs_ptr, locs, mut off) = {
            let n = d.n as usize;
            let locs_ptr = alloc_pg_bytes(cx, n * size_of::<CSiftWinVarLoc>(), 8, false, err)
                .cast::<CSiftWinVarLoc>();
            if locs_ptr.is_null() {
                return SiftStatus::ErrOom;
            }
            let vals = if n == 0 {
                &[]
            } else {
                slice::from_raw_parts(d.vals, n)
            };
            (
                n,
                vals,
                locs_ptr,
                slice::from_raw_parts_mut(locs_ptr, n),
                *var_off,
            )
        };
        for c in 0..n {
            let t = vals[c];
            let (sz, st) = {
                let (_, sz) = varlena_meta(t);
                let st = sift_host_buffile_write(var_spill, t, sz, err);
                (sz, st)
            };
            sift_pg_base::try_status!(st);
            locs[c] = CSiftWinVarLoc {
                off,
                len: sz as u32,
            };
            off += sz as i64;
        }
        *var_off = off;
        *locs_out = locs_ptr;
        SiftStatus::Ok
    }
}
