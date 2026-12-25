//! Live Rust C-ABI cutover for `src/agg/group/spill.c` (bytes, keys, own records, reset).

use crate::r3_aex_ffi::group_rows_abi::AGG_RESET_RECYCLE;
use crate::r3_aex_ffi::group_rows_abi::G_BUDGET;
use crate::r3_aex_ffi::group_rows_abi::G_FOLD;
use crate::r3_aex_ffi::group_rows_abi::G_GEN;
use crate::r3_aex_ffi::group_rows_abi::G_GKEYS;
use crate::r3_aex_ffi::group_rows_abi::G_NDIST;
use crate::r3_aex_ffi::group_rows_abi::G_NSETS;
use crate::r3_aex_ffi::group_rows_abi::G_SLOTS;
use crate::r3_aex_ffi::group_rows_abi::G_SPEC;
use crate::r3_aex_ffi::group_rows_abi::G_SPILLED;
use crate::r3_aex_ffi::group_rows_abi::G_TX;
use crate::r3_aex_ffi::group_rows_abi::HT_COUNT;
use crate::r3_aex_ffi::group_rows_abi::SET_HT;
use crate::r3_aex_ffi::group_rows_abi::SET_KIDX;
use crate::r3_aex_ffi::group_rows_abi::SET_NK;
use crate::r3_aex_ffi::group_rows_abi::SET_TLHT;
use crate::r3_aex_ffi::group_rows_abi::SPEC_NAGGS;
use crate::r3_aex_ffi::group_rows_abi::TARENA_CAP;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use super::group_spill_abi::*;
use super::group_spill_ops::sift_rs_group_mem_check;
use crate::c_host::sift_host_check_interrupts;
use crate::flip5_agg_exec::{sift_host_alloc_huge, write_err_buf};

/// # Safety
/// `g` must be valid per the C-ABI contract.
pub unsafe extern "C" fn group_group_bytes(g: *const c_void) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let chunk = batch_chunk_cap_impl(g) as u32;
        let tx_cap: u64 = rd(fp(g, G_TX), TARENA_CAP);
        let code_cap: u32 = rd(g, G_CODE_CAP);
        let gkeys: *const c_void = rd(g, G_GKEYS);
        let wb_cap = rd::<usize>(fp(g, G_WB), WB_CAP) as u64;
        let agen: *const c_void = rd(g, G_GEN);
        let mut bytes = tx_cap
            + (code_cap as u64) * (SIZEOF_CODE_SLOT + SIZEOF_CODE_EPOCH)
            + if !gkeys.is_null() {
                sift_agg_genkeys_bytes(gkeys)
            } else {
                0
            }
            + wb_cap;
        if !agen.is_null() {
            bytes += agg_gen_bytes(agen);
        }
        let nsets: i32 = rd(g, G_NSETS);
        for s in 0..nsets {
            let set = set_at(g, s);
            let nk: i32 = rd(set, SET_NK);
            if nk == 0 {
                continue;
            }
            let tlht: *const c_void = rd(set, SET_TLHT);
            if !tlht.is_null() {
                bytes += sift_tlht_bytes(tlht.cast());
            } else {
                let ht = fp(set, SET_HT);
                bytes += ht_bytes(ht);
                let count: u32 = rd(ht, HT_COUNT);
                let grow_at: u32 = rd(ht, HT_GROW_AT);
                let capacity: u32 = rd(ht, HT_CAPACITY);
                let inline_ext: bool = rd(ht, HT_INLINE_EXT);
                let ext_cap: u32 = rd(ht, HT_EXT_CAP);
                let ext_stride: u32 = rd(ht, HT_EXT_STRIDE);
                if count + chunk > grow_at {
                    bytes += 2 * (capacity as u64) * (SIZEOF_SLOT64 + 1);
                }
                if !inline_ext && count + chunk > ext_cap {
                    bytes += 2 * (ext_cap as u64) * (ext_stride as u64);
                }
            }
        }
        bytes
    }
}

