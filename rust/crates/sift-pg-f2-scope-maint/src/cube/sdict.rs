use crate::c::sift_host_hash_bytes;
use crate::f2::cube::abi::{
    SiftScopeDictC, sift_f2a_bytes_read, sift_f2a_bytes_view, sift_f2a_meta_dict_info,
    sift_f2a_section_len,
};
use crate::f2::cube::{palloc_in, pfree, regrow_in, set_err};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostMemCtx, SiftStatus};
use sift_f2_cube::read_mask::{
    DictProbeResult, sdict_find_empty_slot, sdict_probe_slots, sdict_rehash_into,
    sdict_validate_entry,
};
pub unsafe fn sift_sdict_init(d: *mut SiftScopeDictC, mcxt: *mut HostMemCtx) {
    if d.is_null() {
        return;
    }
    unsafe {
        ptr::write_bytes(d, 0, 1);
        (*d).mcxt = mcxt;
    }
}
fn sdict_rehash(d: &mut SiftScopeDictC, nslot: u32) {
    let bytes = (nslot as usize) * size_of::<u32>();
    unsafe {
        let slot = palloc_in(d.mcxt, bytes, true).cast::<u32>();
        let new_slots = slice::from_raw_parts_mut(slot, nslot as usize);
        let strs = if d.n == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(d.str_arr, d.n as usize)
        };
        let lens = if d.n == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(d.len, d.n as usize)
        };
        sdict_rehash_into(new_slots, d.n, |c| {
            sift_host_hash_bytes(strs[c as usize].cast::<u8>(), lens[c as usize] as usize)
        });
        if !d.slot.is_null() {
            pfree(d.slot);
        }
        d.slot = slot;
        d.nslot = nslot;
    }
}
pub unsafe fn sift_sdict_intern(d: *mut SiftScopeDictC, s: *const c_char, len: u32) -> u32 {
    unsafe {
        let dr = &mut *d;
        if dr.nslot == 0 {
            sdict_rehash(dr, 64);
        }
        let hash = sift_host_hash_bytes(s.cast::<u8>(), len as usize);
        let s_bytes = if len == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(s.cast::<u8>(), len as usize)
        };
        let slots = slice::from_raw_parts(dr.slot, dr.nslot as usize);
        let strs = if dr.n == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(dr.str_arr, dr.n as usize)
        };
        let lens = if dr.n == 0 {
            &[][..]
        } else {
            slice::from_raw_parts(dr.len, dr.n as usize)
        };
        let mut slot_idx = match sdict_probe_slots(slots, hash, |c| {
            let cu = c as usize;
            if lens[cu] != len {
                return false;
            }
            if len == 0 {
                return true;
            }
            slice::from_raw_parts(strs[cu].cast::<u8>(), len as usize) == s_bytes
        }) {
            DictProbeResult::Found(code) => return code,
            DictProbeResult::EmptySlot(idx) => idx,
        };
        if dr.n == dr.cap {
            let cap = if dr.cap == 0 { 64 } else { dr.cap * 2 };
            dr.str_arr = regrow_in(
                dr.mcxt,
                dr.str_arr.cast(),
                (cap as usize) * size_of::<*mut c_char>(),
            )
            .cast::<*mut c_char>();
            dr.len =
                regrow_in(dr.mcxt, dr.len.cast(), (cap as usize) * size_of::<u32>()).cast::<u32>();
            dr.cap = cap;
        }
        if (dr.n + 1) * 2 > dr.nslot {
            sdict_rehash(dr, dr.nslot * 2);
            let slots_after = slice::from_raw_parts(dr.slot, dr.nslot as usize);
            slot_idx = sdict_find_empty_slot(slots_after, hash);
        }
        let dst = palloc_in(dr.mcxt, (len as usize) + 1, false).cast::<c_char>();
        if len > 0 && !dst.is_null() {
            ptr::copy_nonoverlapping(s, dst, len as usize);
        }
        let idx = dr.n as usize;
        *dr.str_arr.add(idx) = dst;
        *dr.len.add(idx) = len;
        dr.n += 1;
        *dr.slot.add(slot_idx) = dr.n;
        dr.n - 1
    }
}
pub unsafe fn sift_rs_f2a_scope_dict_get(
    m: *const c_void,
    code: u32,
    len_out: &mut u32,
    owned: &mut *mut c_char,
    out_ptr: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut sec = ptr::null();
        let mut wide = false;
        let mut n: u32 = 0;
        let slen = {
            sift_f2a_meta_dict_info(m.cast(), &mut sec, &mut wide);
            let slen = sift_f2a_section_len(sec);
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_bytes_read(sec, 0, 4, ptr::from_mut(&mut n).cast())
            ));
            slen
        };
        let off_sz: u64 = if wide { 8 } else { 4 };
        if 4u64 + (u64::from(n) + 1) * off_sz > slen {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope object: invalid dictionary size",
            );
        }
        if code >= n {
            *out_ptr = ptr::null();
            return SiftStatus::Ok;
        }
        let (a, b) = if wide {
            let pair: [u64; 2] = match crate::f2::cube::read_pod(sec, 4 + u64::from(code) * 8, err)
            {
                Ok(v) => v,
                Err(st) => return st,
            };
            (pair[0], pair[1])
        } else {
            let pair: [u32; 2] = match crate::f2::cube::read_pod(sec, 4 + u64::from(code) * 4, err)
            {
                Ok(v) => v,
                Err(st) => return st,
            };
            (u64::from(pair[0]), u64::from(pair[1]))
        };
        let (byte_off, sl) = match sdict_validate_entry(slen, n, wide, a, b) {
            Ok(v) => v,
            Err(msg) => return set_err(err, SiftStatus::ErrInvariant, msg),
        };
        *len_out = sl;
        crate::status_of(
            err,
            sift_f2a_bytes_view(sec, byte_off, u64::from(sl), owned, out_ptr),
        )
    })
}
pub unsafe fn sift_rs_f2a_scope_dict_count(
    m: *const c_void,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut sec = ptr::null();
        let mut wide = false;
        unsafe {
            sift_f2a_meta_dict_info(m.cast(), &mut sec, &mut wide);
            let slen = sift_f2a_section_len(sec);
            if slen < 4 {
                *out = 0;
                return SiftStatus::Ok;
            }
            let mut n = 0u32;
            let st = crate::status_of(
                err,
                sift_f2a_bytes_read(sec, 0, 4, ptr::from_mut(&mut n).cast()),
            );
            if st.is_ok() {
                *out = n;
            }
            st
        }
    })
}
pub unsafe fn sift_rs_f2a_scope_dict_find(
    m: *const c_void,
    s: *const c_char,
    len: u32,
    out: &mut i64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut n = 0u32;
        let target = unsafe {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_dict_count(m, &mut n)
            ));
            if len == 0 {
                &[][..]
            } else {
                slice::from_raw_parts(s.cast::<u8>(), len as usize)
            }
        };
        for code in 0..n {
            let mut owned = ptr::null_mut();
            let mut clen = 0u32;
            let mut p = ptr::null();
            let matched = unsafe {
                let st2 = crate::status_of(
                    err,
                    sift_rs_f2a_scope_dict_get(m, code, &mut clen, &mut owned, &mut p),
                );
                if !st2.is_ok() {
                    pfree(owned);
                    return st2;
                }
                let eq = !p.is_null()
                    && clen == len
                    && (len == 0 || slice::from_raw_parts(p.cast::<u8>(), len as usize) == target);
                if !owned.is_null() {
                    pfree(owned);
                }
                eq
            };
            if matched {
                *out = i64::from(code);
                return SiftStatus::Ok;
            }
        }
        *out = -1;
        SiftStatus::Ok
    })
}
