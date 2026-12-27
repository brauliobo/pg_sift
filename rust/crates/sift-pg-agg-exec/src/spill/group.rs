//! Live Rust C-ABI cutover for `src/agg/group/spill.c` (bytes, keys, own records, reset).

use crate::abi::agg::CSiftHugeBytes;
use crate::abi::pg_leaves::c_try;
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::hash::table::{InsertKey, ht_probe_insert, reserve, upsert_batch};
use crate::spill::rows_abi::AGG_RESET_RECYCLE;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_host::SiftError;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::abi::vec::{sift_host_alloc_huge, write_err_buf};
use crate::c_host::sift_host_check_interrupts;
use crate::spill::group_abi::*;
use crate::spill::group_ops::sift_rs_group_mem_check;

/// # Safety
/// `g` must be valid per the C-ABI contract.
pub unsafe extern "C" fn group_group_bytes(g: *const c_void) -> u64 {
    let g = g.cast::<CSiftAggGroup>();
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let chunk = batch_chunk_cap_impl(g) as u32;
        let tx_cap = (*g).tx.cap;
        let code_cap = (*g).code_cap;
        let gkeys = (*g).gkeys;
        let wb_cap = (*g).wb.cap as u64;
        let agen = (*g).r#gen;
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
        let nsets = (*g).nsets;
        for s in 0..nsets {
            let set = set_at(g, s);
            let nk = (*set).nk;
            if nk == 0 {
                continue;
            }
            let tlht = (*set).tlht;
            if !tlht.is_null() {
                bytes += sift_tlht_bytes(tlht.cast());
            } else {
                let ht = &raw const (*set).ht;
                bytes += ht_bytes(&*ht);
                let count = (*ht).count;
                let grow_at = (*ht).grow_at;
                let capacity = (*ht).capacity;
                let inline_ext = (*ht).inline_ext;
                let ext_cap = (*ht).ext_cap;
                let ext_stride = (*ht).ext_stride;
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
pub unsafe fn sift_rs_group_dist_live_bytes(g: *const c_void) -> u64 {
    let g = g.cast::<CSiftAggGroup>();
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let mut bytes: u64 = 0;
        let nsets = (*g).nsets;
        let ndist = (*g).ndist;
        for s in 0..nsets {
            let set = set_at(g, s);
            let dist = (*set).dstate.dist;
            if !dist.is_null() {
                bytes += sift_distinct_bytes(dist);
            }
            bytes += crate::group::dist_ops::sum_ptr_table_bytes(
                (*set).dstate.flat.cast(),
                ndist as usize,
                sift_du64_bytes,
            );
            bytes += crate::group::dist_ops::sum_ptr_table_bytes(
                (*set).dstate.gflat.cast(),
                ndist as usize,
                sift_du64g_bytes,
            );
            let dict = (*set).dstate.dict;
            if !dict.is_null() {
                for k in 0..ndist {
                    let seen: *const c_void = (*dict.add(k as usize)).seen;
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
pub unsafe fn sift_rs_group_dist_bytes(g: *const c_void) -> u64 {
    let g = g.cast::<CSiftAggGroup>();
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let cur = sift_rs_group_dist_live_bytes(g.cast());
        let peak = (*g).dist_peak_bytes;
        peak.max(cur)
    }
}

/// # Safety
/// All pointer arguments must be valid per the C-ABI contract.
pub unsafe fn group_slot_keys(
    g: *const c_void,
    set: *const c_void,
    _ht: *const c_void,
    s: *const c_void,
    key: *mut i64,
    str_in: *mut SiftAggStrIn,
    nulls: *mut u64,
) {
    let set = set.cast::<CAggSet>();
    let g = g.cast::<CSiftAggGroup>();
    // SAFETY: Caller supplies valid pointers to SiftAggGroup, AggSet, slot, and output arrays.
    unsafe {
        *nulls = 0;
        let nk = (*set).nk;
        let kidx = (*set).kidx.as_ptr();
        for i in 0..nk {
            let k = *kidx.add(i as usize);
            *str_in.add(k as usize) = SiftAggStrIn::default();
        }
        let packed = (*set).packed;
        let wide = (*set).wide;
        if packed {
            let pack = (&raw const (*set).pack).cast::<c_void>();
            let skey = (&raw const (*s.cast::<CSiftAggSlot64>()).key).cast::<c_void>();
            for i in 0..nk {
                let mut x: i64 = 0;
                if !sift_pack_get(pack.cast(), skey.cast(), i, &mut x) {
                    *nulls |= 1u64 << i;
                }
                let k = *kidx.add(i as usize);
                *key.add(k as usize) = x;
            }
        } else if !wide {
            let skey = (&raw const (*s.cast::<CSiftAggSlot64>()).key).cast::<i64>();
            let k0 = *kidx;
            *key.add(k0 as usize) = *skey;
            *nulls = u64::from(*skey.add(1) != 0);
        } else {
            let mut wlen: u32 = 0;
            let mut p = ht_wide_key(s, &mut wlen);
            let key_nulls: u64 = (*s.cast::<CSiftAggSlot64>()).key[1];
            *nulls = key_nulls;
            let spec = (*g).spec;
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

pub(crate) unsafe fn prepare_inline_key(
    g: *mut CSiftAggGroup,
    set: *const CAggSet,
    key: *const i64,
    nulls: u64,
) {
    unsafe {
        let nk = (*set).nk as usize;
        let indices = &(&(*set).kidx)[..nk];
        if (*set).packed {
            let mut values = [0i64; SIFT_PACK_MAX_KEYS];
            for (dst, &k) in values.iter_mut().zip(indices) {
                *dst = *key.add(k as usize);
            }
            (*g).hash[0] = sift_pack_key(&(*set).pack, values.as_ptr(), nulls, &mut (*g).ikey[0]);
        } else {
            let value = if nulls & 1 != 0 {
                0
            } else {
                *key.add(indices[0] as usize) as u64
            };
            (*g).ikey[0].u64s = [value, nulls & 1];
            (*g).hash[0] = aggk_hash1(value);
        }
    }
}
pub(crate) unsafe fn insert_wide(
    ht: &mut CSiftSaltedHT,
    buf: &CSiftHugeBytes,
    nulls: u64,
) -> Result<*mut CSiftAggSlot64, SiftError> {
    unsafe {
        let len = buf.len as u32;
        let data = if len == 0 {
            ptr::null()
        } else {
            buf.buf.cast_const()
        };
        let hash = aggk_hash1(sift_aggk_hash_bytes(data.cast(), len) ^ nulls);
        let wide = InsertKey::Wide(data, len, ptr::null(), 0, nulls);
        let mut slot = ptr::null_mut();
        ht_probe_insert(ht, hash, wide, false, &mut false, &mut slot)?;
        Ok(slot)
    }
}
pub(crate) unsafe fn group_slot_of(
    g: *mut CSiftAggGroup,
    set: *const CAggSet,
    ht: *mut CSiftSaltedHT,
    key: *const i64,
    str_in: *const SiftAggStrIn,
    nulls: u64,
) -> Result<*mut CSiftAggSlot64, SiftError> {
    // SAFETY: The set selects valid keys, and the group owns the scratch arrays.
    unsafe {
        reserve(&mut *ht, 1)?;
        let nk = (*set).nk as usize;
        let indices = &(&(*set).kidx)[..nk];
        if (*set).wide && !(*set).packed {
            let buf = &raw mut (*g).kbuf;
            (*buf).len = 0;
            for (i, &k) in indices.iter().enumerate() {
                if nulls & (1 << i) != 0 {
                    continue;
                }
                let k = k as usize;
                if !str_in.is_null() && !(*str_in.add(k)).p.is_null() {
                    let text = &*str_in.add(k);
                    crate::leaf::append_text_key(buf, text.p.cast(), text.len)?;
                } else {
                    crate::leaf::append_bytes(buf, &(*key.add(k)).to_ne_bytes())?;
                }
            }
            return insert_wide(&mut *ht, &*buf, nulls);
        }
        prepare_inline_key(g, set, key, nulls);
        upsert_batch(
            &mut *ht,
            (*g).hash.as_ptr(),
            (*g).ikey.as_ptr().cast(),
            1,
            (*g).slots.as_mut_ptr(),
        )?;
        Ok((*g).slots[0])
    }
}

pub(crate) unsafe fn group_keys_put(
    g: *mut CSiftAggGroup,
    set: *const CAggSet,
    key: *const i64,
    str_in: *const crate::group::rec::CSiftAggStrIn,
    nulls: u64,
    out: *mut CSiftHugeBytes,
) -> Result<u64, sift_host::SiftError> {
    use crate::leaf::append_bytes;
    // SAFETY: kidx names valid entries in both key arrays, and out owns its byte storage.
    unsafe {
        let mut hash = aggk_hash1(nulls);
        let set = &*set;
        let gkeys = (*g).gkeys;
        for (i, &k) in set.kidx[..set.nk as usize].iter().enumerate() {
            if nulls & (1 << i) != 0 {
                continue;
            }
            let kh = if !gkeys.is_null() && sift_agg_genkeys_is(gkeys, k) {
                let code = *key.add(k as usize);
                let kh = u64::from(sift_agg_genkeys_hash(gkeys, k, code));
                crate::abi::pg_leaves::c_try(|| {
                    crate::host::sift_agg_genkeys_put(gkeys, k, code, out)
                })?;
                kh
            } else {
                let s = &*str_in.add(k as usize);
                if s.p.is_null() {
                    let v = *key.add(k as usize);
                    append_bytes(out, &v.to_ne_bytes())?;
                    aggk_hash1(v as u64)
                } else {
                    let kh = sift_aggk_hash_bytes(s.p.cast(), s.len);
                    crate::leaf::append_text_key(out, s.p, s.len)?;
                    kh
                }
            };
            hash = aggk_hash1(hash ^ kh);
        }
        Ok(hash)
    }
}

pub(crate) unsafe fn group_keys_take(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    ht: *mut CSiftSaltedHT,
    nulls: u64,
    p: *mut *const c_char,
) -> Result<*mut CSiftAggSlot64, SiftError> {
    // SAFETY: The spill cursor points into a record encoded with this set's key types.
    unsafe {
        let mut at = *p;
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut strings = [SiftAggStrIn::default(); SIFT_AGG_MAX_KEYS];
        let indices = &(&(*set).kidx)[..(*set).nk as usize];
        for (i, &k) in indices.iter().enumerate() {
            if nulls & (1 << i) != 0 {
                continue;
            }
            let idx = k as usize;
            if is_generic(g.cast(), k) {
                key[idx] = c_try(|| crate::host::sift_agg_genkeys_get((*g).gkeys, k, &mut at))?;
            } else if sift_r3_sp_agg_class((*(*(*g).spec).key.add(idx)).typid) == SAGG_C_TEXT as i32
            {
                let len = at.cast::<u32>().read_unaligned();
                strings[idx] = SiftAggStrIn { p: at.add(4), len };
                at = at.add(4 + len as usize);
            } else {
                key[idx] = at.cast::<i64>().read_unaligned();
                at = at.add(8);
            }
        }
        *p = at;
        group_slot_of(g, set, ht, key.as_ptr(), strings.as_ptr(), nulls)
    }
}

unsafe fn same_text(g: *const CSiftAggGroup, ext: *const u8, j: i32) -> i32 {
    // SAFETY: ext points to a valid state block of g.
    unsafe {
        let spec = (*g).spec;
        let off: *const u32 = (*g).off;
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
    g: *const CSiftAggGroup,
    states: *const u8,
    mut base: *const c_char,
    i: i32,
) -> *const c_char {
    // SAFETY: states and base point into a serialized own record.
    unsafe {
        let spec = (*g).spec;
        let off: *const u32 = (*g).off;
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

unsafe fn set_from_shape(shape: *const c_void) -> *mut CAggSet {
    // SAFETY: These spill callbacks receive the embedded CAggSet.shape.
    unsafe {
        shape
            .byte_sub(core::mem::offset_of!(CAggSet, shape))
            .cast_mut()
            .cast()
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
    let ht = ht.cast::<CSiftSaltedHT>();
    // SAFETY: sh points to AggSet.shape; all PG calls go through SIFT_HOST_TRY trampolines.
    unsafe {
        let set = set_from_shape(sh);
        let owner = (*set).owner;
        let g = owner;
        let spec = (*owner).spec;
        let stride = (*owner).stride;
        let off = (*owner).off;
        let agen = (*owner).r#gen;
        let naggs = (*(*owner).spec).naggs;
        let mut out_hb = core::mem::MaybeUninit::<CSiftHugeBytes>::uninit();
        let out_ptr = out_hb.as_mut_ptr().cast::<c_void>();
        crate::try_status!(sift_r3_sp_hbytes_init_cur(out_ptr, err));
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut str_in = [SiftAggStrIn::default(); SIFT_AGG_MAX_KEYS];
        let cap = (*ht).capacity;
        let slots = (*ht).slots;
        let mut idx = ht_next_occupied(&*ht.cast(), 0);
        while idx < cap {
            crate::try_status!(sift_host_check_interrupts(err));
            let s = slots.add(idx as usize).cast::<c_void>();
            let ext = ht_ext(ht.cast(), s.cast());
            let mut nulls: u64 = 0;
            group_slot_keys(
                g.cast(),
                set.cast(),
                ht.cast(),
                s,
                key.as_mut_ptr(),
                str_in.as_mut_ptr(),
                &mut nulls,
            );
            (*out_ptr.cast::<CSiftHugeBytes>()).len = 0;
            crate::try_status!(sift_r3_sp_hbytes_room_zero(out_ptr, OWN_HDR, err));
            (*out_ptr.cast::<CSiftHugeBytes>()).len = OWN_HDR;
            crate::try_status!(sift_r3_sp_hbytes_put(
                out_ptr,
                ext.cast(),
                stride as usize,
                err
            ));
            let hash = match group_keys_put(
                owner,
                set,
                key.as_ptr(),
                str_in.as_ptr().cast(),
                nulls,
                out_ptr.cast(),
            ) {
                Ok(hash) => hash,
                Err(e) => return crate::guard::write_error(err, &e),
            };
            for j in 0..naggs {
                let acc = ext.add(*off.add(j as usize) as usize);
                if !tx_external(call_at(spec.cast(), j), acc.cast()) {
                    continue;
                }
                let same = same_text(g.cast(), ext, j);
                let out_buf: *mut u8 = (*out_ptr.cast::<CSiftHugeBytes>()).buf;
                let dst_ts = out_buf
                    .add(OWN_HDR + (*off.add(j as usize) as usize))
                    .cast::<SiftTextSlot>();
                (*dst_ts).pad = ((same + 1) as i64) << TSLOT_SAME_SHIFT;
                (*dst_ts).v0 = 0;
                if same < 0 {
                    let ts = ptr::read(acc.cast::<SiftTextSlot>());
                    crate::try_status!(sift_r3_sp_hbytes_put(
                        out_ptr,
                        ts.v0 as usize as *const c_void,
                        (ts.v1 as u32) as usize,
                        err,
                    ));
                }
            }
            if !agen.is_null() {
                let gen_agg: *const *const c_void =
                    (*agen.cast::<crate::generic::eval::CAggGen>()).agg.cast();
                for j in 0..naggs {
                    if !(*gen_agg.add(j as usize)).is_null() {
                        let acc = ext.add(*off.add(j as usize) as usize);
                        crate::try_status!(sift_r3_sp_agg_gen_state_put(
                            agen,
                            j,
                            acc.cast(),
                            out_ptr,
                            err
                        ));
                    }
                }
            }
            while !(*out_ptr.cast::<CSiftHugeBytes>()).len.is_multiple_of(8) {
                crate::try_status!(sift_r3_sp_hbytes_put1(out_ptr, 0, err));
            }
            let out_len: usize = (*out_ptr.cast::<CSiftHugeBytes>()).len;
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
            let out_buf: *mut u8 = (*out_ptr.cast::<CSiftHugeBytes>()).buf;
            let len32 = out_len as u32;
            ptr::copy_nonoverlapping((&raw const len32).cast::<u8>(), out_buf, 4);
            let kind32 = SIFT_REC_OWN;
            ptr::copy_nonoverlapping((&raw const kind32).cast::<u8>(), out_buf.add(4), 4);
            ptr::copy_nonoverlapping((&raw const hash).cast::<u8>(), out_buf.add(8), 8);
            ptr::copy_nonoverlapping((&raw const nulls).cast::<u8>(), out_buf.add(16), 8);
            crate::try_status!(sift_r3_sp_own_put_cb(
                put_fn, arg, hash, out_buf, len32, err
            ));
            idx = ht_next_occupied(&*ht.cast(), idx + 1);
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
        let set = set_from_shape(sh);
        let owner = (*set).owner;
        let stride = (*owner).stride;
        let agen = (*owner).r#gen;
        let naggs = (*(*owner).spec).naggs;
        let mut nulls: u64 = 0;
        ptr::copy_nonoverlapping(rec.add(16), (&raw mut nulls).cast::<u8>(), 8);
        let merge = &mut *m.cast::<crate::abi::vec::CSiftRecMerge>();
        let m_ht = merge.ht.cast::<CSiftSaltedHT>();
        let mut ext_copy: *mut c_void = merge.ext_copy.cast();
        if ext_copy.is_null() {
            let ht_cxt: *mut c_void = (*m_ht).cxt.cast();
            ext_copy = sift_host_alloc_huge(ht_cxt.cast(), stride as usize, 16, false, err);
            if ext_copy.is_null() {
                return SiftStatus::ErrOom;
            }
            merge.ext_copy = ext_copy.cast();
        }
        ptr::copy_nonoverlapping(rec.add(OWN_HDR), ext_copy.cast::<u8>(), stride as usize);
        let mut at = rec.add(OWN_HDR + stride as usize).cast::<c_char>();
        let slot = match group_keys_take(owner, set, merge.ht, nulls, &mut at) {
            Ok(slot) => slot,
            Err(e) => return crate::guard::write_error(err, &e),
        };
        let dst = ht_ext(merge.ht, slot);
        let first = at;
        let src_bytes = ext_copy.cast::<u8>();
        for j in 0..naggs {
            let call = (*(*owner).spec).agg.add(j as usize);
            let s_acc = src_bytes.add((j as usize) * SIZEOF_AGG_ACC);
            let ts = ptr::read(s_acc.cast::<SiftTextSlot>());
            if is_text_slot(call.cast()) && ts.n > 0 {
                let inl = (ts.pad & SIFT_TSLOT_INLINE as i64) != 0;
                let same = ts.pad >> TSLOT_SAME_SHIFT;
                let bytes = if inl {
                    s_acc.add(8).cast::<c_char>()
                } else if same > 0 {
                    record_text(owner.cast(), rec.add(OWN_HDR), first, (same - 1) as i32)
                } else {
                    at
                };
                let d_acc = dst.add(*(*owner).off.add(j as usize) as usize);
                crate::try_status!(crate::common::status(
                    crate::group::ext::group_ext_merge_text(
                        owner,
                        call.cast(),
                        d_acc.cast(),
                        s_acc.cast(),
                        bytes
                    ),
                    err
                ));
                if !inl && same == 0 {
                    at = at.add((ts.v1 as u32) as usize);
                }
            }
        }
        let gen_agg: *const *const c_void = if !agen.is_null() {
            (*agen.cast::<crate::generic::eval::CAggGen>()).agg.cast()
        } else {
            ptr::null()
        };
        for j in 0..naggs {
            let d_acc = dst.add(*(*owner).off.add(j as usize) as usize);
            let s_acc = src_bytes.add((j as usize) * SIZEOF_AGG_ACC);
            if !gen_agg.is_null() && !(*gen_agg.add(j as usize)).is_null() {
                let mut next_at: *const c_char = ptr::null();
                crate::try_status!(sift_r3_sp_agg_gen_state_take(
                    agen,
                    j,
                    d_acc.cast(),
                    s_acc.cast(),
                    at,
                    &mut next_at,
                    err,
                ));
                at = next_at;
            } else {
                let call = (*(*owner).spec).agg.add(j as usize);
                if !is_text_slot(call.cast()) {
                    crate::try_status!(sift_r3_sp_merge_acc(
                        owner.cast(),
                        call.cast(),
                        d_acc.cast(),
                        s_acc.cast(),
                        err
                    ));
                }
            }
        }
        sift_rs_group_mem_check(owner.cast(), false, err)
    }
}

pub(crate) unsafe fn recycle_sets(g: *mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    // SAFETY: g points to a valid SiftAggGroup; all PG calls wrapped in SIFT_HOST_TRY.
    unsafe {
        if (*g).spilled {
            return Err(sift_host::SiftError::Invariant {
                msg: "a state whose tables went to the spill was recycled".into(),
            });
        }
        if (*g).fold_owed {
            return Err(sift_host::SiftError::Invariant {
                msg: "a state was recycled before its grouping sets were summed".into(),
            });
        }
        let nsets = (*g).nsets;
        let spec = (*g).spec;
        let naggs = (*spec).naggs;
        for s in 0..nsets {
            let set = set_at_mut(g, s);
            crate::group::compact_emit::group_compact_free(set.cast());
            if (*set).nk == 0 {
                let plain: *mut u8 = (*set).plain.cast();
                ptr::write_bytes(plain, 0, (naggs.max(1) as usize) * SIZEOF_AGG_ACC);
            } else {
                crate::hash::table::sift_ht_clear(&raw mut (*set).ht);
            }
            (*set).plain_row = false;
            (*set).emitted = false;
            (*set).last_ng = 0;
            (*set).last_n = 0;
            (*set).gid_skip = 0;
        }
        (*g).fold_off = false;
        crate::group::dist_ops::group_dist_recycle(g.cast());
        crate::group::rec::group_bulk_free(g.cast());
        Ok(())
    }
}

/// # Safety
/// `g`, `err` must be valid per the C-ABI contract.
pub unsafe fn sift_rs_group_reset_state(
    g: *mut c_void,
    mode: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(native_group_reset_state(g.cast(), mode), err) }
}

pub(crate) unsafe fn native_group_reset_state(
    g: *mut CSiftAggGroup,
    mode: c_int,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let codes_in_flight = (*g).codes_in_flight;
        if mode != AGG_RESET_SPILL && codes_in_flight {
            return Err(sift_host::SiftError::Invariant {
                msg: "the values of the groups were given back while a batch holds their codes"
                    .into(),
            });
        }
        if mode == AGG_RESET_RECYCLE as i32 {
            recycle_sets(g)?;
        } else if mode == AGG_RESET_EXPORT as i32 {
            let fold = (*g).fold;
            let fold_off = (*g).fold_off;
            let folded = fold >= 0 && !fold_off;
            let budget = (*g).budget;
            let dist_budget = (*g).dist_budget;
            let avail = budget.saturating_sub(dist_budget);
            let nsets = (*g).nsets;
            let div = if folded { 1 } else { nsets.max(1) } as u64;
            let room = avail / div / 2;
            let stride = (*g).stride;
            let cap = prevpower2_32(
                (SIFT_HT_MIN_SLOTS as u64)
                    .max((room / (SIZEOF_SLOT64 + 1 + stride as u64)).min(SIFT_SPILL_LOCAL_CAP))
                    as u32,
            );
            for s in 0..nsets {
                let set = set_at_mut(g, s);
                if (*set).nk > 0 {
                    let target = if folded && s != fold {
                        SIFT_HT_MIN_SLOTS
                    } else {
                        cap
                    };
                    crate::hash::table::shrink_to(&mut (*set).ht, target)?;
                }
            }
        }
        let gkeys = (*g).gkeys;
        if !gkeys.is_null() && !codes_in_flight {
            sift_agg_genkeys_reset(gkeys);
        }
        let agen = (*g).r#gen;
        if !agen.is_null() {
            (if mode == AGG_RESET_RECYCLE as i32 {
                crate::leaf::spill_stream::sift_r3_sp_agg_gen_restart(agen)
            } else {
                crate::leaf::spill_stream::sift_r3_sp_agg_gen_release(agen)
            })?;
        }
        if mode == AGG_RESET_SPILL {
            crate::leaf::spill_stream::sift_r3_sp_tx_reset(g)
        } else {
            crate::leaf::spill_stream::sift_r3_sp_tarena_reset((&raw mut (*g).tx).cast::<c_void>())
        }
    }
}

pub unsafe fn values_reset(g: *mut CSiftAggGroup, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { crate::common::status(native_values_reset(g), err) }
}

pub(crate) unsafe fn native_values_reset(
    g: *mut CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: g points to a valid SiftAggGroup.
    unsafe {
        let nsets = (*g).nsets;
        for s in 0..nsets {
            let set = set_at(g, s);
            let cmp: *const c_void = (*set).cmp.cast();
            let nk = (*set).nk;
            let cnt = (*set).ht.count;
            if !cmp.is_null() || (nk > 0 && cnt > 0) {
                return Ok(());
            }
        }
        native_group_reset_state(g, AGG_RESET_SPILL)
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
        let set = set_from_shape(sh);
        let owner = (*set).owner;
        let g = owner;
        values_reset(g.cast(), err)
    }
}

/// # Safety
/// `sh` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_group_own_held(sh: *const c_void) -> u64 {
    // SAFETY: sh points to AggSet.shape.
    unsafe {
        let set = set_from_shape(sh);
        let owner = (*set).owner;
        let g = owner;
        values_held(g.cast())
    }
}