/// # Safety
/// `g` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_live_bytes(g: *const c_void) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let mut bytes: u64 = 0;
        let nsets: i32 = rd(g, G_NSETS);
        let ndist: i32 = rd(g, G_NDIST);
        for s in 0..nsets {
            let set = set_at(g, s);
            let dist: *const c_void = rd(set, SET_DSTATE_DIST);
            if !dist.is_null() {
                bytes += sift_distinct_bytes(dist);
            }
            bytes += super::group_dist_ops::sum_ptr_table_bytes(
                rd(set, SET_DSTATE_FLAT),
                ndist as usize,
                sift_du64_bytes,
            );
            bytes += super::group_dist_ops::sum_ptr_table_bytes(
                rd(set, SET_DSTATE_GFLAT),
                ndist as usize,
                sift_du64g_bytes,
            );
            let dict: *const u8 = rd(set, SET_DSTATE_DICT);
            if !dict.is_null() {
                for k in 0..ndist {
                    let seen: *const c_void =
                        rd(dict.add((k as usize) * SIZEOF_DICT_ELEM).cast(), DICT_SEEN);
                    if !seen.is_null() {
                        bytes += sift_dictseen_bytes(seen);
                    }
                }
            }
            bytes += group_dist_tiered_live_bytes(g.cast(), set.cast());
        }
        bytes
    }
}

