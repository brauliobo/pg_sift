use crate::c::sift_host_free;
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::VARHDRSZ;
use sift_agg_exec::win::carry::{pg_varlena_header, win_dict_insert_slot, win_dict_probe, win_dict_rehash};
use sift_ht::hash::hash_bytes;
use sift_pg_base::pg::{McxtOps, McxtRef, SpillFile};
/// C-ABI mirror of `SiftWinDict` (`src/agg/win/dict.h`, size 72).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftWinDict {
    pub(crate) vals: *mut *mut u8,
    len: *mut u32,
    hashes: *mut u64,
    ht: *mut u32,
    pub(super) n: u32,
    cap: u32,
    ht_cap: u32,
    _pad: u32,
    bytes: u64,
    pub(super) hits: u64,
    pub(super) entries: u64,
}
pub use crate::win::frame::CSiftWinVarLoc;
#[inline]
unsafe fn varlena(d: &CSiftWinDict, index: usize) -> (usize, &[u8]) {
    unsafe {
        let t = *d.vals.add(index);
        let b0 = *t;
        let (hdr, total) = if (b0 & 1) != 0 {
            pg_varlena_header([b0, 0, 0, 0])
        } else {
            let hdr = *(t.cast::<[u8; 4]>());
            pg_varlena_header(hdr)
        };
        (hdr, crate::guard::opt_slice(t, total))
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
        let (ht, hashes, lens) = {
            let n = d.n as usize;
            (
                crate::guard::opt_slice(d.ht, d.ht_cap as usize),
                crate::guard::opt_slice(d.hashes, n),
                crate::guard::opt_slice(d.len, n),
            )
        };
        win_dict_probe(ht, hashes, lens, h, needle.len() as u32, |c| {
            let (hdr, bytes) = varlena(d, c);
            &bytes[hdr..] == needle
        })
    }
}
pub fn sift_win_dict_extra_bytes(d: &CSiftWinDict, bytes: &[u8]) -> u64 {
    let h = hash_bytes(bytes);
    if dict_find(d, bytes, h).is_some() {
        0
    } else {
        (VARHDRSZ as u64) + (bytes.len() as u64) + (size_of::<usize>() + size_of::<u32>() + size_of::<u64>()) as u64
    }
}
pub unsafe fn sift_rs_win_dict_intern_prep(
    d: &mut CSiftWinDict,
    cx: McxtRef<'_>,
    bytes: &[u8],
) -> Result<(u32, u64, bool), sift_host::SiftError> {
    unsafe {
        let len = bytes.len() as u32;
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
                crate::common::pg_alloc_bytes(cx.as_ptr(), ncap_u * size_of::<*mut u8>(), 8, false)?
            } else {
                crate::common::pg_realloc_bytes(d.vals.cast(), ncap_u * size_of::<*mut u8>())?
            };
            let new_len = if d.len.is_null() {
                crate::common::pg_alloc_bytes(cx.as_ptr(), ncap_u * size_of::<u32>(), 8, false)?
            } else {
                crate::common::pg_realloc_bytes(d.len.cast(), ncap_u * size_of::<u32>())?
            };
            let new_hashes = if d.hashes.is_null() {
                crate::common::pg_alloc_bytes(cx.as_ptr(), ncap_u * size_of::<u64>(), 8, false)?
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
            let nht = crate::common::pg_alloc_bytes(cx.as_ptr(), (nht_cap as usize) * 4, 8, true)?.cast::<u32>();
            let hashes = if d.n == 0 { &[] } else { crate::guard::opt_slice(d.hashes, d.n as usize) };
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
        win_dict_insert_slot(crate::guard::opt_slice_mut(d.ht, d.ht_cap as usize), h, code);
        inc += (VARHDRSZ as u64) + u64::from(len);
        d.bytes += inc;
        d.entries += 1;
        Ok((code, inc, false))
    }
}
pub fn sift_rs_win_dict_spill<'a>(
    d: &CSiftWinDict,
    cx: McxtRef<'a>,
    var_spill: &SpillFile,
    var_off: &mut i64,
) -> Result<&'a [CSiftWinVarLoc], sift_host::SiftError> {
    unsafe {
        let n = d.n as usize;
        let locs = cx.alloc_zeroed_slice::<CSiftWinVarLoc>(n)?;
        let mut off = *var_off;
        for (i, loc) in locs.iter_mut().enumerate() {
            let (_, bytes) = varlena(d, i);
            var_spill.write(bytes)?;
            *loc = CSiftWinVarLoc { off, len: bytes.len() as u32 };
            off += bytes.len() as i64;
        }
        *var_off = off;
        Ok(locs)
    }
}
