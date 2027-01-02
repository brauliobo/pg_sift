use crate::cube::abi::{SIFT_SMETA_DICT64, SiftScopeMetaC};
use crate::f2::cube::abi::SiftScopeDictC;
use crate::f2::cube::{palloc_in, pfree, regrow_in};
use core::ffi::c_char;
use core::mem::size_of;
use sift_abi::HostMemCtx;
use sift_f2_cube::read_mask::{
    DictProbeResult, sdict_find_empty_slot, sdict_probe_slots, sdict_rehash_into, sdict_validate_entry,
};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::hash::hash_bytes;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::SectionBytes;
pub fn sift_sdict_init(d: Option<&mut SiftScopeDictC>, mcxt: &HostMemCtx) {
    let Some(d) = d else {
        return;
    };

    *d = FromZeros::new_zeroed();
    (&mut *d).mcxt = mcxt.as_ptr();
}
fn sdict_rehash(d: &mut SiftScopeDictC, nslot: u32) {
    let bytes = (nslot as usize) * size_of::<u32>();
    unsafe {
        let slot = palloc_in(sift_pg_base::pg::context(d.mcxt), bytes, true).cast::<u32>();
        let new_slots = opt_slice_mut(slot, nslot as usize);
        let strs = opt_slice(d.str_arr, d.n as usize);
        let lens = opt_slice(d.len, d.n as usize);
        sdict_rehash_into(new_slots, d.n, |c| {
            hash_bytes(opt_slice(strs[c as usize].cast::<u8>(), lens[c as usize] as usize))
        });
        if !d.slot.is_null() {
            pfree(d.slot);
        }
        d.slot = slot;
        d.nslot = nslot;
    }
}
pub fn sift_sdict_intern(d: &mut SiftScopeDictC, s_bytes: &[u8]) -> u32 {
    let len = s_bytes.len() as u32;
    unsafe {
        let dr = &mut *d;
        if dr.nslot == 0 {
            sdict_rehash(dr, 64);
        }
        let hash = hash_bytes(s_bytes);
        let slots = opt_slice(dr.slot, dr.nslot as usize);
        let strs = opt_slice(dr.str_arr, dr.n as usize);
        let lens = opt_slice(dr.len, dr.n as usize);
        let mut slot_idx = match sdict_probe_slots(slots, hash, |c| {
            let cu = c as usize;
            if lens[cu] != len {
                return false;
            }
            if len == 0 {
                return true;
            }
            opt_slice(strs[cu].cast::<u8>(), len as usize) == s_bytes
        }) {
            DictProbeResult::Found(code) => return code,
            DictProbeResult::EmptySlot(idx) => idx,
        };
        if dr.n == dr.cap {
            let cap = if dr.cap == 0 { 64 } else { dr.cap * 2 };
            dr.str_arr =
                regrow_in(dr.mcxt, dr.str_arr.cast(), (cap as usize) * size_of::<*mut c_char>()).cast::<*mut c_char>();
            dr.len = regrow_in(dr.mcxt, dr.len.cast(), (cap as usize) * size_of::<u32>()).cast::<u32>();
            dr.cap = cap;
        }
        if (dr.n + 1) * 2 > dr.nslot {
            sdict_rehash(dr, dr.nslot * 2);
            let slots_after = opt_slice(dr.slot, dr.nslot as usize);
            slot_idx = sdict_find_empty_slot(slots_after, hash);
        }
        let dst = palloc_in(sift_pg_base::pg::context(dr.mcxt), (len as usize) + 1, false).cast::<c_char>();
        if !s_bytes.is_empty() && !dst.is_null() {
            sift_pg_base::guard::copy_opt(s_bytes.as_ptr().cast(), dst, s_bytes.len());
        }
        let idx = dr.n as usize;
        opt_slice_mut(dr.str_arr, dr.cap as usize)[idx] = dst;
        opt_slice_mut(dr.len, dr.cap as usize)[idx] = len;
        dr.n += 1;
        opt_slice_mut(dr.slot, dr.nslot as usize)[slot_idx] = dr.n;
        dr.n - 1
    }
}
pub fn sift_rs_f2a_scope_dict_get(m: &SiftScopeMetaC, code: u32) -> Result<Option<SectionBytes<'_>>, SiftError> {
    let sec = m.dict.get();
    let wide = m.hdr.flags & SIFT_SMETA_DICT64 != 0;
    let n: u32 = sec.read(0)?;
    if 4 + (u64::from(n) + 1) * (if wide { 8 } else { 4 }) > sec.len() {
        return Err(SiftError::invariant("scope object: invalid dictionary size"));
    }
    if code >= n {
        return Ok(None);
    }
    let [a, b] = if wide {
        sec.read::<[u64; 2]>(4 + u64::from(code) * 8)?
    } else {
        sec.read::<[u32; 2]>(4 + u64::from(code) * 4)?.map(u64::from)
    };
    let (off, len) = sdict_validate_entry(sec.len(), n, wide, a, b).map_err(SiftError::invariant)?;
    sec.view(off, u64::from(len)).map(Some)
}
pub fn sift_rs_f2a_scope_dict_count(m: &SiftScopeMetaC) -> Result<u32, SiftError> {
    let sec = m.dict.get();
    if sec.len() < 4 { Ok(0) } else { sec.read(0) }
}
pub fn sift_rs_f2a_scope_dict_find(m: &SiftScopeMetaC, target: &[u8]) -> Result<Option<u32>, SiftError> {
    for code in 0..sift_rs_f2a_scope_dict_count(m)? {
        if sift_rs_f2a_scope_dict_get(m, code)?.is_some_and(|s| *s == *target) {
            return Ok(Some(code));
        }
    }
    Ok(None)
}
