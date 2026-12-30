use crate::abi::agg::CSiftHugeBytes;
use crate::abi::pg_leaves::c_try;
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::c::sift_host_check_interrupts;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::hash::table::{InsertKey, ht_probe_insert, reserve, upsert_batch};
use crate::spill::group_abi::*;
use crate::spill::group_ops::sift_rs_group_mem_check;
use crate::spill::rows_abi::AGG_RESET_RECYCLE;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub unsafe fn group_group_bytes(g: *const c_void) -> u64 {
    unsafe {
        let g = &*g.cast::<CSiftAggGroup>();
        let chunk = batch_chunk_cap_impl(g) as u32;
        let mut bytes = g.tx.cap
            + (g.code_cap as u64) * (SIZEOF_CODE_SLOT + SIZEOF_CODE_EPOCH)
            + if !g.gkeys.is_null() {
                sift_agg_genkeys_bytes(g.gkeys)
            } else {
                0
            }
            + g.wb.cap as u64;
        if !g.r#gen.is_null() {
            bytes += agg_gen_bytes(g.r#gen.cast_const().cast());
        }
        for set in opt_slice(g.set, g.nsets.max(0) as usize) {
            if set.nk == 0 {
                continue;
            }
            if !set.tlht.is_null() {
                bytes += sift_tlht_bytes(set.tlht.cast());
            } else {
                let ht = &set.ht;
                bytes += ht_bytes(ht);
                if ht.count + chunk > ht.grow_at {
                    bytes += 2 * (ht.capacity as u64) * (SIZEOF_SLOT64 + 1);
                }
                if !ht.inline_ext && ht.count + chunk > ht.ext_cap {
                    bytes += 2 * (ht.ext_cap as u64) * (ht.ext_stride as u64);
                }
            }
        }
        bytes
    }
}
pub unsafe fn sift_rs_group_dist_live_bytes(g: *const CSiftAggGroup) -> u64 {
    unsafe {
        let g_r = &*g;
        let mut bytes = 0u64;
        let ndist = g_r.ndist.max(0) as usize;
        for set in opt_slice(g_r.set, g_r.nsets.max(0) as usize) {
            if !set.dstate.dist.is_null() {
                bytes += sift_distinct_bytes(set.dstate.dist.cast());
            }
            bytes += crate::group::dist_ops::sum_ptr_table_bytes(
                set.dstate.flat.cast(),
                ndist,
                sift_du64_bytes,
            );
            bytes += crate::group::dist_ops::sum_ptr_table_bytes(
                set.dstate.gflat.cast(),
                ndist,
                sift_du64g_bytes,
            );
            for d in opt_slice(set.dstate.dict, ndist) {
                if !d.seen.is_null() {
                    bytes += sift_dictseen_bytes(d.seen);
                }
            }
            bytes += group_dist_tiered_live_bytes(g, set);
        }
        bytes
    }
}
pub unsafe fn sift_rs_group_dist_bytes(g: *const CSiftAggGroup) -> u64 {
    unsafe { (*g).dist_peak_bytes.max(sift_rs_group_dist_live_bytes(g)) }
}
pub unsafe fn group_slot_keys(
    g: *const CSiftAggGroup,
    set: *const CAggSet,
    _ht: *const c_void,
    s: *const CSiftAggSlot64,
    key: *mut i64,
    str_in: *mut SiftAggStrIn,
    nulls: *mut u64,
) {
    unsafe {
        let (set, g, s) = (&*set, &*g, &*s);
        *nulls = 0;
        let nk = set.nk.max(0) as usize;
        let kidx = &set.kidx[..nk];
        for &k in kidx {
            *str_in.add(k as usize) = SiftAggStrIn::default();
        }
        if set.packed {
            let pack: *const u8 = (&raw const set.pack).cast();
            let skey: *const u8 = (&raw const s.key).cast();
            for (i, &k) in kidx.iter().enumerate() {
                let mut x = 0i64;
                if !sift_pack_get(pack.cast(), skey.cast(), i as i32, &mut x) {
                    *nulls |= 1u64 << i;
                }
                *key.add(k as usize) = x;
            }
        } else if !set.wide {
            *key.add(kidx[0] as usize) = s.key[0] as i64;
            *nulls = u64::from(s.key[1] != 0);
        } else {
            let mut wlen = 0u32;
            let mut p = ht_wide_key(s, &mut wlen);
            let key_nulls = s.key[1];
            *nulls = key_nulls;
            for (i, &k) in kidx.iter().enumerate() {
                if ((key_nulls >> i) & 1) != 0 {
                    continue;
                }
                if sift_r3_sp_agg_class(key_typid(g.spec, k)) == (SAGG_C_TEXT as i32) {
                    let mut n = 0u32;
                    sift_pg_base::guard::copy_opt(p, (&raw mut n).cast::<u8>(), 4);
                    *str_in.add(k as usize) = SiftAggStrIn {
                        p: p.add(4).cast::<c_char>(),
                        len: n,
                    };
                    p = p.add(4 + n as usize);
                } else {
                    let mut v = 0i64;
                    sift_pg_base::guard::copy_opt(p, (&raw mut v).cast::<u8>(), 8);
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
        let (g, set) = (&mut *g, &*set);
        let indices = &set.kidx[..set.nk as usize];
        if set.packed {
            let mut values = [0i64; SIFT_PACK_MAX_KEYS];
            for (dst, &k) in values.iter_mut().zip(indices) {
                *dst = *key.add(k as usize);
            }
            g.hash[0] = sift_pack_key(&set.pack, values.as_ptr(), nulls, &mut g.ikey[0]);
        } else {
            let value = if nulls & 1 != 0 {
                0
            } else {
                *key.add(indices[0] as usize) as u64
            };
            g.ikey[0].u64s = [value, nulls & 1];
            g.hash[0] = aggk_hash1(value);
        }
    }
}
pub(crate) fn insert_wide(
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
        let (slot, _) = ht_probe_insert(ht, hash, wide, false)?;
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
    unsafe {
        let (set_r, ht_r) = (&*set, &mut *ht);
        reserve(ht_r, 1)?;
        let indices = &set_r.kidx[..set_r.nk as usize];
        if set_r.wide && !set_r.packed {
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
            return insert_wide(ht_r, &*buf, nulls);
        }
        prepare_inline_key(g, set, key, nulls);
        let g_r = &mut *g;
        upsert_batch(
            ht_r,
            g_r.hash.as_ptr(),
            g_r.ikey.as_ptr().cast(),
            1,
            g_r.slots.as_mut_ptr(),
        )?;
        Ok(g_r.slots[0])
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
    unsafe {
        let mut hash = aggk_hash1(nulls);
        let (set, gkeys) = (&*set, (*g).gkeys);
        for (i, &k) in set.kidx[..set.nk as usize].iter().enumerate() {
            if nulls & (1 << i) != 0 {
                continue;
            }
            let kh = if !gkeys.is_null() && sift_agg_genkeys_is(gkeys.cast(), k) {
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
    unsafe {
        let mut at = *p;
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut strings = [SiftAggStrIn::default(); SIFT_AGG_MAX_KEYS];
        let set = &*set;
        let indices = &(&set.kidx)[..set.nk as usize];
        for (i, &k) in indices.iter().enumerate() {
            if nulls & (1 << i) != 0 {
                continue;
            }
            let idx = k as usize;
            if is_generic(&*g, k) {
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
unsafe fn same_text(g: &CSiftAggGroup, ext: *const u8, j: i32) -> i32 {
    unsafe {
        let calls_s = calls(&*g.spec);
        let offs = opt_slice(g.off, calls_s.len());
        let a = ptr::read_unaligned(ext.add(offs[j as usize] as usize).cast::<SiftTextSlot>());
        for (i, call) in calls_s[..j as usize].iter().enumerate() {
            let b = ptr::read_unaligned(ext.add(offs[i] as usize).cast::<SiftTextSlot>());
            if is_text_slot(call) && tx_external(&b) && b.v1 == a.v1 {
                let n = a.v1 as usize;
                let s1 = opt_slice(crate::abi::pg_leaves::u64_p::<u8>(b.v0).cast_const(), n);
                let s2 = opt_slice(crate::abi::pg_leaves::u64_p::<u8>(a.v0).cast_const(), n);
                if s1 == s2 {
                    return i as i32;
                }
            }
        }
        -1
    }
}
unsafe fn record_text(
    g: &CSiftAggGroup,
    states: *const u8,
    mut base: *const c_char,
    i: i32,
) -> *const c_char {
    unsafe {
        let calls_s = calls(&*g.spec);
        let offs = opt_slice(g.off, calls_s.len());
        for (j, call) in calls_s[..i as usize].iter().enumerate() {
            let t = ptr::read_unaligned(states.add(offs[j] as usize).cast::<SiftTextSlot>());
            if is_text_slot(call) && tx_external(&t) && (t.pad >> TSLOT_SAME_SHIFT) == 0 {
                base = base.add((t.v1 as u32) as usize);
            }
        }
        base
    }
}
unsafe fn set_from_shape(shape: *const c_void) -> *mut CAggSet {
    unsafe {
        shape
            .byte_sub(core::mem::offset_of!(CAggSet, shape))
            .cast::<CAggSet>()
            .cast_mut()
    }
}
pub unsafe extern "C" fn sift_rs_group_own_flush(
    sh: *const c_void,
    ht: *const c_void,
    put_fn: *mut c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ht = ht.cast::<CSiftSaltedHT>();
    let res = (|| -> Result<(), SiftError> {
        unsafe {
            let set = set_from_shape(sh);
            let owner = (*set).owner;
            let owner_r = &*owner;
            let (spec, stride) = (&*owner_r.spec, owner_r.stride);
            let agen = owner_r.r#gen;
            let calls_s = calls(spec);
            let offs = opt_slice(owner_r.off, calls_s.len());
            let mut out_hb = core::mem::MaybeUninit::<CSiftHugeBytes>::uninit();
            let out_ptr = out_hb.as_mut_ptr();
            sift_r3_sp_hbytes_init_cur(out_ptr.cast())?;
            let out_r = &mut *out_ptr;
            let mut key = [0i64; SIFT_AGG_MAX_KEYS];
            let mut str_in = [SiftAggStrIn::default(); SIFT_AGG_MAX_KEYS];
            let slots = (*ht).slots;
            let gen_agg = if !agen.is_null() {
                opt_slice(
                    (*agen.cast::<crate::generic::eval::CAggGen>()).agg,
                    calls_s.len(),
                )
            } else {
                &[]
            };
            for idx in crate::common::ht_occupied_iter(&*ht) {
                crate::guard::call_host(|eb| sift_host_check_interrupts(eb))?;
                let s = slots.add(idx as usize);
                let ext = ht_ext(ht, s);
                let mut nulls = 0u64;
                group_slot_keys(
                    owner,
                    set,
                    ht.cast(),
                    s,
                    key.as_mut_ptr(),
                    str_in.as_mut_ptr(),
                    &mut nulls,
                );
                out_r.len = 0;
                sift_r3_sp_hbytes_room_zero(ptr::from_mut(out_r).cast(), OWN_HDR)?;
                out_r.len = OWN_HDR;
                sift_r3_sp_hbytes_put(ptr::from_mut(out_r).cast(), ext.cast(), stride as usize)?;
                let hash = group_keys_put(
                    owner,
                    set,
                    key.as_ptr(),
                    str_in.as_ptr().cast(),
                    nulls,
                    out_r,
                )?;
                for (j, call) in calls_s.iter().enumerate() {
                    if !is_text_slot(call) {
                        continue;
                    }
                    let ts = ptr::read(ext.add(offs[j] as usize).cast::<SiftTextSlot>());
                    if !tx_external(&ts) {
                        continue;
                    }
                    let same = same_text(owner_r, ext, j as i32);
                    let dst_ts = &mut *out_r
                        .buf
                        .add(OWN_HDR + (offs[j] as usize))
                        .cast::<SiftTextSlot>();
                    dst_ts.pad = ((same + 1) as i64) << TSLOT_SAME_SHIFT;
                    dst_ts.v0 = 0;
                    if same < 0 {
                        sift_r3_sp_hbytes_put(
                            ptr::from_mut(out_r).cast(),
                            core::ptr::with_exposed_provenance(ts.v0 as usize),
                            (ts.v1 as u32) as usize,
                        )?;
                    }
                }
                for (j, &ga) in gen_agg.iter().enumerate() {
                    if !ga.is_null() {
                        let acc = ext.add(offs[j] as usize);
                        sift_r3_sp_agg_gen_state_put(
                            agen.cast(),
                            j as i32,
                            acc.cast(),
                            ptr::from_mut(out_r).cast(),
                        )?;
                    }
                }
                while !out_r.len.is_multiple_of(8) {
                    sift_r3_sp_hbytes_put1(ptr::from_mut(out_r).cast(), 0)?;
                }
                let out_len = out_r.len;
                if out_len > u32::MAX as usize {
                    return Err(SiftError::new(sift_host::SiftErrorKind::Limit {
                        msg: format!("a group record of {out_len} bytes is over 4 GB"),
                        detail: String::new(),
                        hint: "Use shorter or fewer key and aggregate columns.".into(),
                    }));
                }
                let len32 = out_len as u32;
                let mut hdr = crate::common::ByteCursor::new(opt_slice_mut(out_r.buf, OWN_HDR));
                hdr.put_u32(len32);
                hdr.put_u32(SIFT_REC_OWN);
                hdr.put_u64(hash);
                hdr.put_u64(nulls);
                sift_r3_sp_own_put_cb(put_fn.cast(), arg.cast(), hash, out_r.buf, len32)?;
            }
            sift_r3_sp_hbytes_free(ptr::from_mut(out_r).cast())
        }
    })();
    unsafe { crate::common::status(res, err) }
}
pub unsafe extern "C" fn sift_rs_group_own_merge(
    sh: *const c_void,
    m: *mut crate::abi::vec::CSiftRecMerge,
    rec: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = (|| -> Result<(), SiftError> {
        unsafe {
            let set = set_from_shape(sh);
            let owner = (*set).owner;
            let owner_r = &*owner;
            let (stride, agen) = (owner_r.stride, owner_r.r#gen);
            let calls_s = calls(&*owner_r.spec);
            let offs = opt_slice(owner_r.off, calls_s.len());
            let nulls = u64::from_ne_bytes(opt_slice(rec.add(16), 8).try_into().unwrap_or([0; 8]));
            let merge = &mut *m;
            let mut ext_copy: *mut u8 = merge.ext_copy.cast();
            if ext_copy.is_null() {
                ext_copy =
                    crate::common::pg_alloc_bytes((*merge.ht).cxt, stride as usize, 16, false)?;
                merge.ext_copy = ext_copy.cast();
            }
            opt_slice_mut(ext_copy, stride as usize)
                .copy_from_slice(opt_slice(rec.add(OWN_HDR), stride as usize));
            let mut at = rec.add(OWN_HDR + stride as usize).cast::<c_char>();
            let slot = group_keys_take(owner, set, merge.ht, nulls, &mut at)?;
            let dst = ht_ext(merge.ht, slot);
            let first = at;
            for (j, call) in calls_s.iter().enumerate() {
                let s_acc = ext_copy.add(j * SIZEOF_AGG_ACC);
                let ts = ptr::read_unaligned(s_acc.cast::<SiftTextSlot>());
                if is_text_slot(call) && ts.n > 0 {
                    let inl = (ts.pad & SIFT_TSLOT_INLINE as i64) != 0;
                    let same = ts.pad >> TSLOT_SAME_SHIFT;
                    let bytes = if inl {
                        s_acc.add(8).cast::<c_char>()
                    } else if same > 0 {
                        record_text(owner_r, rec.add(OWN_HDR), first, (same - 1) as i32)
                    } else {
                        at
                    };
                    let d_acc = dst.add(offs[j] as usize);
                    crate::group::ext::group_ext_merge_text(
                        owner,
                        call,
                        d_acc.cast(),
                        s_acc.cast(),
                        bytes,
                    )?;
                    if !inl && same == 0 {
                        at = at.add((ts.v1 as u32) as usize);
                    }
                }
            }
            let gen_agg = if !agen.is_null() {
                opt_slice(
                    (*agen.cast::<crate::generic::eval::CAggGen>()).agg,
                    calls_s.len(),
                )
            } else {
                &[]
            };
            for (j, call) in calls_s.iter().enumerate() {
                let d_acc = dst.add(offs[j] as usize);
                let s_acc = ext_copy.add(j * SIZEOF_AGG_ACC);
                if !gen_agg.is_empty() && !gen_agg[j].is_null() {
                    at = sift_r3_sp_agg_gen_state_take(
                        agen.cast(),
                        j as i32,
                        d_acc.cast(),
                        s_acc.cast(),
                        at,
                    )?;
                } else if !is_text_slot(call) {
                    sift_r3_sp_merge_acc(
                        owner.cast(),
                        ptr::from_ref(call).cast(),
                        d_acc.cast(),
                        s_acc.cast(),
                    )?;
                }
            }
            sift_rs_group_mem_check(owner.cast(), false)
        }
    })();
    unsafe { crate::common::status(res, err) }
}
pub(crate) unsafe fn recycle_sets(g: *mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g_r = &mut *g;
        if g_r.spilled {
            return Err(sift_host::SiftError::new(
                sift_host::SiftErrorKind::Invariant {
                    msg: "a state whose tables went to the spill was recycled".into(),
                },
            ));
        }
        if g_r.fold_owed {
            return Err(sift_host::SiftError::new(
                sift_host::SiftErrorKind::Invariant {
                    msg: "a state was recycled before its grouping sets were summed".into(),
                },
            ));
        }
        let naggs = (*g_r.spec).naggs;
        for set in opt_slice_mut(g_r.set, g_r.nsets.max(0) as usize) {
            crate::group::compact_emit::group_compact_free(ptr::from_mut(set).cast());
            if set.nk == 0 {
                opt_slice_mut(
                    set.plain.cast::<u8>(),
                    (naggs.max(1) as usize) * SIZEOF_AGG_ACC,
                )
                .fill(0);
            } else {
                crate::hash::table::sift_ht_clear(&raw mut set.ht);
            }
            set.plain_row = false;
            set.emitted = false;
            set.last_ng = 0;
            set.last_n = 0;
            set.gid_skip = 0;
        }
        g_r.fold_off = false;
        crate::group::dist_ops::group_dist_recycle(g);
        crate::group::rec::group_bulk_free(g.cast());
        Ok(())
    }
}
pub unsafe fn sift_rs_group_reset_state(
    g: *mut c_void,
    mode: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe { native_group_reset_state(g.cast(), mode) }
}
pub(crate) unsafe fn native_group_reset_state(
    g: *mut CSiftAggGroup,
    mode: c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let codes_in_flight = (*g).codes_in_flight;
        if mode != AGG_RESET_SPILL && codes_in_flight {
            return Err(sift_host::SiftError::new(
                sift_host::SiftErrorKind::Invariant {
                    msg: "the values of the groups were given back while a batch holds their codes"
                        .into(),
                },
            ));
        }
        if mode == AGG_RESET_RECYCLE as i32 {
            recycle_sets(g)?;
        } else if mode == AGG_RESET_EXPORT as i32 {
            let g_r = &mut *g;
            let folded = g_r.fold >= 0 && !g_r.fold_off;
            let avail = g_r.budget.saturating_sub(g_r.dist_budget);
            let div = if folded { 1 } else { g_r.nsets.max(1) } as u64;
            let room = avail / div / 2;
            let cap = prevpower2_32(
                (SIFT_HT_MIN_SLOTS as u64)
                    .max((room / (SIZEOF_SLOT64 + 1 + g_r.stride as u64)).min(SIFT_SPILL_LOCAL_CAP))
                    as u32,
            );
            for (s, set) in opt_slice_mut(g_r.set, g_r.nsets.max(0) as usize)
                .iter_mut()
                .enumerate()
            {
                if set.nk > 0 {
                    let target = if folded && s as i32 != g_r.fold {
                        SIFT_HT_MIN_SLOTS
                    } else {
                        cap
                    };
                    crate::hash::table::shrink_to(&mut set.ht, target)?;
                }
            }
        }
        if !(*g).gkeys.is_null() && !codes_in_flight {
            sift_agg_genkeys_reset((*g).gkeys);
        }
        if !(*g).r#gen.is_null() {
            (if mode == AGG_RESET_RECYCLE as i32 {
                crate::leaf::spill_stream::sift_r3_sp_agg_gen_restart((*g).r#gen.cast())
            } else {
                crate::leaf::spill_stream::sift_r3_sp_agg_gen_release((*g).r#gen.cast())
            })?;
        }
        if mode == AGG_RESET_SPILL {
            crate::leaf::spill_stream::sift_r3_sp_tx_reset(g)
        } else {
            crate::leaf::spill_stream::sift_r3_sp_tarena_reset((&raw mut (*g).tx).cast())
        }
    }
}
pub unsafe fn values_reset(g: *mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    unsafe { native_values_reset(g) }
}
pub(crate) unsafe fn native_values_reset(
    g: *mut CSiftAggGroup,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g_r = &*g;
        if opt_slice(g_r.set, g_r.nsets.max(0) as usize)
            .iter()
            .any(|set| !set.cmp.is_null() || (set.nk > 0 && set.ht.count > 0))
        {
            return Ok(());
        }
        native_group_reset_state(g, AGG_RESET_SPILL)
    }
}
pub unsafe extern "C" fn sift_rs_group_own_begin(
    sh: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let set = set_from_shape(sh);
        let owner = (*set).owner;
        let g = owner;
        crate::common::status(values_reset(g), &mut *err)
    }
}
pub unsafe extern "C" fn sift_rs_group_own_held(sh: *const c_void) -> u64 {
    unsafe {
        let set = set_from_shape(sh);
        let owner = (*set).owner;
        let g = owner;
        values_held(g)
    }
}