/// # Safety
/// `g` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_dist_bytes(g: *const c_void) -> u64 {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let cur = sift_rs_group_dist_live_bytes(g);
        let peak: u64 = rd(g, G_DIST_PEAK_BYTES);
        peak.max(cur)
    }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn group_slot_keys(
    g: *const c_void,
    set: *const c_void,
    _ht: *const c_void,
    s: *const c_void,
    key: *mut i64,
    str_in: *mut SiftAggStrIn,
    nulls: *mut u64,
) {
    // SAFETY: Caller supplies valid pointers to SiftAggGroup, AggSet, slot, and output arrays.
    unsafe {
        *nulls = 0;
        let nk: i32 = rd(set, SET_NK);
        let kidx = fp(set, SET_KIDX).cast::<i32>();
        for i in 0..nk {
            let k = *kidx.add(i as usize);
            *str_in.add(k as usize) = SiftAggStrIn::default();
        }
        let packed: bool = rd(set, SET_PACKED);
        let wide: bool = rd(set, SET_WIDE);
        if packed {
            let pack = fp(set, SET_PACK);
            let skey = fp(s, SLOT_KEY);
            for i in 0..nk {
                let mut x: i64 = 0;
                if !sift_pack_get(pack.cast(), skey.cast(), i, &mut x) {
                    *nulls |= 1u64 << i;
                }
                let k = *kidx.add(i as usize);
                *key.add(k as usize) = x;
            }
        } else if !wide {
            let skey = fp(s, SLOT_KEY).cast::<i64>();
            let k0 = *kidx;
            *key.add(k0 as usize) = *skey;
            *nulls = u64::from(*skey.add(1) != 0);
        } else {
            let mut wlen: u32 = 0;
            let mut p = ht_wide_key(s, &mut wlen);
            let key_nulls: u64 = rd(fp(s, SLOT_KEY), 8);
            *nulls = key_nulls;
            let spec: *const c_void = rd(g, G_SPEC);
            for i in 0..nk {
                let k = *kidx.add(i as usize);
                if ((key_nulls >> i) & 1) != 0 {
                    continue;
                }
                if sift_r3_sp_agg_class(key_typid(spec, k)) == (SAGG_C_TEXT as i32) {
                    let mut n: u32 = 0;
                    ptr::copy_nonoverlapping(p, (&raw mut n).cast::<u8>(), 4);
                    *str_in.add(k as usize) = SiftAggStrIn {
                        p: p.add(4).cast::<c_char>(),
                        len: n,
                    };
                    p = p.add(4 + n as usize);
                } else {
                    let mut v: i64 = 0;
                    ptr::copy_nonoverlapping(p, (&raw mut v).cast::<u8>(), 8);
                    *key.add(k as usize) = v;
                    p = p.add(8);
                }
            }
        }
    }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_slot_of(
    g: *mut c_void,
    set: *mut c_void,
    ht: *mut c_void,
    key: *const i64,
    str_in: *const SiftAggStrIn,
    nulls: u64,
    out_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers; PG calls are wrapped in SIFT_HOST_TRY trampolines.
    unsafe {
        let st = sift_r3_sp_ht_reserve(ht, 1, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let nk: i32 = rd(set, SET_NK);
        let kidx = fp(set, SET_KIDX).cast::<i32>();
        let packed: bool = rd(set, SET_PACKED);
        let wide: bool = rd(set, SET_WIDE);
        if packed {
            let mut x = [0i64; SIFT_PACK_MAX_KEYS];
            for i in 0..nk {
                x[i as usize] = *key.add(*kidx.add(i as usize) as usize);
            }
            let hash_ptr = fpm(g, G_HASH).cast::<u64>();
            let ikey_ptr = fpm(g, G_IKEY);
            let slots_ptr = fpm(g, G_SLOTS).cast::<*mut c_void>();
            *hash_ptr = sift_pack_key(fp(set, SET_PACK).cast(), x.as_ptr(), nulls, ikey_ptr.cast());
            let st = sift_r3_sp_ht_upsert_batch(ht, hash_ptr, ikey_ptr, 1, slots_ptr, err);
            if st != SiftStatus::Ok {
                return st;
            }
            *out_slot = *slots_ptr;
            return SiftStatus::Ok;
        }
        if wide {
            let kbuf = fpm(g, G_KBUF);
            wr::<usize>(kbuf, HB_LEN, 0);
            for i in 0..nk {
                if ((nulls >> i) & 1) == 0 {
                    let k = *kidx.add(i as usize) as usize;
                    let s = if str_in.is_null() {
                        None
                    } else {
                        Some(&*str_in.add(k))
                    };
                    let st = if let Some(s) = s.filter(|s| !s.p.is_null()) {
                        sift_r3_sp_append_key_str(g, s.p, s.len, err)
                    } else {
                        let v = *key.add(k);
                        sift_r3_sp_hbytes_put(kbuf, (&raw const v).cast(), 8, err)
                    };
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            }
            let klen: usize = rd(kbuf, HB_LEN);
            let kdata: *const c_void = if klen > 0 {
                rd::<*const c_void>(kbuf, HB_BUF)
            } else {
                ptr::null()
            };
            let h = aggk_hash1(sift_aggk_hash_bytes(kdata, klen as u32) ^ nulls);
            return sift_r3_sp_ht_upsert_wide(ht, h, kdata, klen as u32, nulls, out_slot, err);
        }
        let x = if (nulls & 1) != 0 {
            0i64
        } else {
            *key.add(*kidx as usize)
        };
        let ikey_ptr = fpm(g, G_IKEY).cast::<i64>();
        *ikey_ptr = x;
        *ikey_ptr.add(1) = (nulls & 1) as i64;
        let hash_ptr = fpm(g, G_HASH).cast::<u64>();
        *hash_ptr = aggk_hash1(x as u64);
        let slots_ptr = fpm(g, G_SLOTS).cast::<*mut c_void>();
        let st = sift_r3_sp_ht_upsert_batch(ht, hash_ptr, ikey_ptr.cast(), 1, slots_ptr, err);
        if st != SiftStatus::Ok {
            return st;
        }
        *out_slot = *slots_ptr;
        SiftStatus::Ok
    }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_keys_put(
    g: *const c_void,
    set: *const c_void,
    key: *const i64,
    str_in: *const SiftAggStrIn,
    nulls: u64,
    out: *mut c_void,
    out_hash: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers; hbytes/genkeys writes are wrapped in SIFT_HOST_TRY.
    unsafe {
        let mut hash = aggk_hash1(nulls);
        let nk: i32 = rd(set, SET_NK);
        let kidx = fp(set, SET_KIDX).cast::<i32>();
        let gkeys: *const c_void = rd(g, G_GKEYS);
        for i in 0..nk {
            let k = *kidx.add(i as usize);
            if ((nulls >> i) & 1) != 0 {
                continue;
            }
            let kh = if is_generic(g, k) {
                let code = *key.add(k as usize);
                let kh = u64::from(sift_agg_genkeys_hash(gkeys, k, code));
                let st = sift_r3_sp_genkeys_put(gkeys, k, code, out, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                kh
            } else {
                let s = &*str_in.add(k as usize);
                if !s.p.is_null() {
                    let kh = sift_aggk_hash_bytes(s.p.cast(), s.len);
                    let st = sift_r3_sp_hbytes_put(out, (&raw const s.len).cast(), 4, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    let st = sift_r3_sp_hbytes_put(out, s.p.cast(), s.len as usize, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    kh
                } else {
                    let v = *key.add(k as usize);
                    let kh = aggk_hash1(v as u64);
                    let st = sift_r3_sp_hbytes_put(out, (&raw const v).cast(), 8, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                    kh
                }
            };
            hash = aggk_hash1(hash ^ kh);
        }
        *out_hash = hash;
        SiftStatus::Ok
    }
}

/// # Safety
/// `g`, `set`, `ht`, `p`, `out_slot`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_keys_take(
    g: *mut c_void,
    set: *mut c_void,
    ht: *mut c_void,
    nulls: u64,
    p: *mut *const c_char,
    out_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers and record stream cursor.
    unsafe {
        let mut at = *p;
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut str_in = [SiftAggStrIn::default(); SIFT_AGG_MAX_KEYS];
        let nk: i32 = rd(set, SET_NK);
        let kidx = fp(set, SET_KIDX).cast::<i32>();
        let spec: *const c_void = rd(g, G_SPEC);
        let gkeys: *mut c_void = rd(g, G_GKEYS);
        for i in 0..nk {
            let k = *kidx.add(i as usize);
            str_in[k as usize] = SiftAggStrIn::default();
            key[k as usize] = 0;
            if ((nulls >> i) & 1) != 0 {
                continue;
            }
            if is_generic(g, k) {
                let st = sift_r3_sp_genkeys_get(gkeys, k, &mut at, &mut key[k as usize], err);
                if st != SiftStatus::Ok {
                    return st;
                }
            } else if sift_r3_sp_agg_class(key_typid(spec, k)) == (SAGG_C_TEXT as i32) {
                let mut n: u32 = 0;
                ptr::copy_nonoverlapping(at.cast::<u8>(), (&raw mut n).cast::<u8>(), 4);
                str_in[k as usize] = SiftAggStrIn {
                    p: at.add(4),
                    len: n,
                };
                at = at.add(4 + n as usize);
            } else {
                let mut v: i64 = 0;
                ptr::copy_nonoverlapping(at.cast::<u8>(), (&raw mut v).cast::<u8>(), 8);
                key[k as usize] = v;
                at = at.add(8);
            }
        }
        *p = at;
        sift_rs_group_slot_of(
            g,
            set,
            ht,
            key.as_ptr(),
            str_in.as_ptr(),
            nulls,
            out_slot,
            err,
        )
    }
}

unsafe fn same_text(g: *const c_void, ext: *const u8, j: i32) -> i32 {
    // SAFETY: ext points to a valid state block of g.
    unsafe {
        let spec: *const c_void = rd(g, G_SPEC);
        let off: *const u32 = rd(g, G_OFF);
        let a = ptr::read(
            ext.add(*off.add(j as usize) as usize)
                .cast::<SiftTextSlot>(),
        );
        for i in 0..j {
            let call = call_at(spec, i);
            let b_ptr = ext.add(*off.add(i as usize) as usize);
            let b = ptr::read(b_ptr.cast::<SiftTextSlot>());
            if tx_external(call, b_ptr.cast()) && b.v1 == a.v1 {
                let n = a.v1 as usize;
                let s1 = core::slice::from_raw_parts(b.v0 as usize as *const u8, n);
                let s2 = core::slice::from_raw_parts(a.v0 as usize as *const u8, n);
                if s1 == s2 {
                    return i;
                }
            }
        }
        -1
    }
}

unsafe fn record_text(
    g: *const c_void,
    states: *const u8,
    mut base: *const c_char,
    i: i32,
) -> *const c_char {
    // SAFETY: states and base point into a serialized own record.
    unsafe {
        let spec: *const c_void = rd(g, G_SPEC);
        let off: *const u32 = rd(g, G_OFF);
        for j in 0..i {
            let t = ptr::read_unaligned(
                states
                    .add(*off.add(j as usize) as usize)
                    .cast::<SiftTextSlot>(),
            );
            if tx_external(call_at(spec, j), (&raw const t).cast())
                && (t.pad >> TSLOT_SAME_SHIFT) == 0
            {
                base = base.add((t.v1 as u32) as usize);
            }
        }
        base
    }
}

/// # Safety
/// `sh`, `ht`, `put_fn`, `arg`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_own_flush(
    sh: *const c_void,
    ht: *const c_void,
    put_fn: *mut c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: sh points to AggSet.shape; all PG calls go through SIFT_HOST_TRY trampolines.
    unsafe {
        let set = sh.cast::<u8>().sub(SET_SHAPE).cast::<c_void>().cast_mut();
        let g: *mut c_void = rd(set, SET_OWNER);
        let spec: *const c_void = rd(g, G_SPEC);
        let naggs: i32 = rd(spec, SPEC_NAGGS);
        let stride: u32 = rd(g, G_STRIDE);
        let off: *const u32 = rd(g, G_OFF);
        let agen: *mut c_void = rd(g, G_GEN);
        let mut out_hb = [0u8; SIZEOF_HUGE_BYTES];
        let out_ptr = out_hb.as_mut_ptr().cast::<c_void>();
        let st = sift_r3_sp_hbytes_init_cur(out_ptr, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut str_in = [SiftAggStrIn::default(); SIFT_AGG_MAX_KEYS];
        let cap: u32 = rd(ht, HT_CAPACITY);
        let slots: *const u8 = rd(ht, HT_SLOTS);
        let mut idx = ht_next_occupied(ht, 0);
        while idx < cap {
            let st = sift_host_check_interrupts(err);
            if st != SiftStatus::Ok {
                return st;
            }
            let s = slots
                .add((idx as usize) * (SIZEOF_SLOT64 as usize))
                .cast::<c_void>();
            let ext = ht_ext(ht, s);
            let mut nulls: u64 = 0;
            let mut hash: u64 = 0;
            group_slot_keys(
                g,
                set,
                ht,
                s,
                key.as_mut_ptr(),
                str_in.as_mut_ptr(),
                &mut nulls,
            );
            wr::<usize>(out_ptr, HB_LEN, 0);
            let st = sift_r3_sp_hbytes_room_zero(out_ptr, OWN_HDR, err);
            if st != SiftStatus::Ok {
                return st;
            }
            wr::<usize>(out_ptr, HB_LEN, OWN_HDR);
            let st = sift_r3_sp_hbytes_put(out_ptr, ext.cast(), stride as usize, err);
            if st != SiftStatus::Ok {
                return st;
            }
            let st = sift_rs_group_keys_put(
                g,
                set,
                key.as_ptr(),
                str_in.as_ptr(),
                nulls,
                out_ptr,
                &mut hash,
                err,
            );
            if st != SiftStatus::Ok {
                return st;
            }
            for j in 0..naggs {
                let acc = ext.add(*off.add(j as usize) as usize);
                if !tx_external(call_at(spec, j), acc.cast()) {
                    continue;
                }
                let same = same_text(g, ext, j);
                let out_buf: *mut u8 = rd(out_ptr, HB_BUF);
                let dst_ts = out_buf
                    .add(OWN_HDR + (*off.add(j as usize) as usize))
                    .cast::<SiftTextSlot>();
                (*dst_ts).pad = ((same + 1) as i64) << TSLOT_SAME_SHIFT;
                (*dst_ts).v0 = 0;
                if same < 0 {
                    let ts = ptr::read(acc.cast::<SiftTextSlot>());
                    let st = sift_r3_sp_hbytes_put(
                        out_ptr,
                        ts.v0 as usize as *const c_void,
                        (ts.v1 as u32) as usize,
                        err,
                    );
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            }
            if !agen.is_null() {
                let gen_agg: *const *const c_void = rd(agen, GEN_AGG);
                for j in 0..naggs {
                    if !(*gen_agg.add(j as usize)).is_null() {
                        let acc = ext.add(*off.add(j as usize) as usize);
                        let st = sift_r3_sp_agg_gen_state_put(agen, j, acc.cast(), out_ptr, err);
                        if st != SiftStatus::Ok {
                            return st;
                        }
                    }
                }
            }
            while !rd::<usize>(out_ptr, HB_LEN).is_multiple_of(8) {
                let st = sift_r3_sp_hbytes_put1(out_ptr, 0, err);
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            let out_len: usize = rd(out_ptr, HB_LEN);
            if out_len > u32::MAX as usize {
                let msg = format!("a group record of {out_len} bytes is over 4 GB");
                write_err_buf(
                    err,
                    SiftStatus::ErrLimit,
                    &msg,
                    None,
                    Some("Use shorter or fewer key and aggregate columns."),
                );
                return SiftStatus::ErrLimit;
            }
            let out_buf: *mut u8 = rd(out_ptr, HB_BUF);
            let len32 = out_len as u32;
            ptr::copy_nonoverlapping((&raw const len32).cast::<u8>(), out_buf, 4);
            let kind32 = SIFT_REC_OWN;
            ptr::copy_nonoverlapping((&raw const kind32).cast::<u8>(), out_buf.add(4), 4);
            ptr::copy_nonoverlapping((&raw const hash).cast::<u8>(), out_buf.add(8), 8);
            ptr::copy_nonoverlapping((&raw const nulls).cast::<u8>(), out_buf.add(16), 8);
            let st = sift_r3_sp_own_put_cb(put_fn, arg, hash, out_buf, len32, err);
            if st != SiftStatus::Ok {
                return st;
            }
            idx = ht_next_occupied(ht, idx + 1);
        }
        sift_r3_sp_hbytes_free(out_ptr, err)
    }
}

/// # Safety
/// `sh`, `m`, `rec`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_own_merge(
    sh: *const c_void,
    m: *mut c_void,
    rec: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: sh points to AggSet.shape; m points to SiftRecMerge; rec is an OWN_REC.
    unsafe {
        let set = sh.cast::<u8>().sub(SET_SHAPE).cast::<c_void>().cast_mut();
        let g: *mut c_void = rd(set, SET_OWNER);
        let spec: *const c_void = rd(g, G_SPEC);
        let naggs: i32 = rd(spec, SPEC_NAGGS);
        let stride: u32 = rd(g, G_STRIDE);
        let off: *const u32 = rd(g, G_OFF);
        let agen: *mut c_void = rd(g, G_GEN);
        let mut nulls: u64 = 0;
        ptr::copy_nonoverlapping(rec.add(16), (&raw mut nulls).cast::<u8>(), 8);
        let m_ht: *mut c_void = rd(m, MERGE_HT);
        let mut ext_copy: *mut c_void = rd(m, MERGE_EXT_COPY);
        if ext_copy.is_null() {
            let ht_cxt: *mut c_void = rd(m_ht, HT_CXT);
            ext_copy = sift_host_alloc_huge(ht_cxt.cast(), stride as usize, 16, false, err);
            if ext_copy.is_null() {
                return SiftStatus::ErrOom;
            }
            wr(m, MERGE_EXT_COPY, ext_copy);
        }
        ptr::copy_nonoverlapping(rec.add(OWN_HDR), ext_copy.cast::<u8>(), stride as usize);
        let mut at = rec.add(OWN_HDR + stride as usize).cast::<c_char>();
        let mut slot: *mut c_void = ptr::null_mut();
        let st = sift_rs_group_keys_take(g, set, m_ht, nulls, &mut at, &mut slot, err);
        if st != SiftStatus::Ok {
            return st;
        }
        let dst = ht_ext(m_ht, slot);
        let first = at;
        let src_bytes = ext_copy.cast::<u8>();
        for j in 0..naggs {
            let call = call_at(spec, j);
            let s_acc = src_bytes.add((j as usize) * SIZEOF_AGG_ACC);
            let ts = ptr::read(s_acc.cast::<SiftTextSlot>());
            if is_text_slot(call) && ts.n > 0 {
                let inl = (ts.pad & SIFT_TSLOT_INLINE) != 0;
                let same = ts.pad >> TSLOT_SAME_SHIFT;
                let bytes = if inl {
                    s_acc.add(8).cast::<c_char>()
                } else if same > 0 {
                    record_text(g, rec.add(OWN_HDR), first, (same - 1) as i32)
                } else {
                    at
                };
                let d_acc = dst.add(*off.add(j as usize) as usize);
                let st = sift_r3_sp_ext_merge_text(g, call, d_acc.cast(), s_acc.cast(), bytes, err);
                if st != SiftStatus::Ok {
                    return st;
                }
                if !inl && same == 0 {
                    at = at.add((ts.v1 as u32) as usize);
                }
            }
        }
        let gen_agg: *const *const c_void = if !agen.is_null() {
            rd(agen, GEN_AGG)
        } else {
            ptr::null()
        };
        for j in 0..naggs {
            let d_acc = dst.add(*off.add(j as usize) as usize);
            let s_acc = src_bytes.add((j as usize) * SIZEOF_AGG_ACC);
            if !gen_agg.is_null() && !(*gen_agg.add(j as usize)).is_null() {
                let mut next_at: *const c_char = ptr::null();
                let st = sift_r3_sp_agg_gen_state_take(
                    agen,
                    j,
                    d_acc.cast(),
                    s_acc.cast(),
                    at,
                    &mut next_at,
                    err,
                );
                if st != SiftStatus::Ok {
                    return st;
                }
                at = next_at;
            } else {
                let call = call_at(spec, j);
                if !is_text_slot(call) {
                    let st = sift_r3_sp_merge_acc(g, call, d_acc.cast(), s_acc.cast(), err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            }
        }
        sift_rs_group_mem_check(g, false, err)
    }
}

unsafe fn recycle_sets(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup; all PG calls wrapped in SIFT_HOST_TRY.
    unsafe {
        if rd::<bool>(g, G_SPILLED) {
            write_err_buf(
                err,
                SiftStatus::ErrInvariant,
                "a state whose tables went to the spill was recycled",
                None,
                None,
            );
            return SiftStatus::ErrInvariant;
        }
        if rd::<bool>(g, G_FOLD_OWED) {
            write_err_buf(
                err,
                SiftStatus::ErrInvariant,
                "a state was recycled before its grouping sets were summed",
                None,
                None,
            );
            return SiftStatus::ErrInvariant;
        }
        let nsets: i32 = rd(g, G_NSETS);
        let spec: *const c_void = rd(g, G_SPEC);
        let naggs: i32 = rd(spec, SPEC_NAGGS);
        for s in 0..nsets {
            let set = set_at_mut(g, s);
            let st = sift_r3_sp_compact_free(set, err);
            if st != SiftStatus::Ok {
                return st;
            }
            if rd::<i32>(set, SET_NK) == 0 {
                let plain: *mut u8 = rd(set, SET_PLAIN);
                ptr::write_bytes(plain, 0, (naggs.max(1) as usize) * SIZEOF_AGG_ACC);
            } else {
                let st = sift_r3_sp_ht_clear(fpm(set, SET_HT), err);
                if st != SiftStatus::Ok {
                    return st;
                }
            }
            wr::<bool>(set, SET_PLAIN_ROW, false);
            wr::<bool>(set, SET_EMITTED, false);
            wr::<u16>(set, SET_LAST_NG, 0);
            wr::<u16>(set, SET_LAST_N, 0);
            wr::<u8>(set, SET_GID_SKIP, 0);
        }
        wr::<bool>(g, G_FOLD_OFF, false);
        let st = sift_r3_sp_dist_recycle(g, err);
        if st != SiftStatus::Ok {
            return st;
        }
        sift_r3_sp_bulk_free(g, err)
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_reset_state(
    g: *mut c_void,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let codes_in_flight: bool = rd(g, G_CODES_IN_FLIGHT);
        if mode != AGG_RESET_SPILL && codes_in_flight {
            write_err_buf(
                err,
                SiftStatus::ErrInvariant,
                "the values of the groups were given back while a batch holds their codes",
                None,
                None,
            );
            return SiftStatus::ErrInvariant;
        }
        if mode == AGG_RESET_RECYCLE {
            let st = recycle_sets(g, err);
            if st != SiftStatus::Ok {
                return st;
            }
        } else if mode == AGG_RESET_EXPORT {
            let fold: i32 = rd(g, G_FOLD);
            let fold_off: bool = rd(g, G_FOLD_OFF);
            let folded = fold >= 0 && !fold_off;
            let budget: u64 = rd(g, G_BUDGET);
            let dist_budget: u64 = rd(g, G_DIST_BUDGET);
            let avail = budget.saturating_sub(dist_budget);
            let nsets: i32 = rd(g, G_NSETS);
            let div = if folded { 1 } else { nsets.max(1) } as u64;
            let room = avail / div / 2;
            let stride: u32 = rd(g, G_STRIDE);
            let cap = prevpower2_32(
                SIFT_HT_MIN_SLOTS
                    .max((room / (SIZEOF_SLOT64 + 1 + stride as u64)).min(SIFT_SPILL_LOCAL_CAP))
                    as u32,
            );
            for s in 0..nsets {
                let set = set_at_mut(g, s);
                if rd::<i32>(set, SET_NK) > 0 {
                    let target = if folded && s != fold {
                        SIFT_HT_MIN_SLOTS as u32
                    } else {
                        cap
                    };
                    let st = sift_r3_sp_ht_shrink_to(fpm(set, SET_HT), target, err);
                    if st != SiftStatus::Ok {
                        return st;
                    }
                }
            }
        }
        let gkeys: *mut c_void = rd(g, G_GKEYS);
        if !gkeys.is_null() && !codes_in_flight {
            sift_agg_genkeys_reset(gkeys);
        }
        let agen: *mut c_void = rd(g, G_GEN);
        if !agen.is_null() {
            let st = if mode == AGG_RESET_RECYCLE {
                sift_r3_sp_agg_gen_restart(agen, err)
            } else {
                sift_r3_sp_agg_gen_release(agen, err)
            };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if mode == AGG_RESET_SPILL {
            sift_r3_sp_tx_reset(g, err)
        } else {
            sift_r3_sp_tarena_reset(fpm(g, G_TX), err)
        }
    }
}

pub(super) unsafe fn values_reset(g: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let nsets: i32 = rd(g, G_NSETS);
        for s in 0..nsets {
            let set = set_at(g, s);
            let cmp: *const c_void = rd(set, SET_CMP);
            let nk: i32 = rd(set, SET_NK);
            let cnt: u32 = rd(fp(set, SET_HT), HT_COUNT);
            if !cmp.is_null() || (nk > 0 && cnt > 0) {
                return SiftStatus::Ok;
            }
        }
        sift_rs_group_reset_state(g, AGG_RESET_SPILL, err)
    }
}

/// # Safety
/// `sh`, `err` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_own_begin(
    sh: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: sh points to AggSet.shape.
    unsafe {
        let set = sh.cast::<u8>().sub(SET_SHAPE).cast::<c_void>();
        let g: *mut c_void = rd(set, SET_OWNER);
        values_reset(g, err)
    }
}

/// # Safety
/// `sh` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_own_held(sh: *const c_void) -> u64 {
    // SAFETY: sh points to AggSet.shape.
    unsafe {
        let set = sh.cast::<u8>().sub(SET_SHAPE).cast::<c_void>();
        let g: *const c_void = rd(set, SET_OWNER);
        values_held(g)
    }
}
