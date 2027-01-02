use crate::abi::agg::CSiftHugeBytes;
use crate::abi::pg_leaves::c_try;
use crate::abi::vec::{CSiftAggSlot64, CSiftPackSpec, CSiftSaltedHT};
use crate::c::sift_host_check_interrupts;
use crate::consts::AGG_RESET_RECYCLE;
use crate::group::abi::{CAggSet, CSiftAggGroup};
use crate::hash::table::{InsertKey, ht_probe_insert, reserve, upsert_batch};
use crate::spill::group_abi::*;
use crate::spill::group_ops::sift_rs_group_mem_check;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
/// Ordinal of a grouping set. Spill callbacks can revisit the other sets of the group.
#[derive(Clone, Copy, Debug)]
pub struct SetIndex(u32);

impl SetIndex {
    /// # Safety
    /// The set belongs to this group. Use the index only with the same group.
    pub unsafe fn of(g: &CSiftAggGroup, set: *const CAggSet) -> Self {
        Self(unsafe { set.offset_from(g.set_ptr(0)) } as u32)
    }

    pub(crate) fn at(index: u32) -> Self {
        Self(index)
    }
    pub(crate) fn ordinal(self) -> u32 {
        self.0
    }

    /// # Safety
    /// The same group is still open.
    pub(crate) fn get(self, g: &CSiftAggGroup) -> &CAggSet {
        unsafe { &*g.set_ptr(self.0 as usize) }
    }
}

pub fn group_group_bytes(g: &CSiftAggGroup) -> u64 {
    unsafe {
        let chunk = batch_chunk_cap_impl(g) as u32;
        let mut bytes = g.tx.cap
            + (g.code_cap as u64) * (SIZEOF_CODE_SLOT + SIZEOF_CODE_EPOCH)
            + if !g.gkeys.is_null() { sift_agg_genkeys_bytes(&*g.gkeys) } else { 0 }
            + g.wb.cap as u64;
        bytes += g.r#gen.as_ref().map_or(0, |ag| agg_gen_bytes(ag));
        for set in g.sets() {
            if set.nk == 0 {
                continue;
            }
            if !set.tlht.is_null() {
                bytes += sift_tlht_bytes(set.tlht.cast());
            } else {
                let ht = &set.ht;
                bytes += (*ht).bytes();
                if ht.count() + chunk > ht.grow_at() {
                    bytes += 2 * (ht.capacity() as u64) * (SIZEOF_SLOT64 + 1);
                }
                if !ht.inline_ext() && ht.count() + chunk > ht.ext_cap() {
                    bytes += 2 * (ht.ext_cap() as u64) * (ht.ext_stride() as u64);
                }
            }
        }
        bytes
    }
}
pub fn sift_rs_group_dist_live_bytes(g: &CSiftAggGroup) -> u64 {
    unsafe {
        let mut bytes = 0u64;
        let ndist = g.ndist().max(0) as usize;
        for set in g.sets() {
            if let Some(dist) = &set.dstate.dist {
                bytes += dist.bytes();
            }
            bytes += crate::group::dist_ops::sum_ptr_table_bytes(set.dstate.flat.cast(), ndist, sift_du64_bytes);
            bytes += crate::group::dist_ops::sum_ptr_table_bytes(set.dstate.gflat.cast(), ndist, sift_du64g_bytes);
            for d in opt_slice(set.dstate.dict, ndist) {
                if let Some(seen) = &d.seen {
                    bytes += seen.get().bytes();
                }
            }
            bytes += group_dist_tiered_live_bytes(&*g, set);
        }
        bytes
    }
}
pub fn sift_rs_group_dist_bytes(g: &CSiftAggGroup) -> u64 {
    g.dist_peak_bytes.max(sift_rs_group_dist_live_bytes(g))
}
pub unsafe fn group_slot_keys(
    g: &CSiftAggGroup,
    set: &CAggSet,
    slot_key: &[u64; 2],
    key: *mut i64,
    str_in: *mut SiftAggStrIn,
    nulls: *mut u64,
) {
    unsafe {
        *nulls = 0;
        let nk = set.nk.max(0) as usize;
        let kidx = &set.kidx[..nk];
        for &k in kidx {
            *str_in.add(k as usize) = SiftAggStrIn::default();
        }
        if set.packed {
            for (i, &k) in kidx.iter().enumerate() {
                let x = set.pack.unpack(*slot_key, i).unwrap_or_else(|| {
                    *nulls |= 1u64 << i;
                    0
                });
                *key.add(k as usize) = x;
            }
        } else if !set.wide {
            *key.add(kidx[0] as usize) = slot_key[0] as i64;
            *nulls = u64::from(slot_key[1] != 0);
        } else {
            let mut p = crate::abi::pg_leaves::u64_p::<u8>(slot_key[0]).cast_const().add(4);
            let key_nulls = slot_key[1];
            *nulls = key_nulls;
            for (i, &k) in kidx.iter().enumerate() {
                if ((key_nulls >> i) & 1) != 0 {
                    continue;
                }
                if sift_r3_sp_agg_class(key_typid(&*g.spec, k)) == (SAGG_C_TEXT as i32) {
                    let mut n = 0u32;
                    sift_pg_base::guard::copy_opt(p, (&raw mut n).cast::<u8>(), 4);
                    *str_in.add(k as usize) = SiftAggStrIn { p: p.add(4).cast::<c_char>(), len: n };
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
#[derive(Clone, Copy)]
pub(crate) struct SetKeys<'a> {
    indices: &'a [i32],
    pack: Option<&'a CSiftPackSpec>,
    wide: bool,
}

impl<'a> SetKeys<'a> {
    pub(crate) fn split(set: &'a mut CAggSet) -> (Self, &'a mut CSiftSaltedHT) {
        let indices = &set.kidx[..set.nk as usize];
        let pack = set.packed.then_some(&set.pack);
        (Self { indices, pack, wide: set.wide }, &mut set.ht)
    }
}

pub(crate) unsafe fn prepare_inline_key(g: &mut CSiftAggGroup, layout: SetKeys<'_>, key: *const i64, nulls: u64) {
    unsafe {
        let indices = layout.indices;
        if let Some(pack) = layout.pack {
            let mut values = [0i64; SIFT_PACK_MAX_KEYS];
            for (dst, &k) in values.iter_mut().zip(indices) {
                *dst = *key.add(k as usize);
            }
            (g.ikey[0], g.hash[0]) = pack.pack(&values, nulls);
        } else {
            let value = if nulls & 1 != 0 { 0 } else { *key.add(indices[0] as usize) as u64 };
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
        let data = if len == 0 { ptr::null() } else { buf.buf.cast_const() };
        let hash = aggk_hash1(sift_aggk_hash_bytes(data.cast(), len) ^ nulls);
        let wide = InsertKey::Wide(data, len, ptr::null(), 0, nulls);
        let (slot, _) = ht_probe_insert(ht, hash, wide, false)?;
        Ok(slot)
    }
}
pub(crate) unsafe fn group_slot_of(
    g: &mut CSiftAggGroup,
    layout: SetKeys<'_>,
    ht_r: &mut CSiftSaltedHT,
    key: *const i64,
    str_in: *const SiftAggStrIn,
    nulls: u64,
) -> Result<*mut CSiftAggSlot64, SiftError> {
    unsafe {
        reserve(ht_r, 1)?;
        let indices = layout.indices;
        if layout.wide && layout.pack.is_none() {
            let buf = &mut g.kbuf;
            buf.len = 0;
            for (i, &k) in indices.iter().enumerate() {
                if nulls & (1 << i) != 0 {
                    continue;
                }
                let k = k as usize;
                if !str_in.is_null() && !(*str_in.add(k)).p.is_null() {
                    let text = &*str_in.add(k);
                    crate::leaf::append_text_key(buf, opt_slice(text.p.cast(), text.len as usize))?;
                } else {
                    crate::leaf::append_bytes(&mut *buf, &(*key.add(k)).to_ne_bytes())?;
                }
            }
            return insert_wide(ht_r, buf, nulls);
        }
        prepare_inline_key(g, layout, key, nulls);
        upsert_batch(ht_r, g.hash.as_ptr(), g.ikey.as_ptr().cast(), 1, g.slots.as_mut_ptr())?;
        Ok(g.slots[0])
    }
}
pub(crate) fn group_keys_put(
    gkeys: Option<&mut sift_abi::handles::SiftAggGenKeys>,
    set: &CAggSet,
    key: &[i64],
    str_in: &[crate::group::rec::CSiftAggStrIn],
    nulls: u64,
    out: &mut CSiftHugeBytes,
) -> Result<u64, sift_host::SiftError> {
    use crate::leaf::append_bytes;
    let gkeys: *mut c_void = gkeys.map_or(ptr::null_mut(), |g| ptr::from_mut(g).cast());
    unsafe {
        let mut hash = aggk_hash1(nulls);
        for (i, &k) in set.kidx[..set.nk as usize].iter().enumerate() {
            if nulls & (1 << i) != 0 {
                continue;
            }
            let kh = if !gkeys.is_null() && sift_agg_genkeys_is(&*gkeys, k) {
                let code = key[k as usize];
                let kh = u64::from(sift_agg_genkeys_hash(&*gkeys, k, code));
                crate::abi::pg_leaves::c_try(|| crate::host::sift_agg_genkeys_put(&*gkeys, k, code, &mut *out))?;
                kh
            } else {
                let s = &str_in[k as usize];
                if s.p.is_null() {
                    let v = key[k as usize];
                    append_bytes(&mut *out, &v.to_ne_bytes())?;
                    aggk_hash1(v as u64)
                } else {
                    let kh = sift_aggk_hash_bytes(s.p.cast(), s.len);
                    crate::leaf::append_text_key(out, opt_slice(s.p, s.len as usize))?;
                    kh
                }
            };
            hash = aggk_hash1(hash ^ kh);
        }
        Ok(hash)
    }
}
pub(crate) fn group_keys_take(
    g: &mut CSiftAggGroup,
    layout: SetKeys<'_>,
    ht: &mut CSiftSaltedHT,
    nulls: u64,
    tail: &mut &[u8],
) -> Result<*mut CSiftAggSlot64, SiftError> {
    unsafe {
        let start = tail.as_ptr();
        let mut at = start.cast::<c_char>();
        let mut key = [0i64; SIFT_AGG_MAX_KEYS];
        let mut strings = [SiftAggStrIn::default(); SIFT_AGG_MAX_KEYS];
        for (i, &k) in layout.indices.iter().enumerate() {
            if nulls & (1 << i) != 0 {
                continue;
            }
            let idx = k as usize;
            if is_generic(g, k) {
                key[idx] = c_try(|| crate::host::sift_agg_genkeys_get(&mut *g.gkeys, k, &mut at))?;
            } else if sift_r3_sp_agg_class((&*g.spec).keys[idx].typid) == SAGG_C_TEXT as i32 {
                let len = at.cast::<u32>().read_unaligned();
                strings[idx] = SiftAggStrIn { p: at.add(4), len };
                at = at.add(4 + len as usize);
            } else {
                key[idx] = at.cast::<i64>().read_unaligned();
                at = at.add(8);
            }
        }
        let consumed = (at.cast::<u8>().offset_from(start) as usize).min(tail.len());
        *tail = &tail[consumed..];
        group_slot_of(g, layout, ht, key.as_ptr(), strings.as_ptr(), nulls)
    }
}
fn same_text(g: &CSiftAggGroup, ext: &[u8], j: i32) -> i32 {
    unsafe {
        let calls_s = &*(*g.spec).calls;
        let offs = opt_slice(g.off, calls_s.len());
        let a = ptr::read_unaligned(ext.as_ptr().add(offs[j as usize] as usize).cast::<SiftTextSlot>());
        for (i, call) in calls_s[..j as usize].iter().enumerate() {
            let b = ptr::read_unaligned(ext.as_ptr().add(offs[i] as usize).cast::<SiftTextSlot>());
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
fn record_text_offset(g: &CSiftAggGroup, states: &[u8], i: i32) -> usize {
    unsafe {
        let calls_s = &*(*g.spec).calls;
        let offs = opt_slice(g.off, calls_s.len());
        let mut off = 0usize;
        for (j, call) in calls_s[..i as usize].iter().enumerate() {
            let t = ptr::read_unaligned(states.as_ptr().add(offs[j] as usize).cast::<SiftTextSlot>());
            if is_text_slot(call) && tx_external(&t) && (t.pad >> TSLOT_SAME_SHIFT) == 0 {
                off += (t.v1 as u32) as usize;
            }
        }
        off
    }
}
fn set_from_shape(shape: &crate::abi::vec::CSiftRadixShape) -> *mut CAggSet {
    unsafe {
        ptr::from_ref(shape).cast::<u8>().byte_sub(core::mem::offset_of!(CAggSet, shape)).cast::<CAggSet>().cast_mut()
    }
}
pub unsafe extern "C" fn sift_rs_group_own_flush(
    sh: *const c_void,
    ht: *const c_void,
    put_fn: *mut c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let put: unsafe extern "C" fn(*mut c_void, u64, *const c_void, u32) =
            crate::abi::pg_leaves::fn_ptr(put_fn.cast());
        let ht = ht.cast::<CSiftSaltedHT>();
        let res = (|| -> Result<(), SiftError> {
            let set = &*set_from_shape(&*sh.cast());
            let owner = set.owner;
            let owner_r = &*owner;
            let (spec, stride) = (&*owner_r.spec, owner_r.stride);
            let agen = owner_r.r#gen;
            let calls_s = &*spec.calls;
            let offs = opt_slice(owner_r.off, calls_s.len());
            let out_r = &mut crate::abi::inline::sift_hbytes_init(&*crate::pg::externs::CurrentMemoryContext);
            let mut key = [0i64; SIFT_AGG_MAX_KEYS];
            let mut str_in = [SiftAggStrIn::default(); SIFT_AGG_MAX_KEYS];
            let gen_calls = if agen.is_null() { &[][..] } else { &calls_s[..] };
            for s in (*ht).groups() {
                crate::guard::call_host(|eb| sift_host_check_interrupts(eb))?;
                let ext = (*ht).state(s).as_ptr();
                let mut nulls = 0u64;
                group_slot_keys(owner_r, set, &s.key, key.as_mut_ptr(), str_in.as_mut_ptr(), &mut nulls);
                out_r.len = 0;
                crate::leaf::append_bytes(out_r, &[0; OWN_HDR])?;
                let body = opt_slice(ext.cast::<core::mem::MaybeUninit<u8>>(), stride as usize);
                c_try(|| crate::abi::inline::sift_hbytes_room(out_r, body.len()).copy_from_slice(body))?;
                out_r.len += body.len();
                let hash = group_keys_put(
                    owner_r.gkeys.cast::<sift_abi::handles::SiftAggGenKeys>().as_mut(),
                    set,
                    &key,
                    opt_slice(str_in.as_ptr().cast(), str_in.len()),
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
                    let same = same_text(owner_r, opt_slice(ext, stride as usize), j as i32);
                    let dst_ts = &mut *out_r.buf.add(OWN_HDR + (offs[j] as usize)).cast::<SiftTextSlot>();
                    dst_ts.pad = ((same + 1) as i64) << TSLOT_SAME_SHIFT;
                    dst_ts.v0 = 0;
                    if same < 0 {
                        let text = crate::abi::pg_leaves::u64_p::<u8>(ts.v0);
                        crate::leaf::append_bytes(out_r, opt_slice(text, ts.v1 as u32 as usize))?;
                    }
                }
                for (j, call) in gen_calls.iter().enumerate() {
                    if crate::common::agg_is_gen(call.kind) {
                        let acc = ext.add(offs[j] as usize);
                        crate::generic::exports::agg_gen_state_put(&mut *agen, j as i32, &*acc.cast(), out_r)?;
                    }
                }
                let padding = out_r.len.wrapping_neg() & 7;
                if padding != 0 {
                    crate::leaf::append_bytes(out_r, &[0; 7][..padding])?;
                }
                let out_len = out_r.len;
                if out_len > u32::MAX as usize {
                    return Err(SiftError::limit(
                        format!("a group record of {out_len} bytes is over 4 GB"),
                        "Use shorter or fewer key and aggregate columns.",
                    ));
                }
                let len32 = out_len as u32;
                let mut hdr = crate::common::ByteCursor::new(opt_slice_mut(out_r.buf, OWN_HDR));
                hdr.put_u32(len32);
                hdr.put_u32(SIFT_REC_OWN);
                hdr.put_u64(hash);
                hdr.put_u64(nulls);
                c_try(|| put(arg, hash, out_r.buf.cast(), len32))?;
            }
            c_try(|| crate::abi::inline::sift_hbytes_free(out_r))
        })();
        crate::common::status(res, err)
    }
}
pub unsafe extern "C" fn sift_rs_group_own_merge(
    sh: *const c_void,
    m: *mut crate::abi::vec::CSiftRecMerge,
    rec: *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let res = (|| -> Result<(), SiftError> {
            let set = &*set_from_shape(&*sh.cast());
            let owner = set.owner;
            let owner_r = &*owner;
            let (stride, agen) = (owner_r.stride, owner_r.r#gen);
            let calls_s = &*(*owner_r.spec).calls;
            let offs = opt_slice(owner_r.off, calls_s.len());
            let nulls = u64::from_ne_bytes(opt_slice(rec.add(16), 8).try_into().unwrap_or([0; 8]));
            let merge = &mut *m;
            let mut ext_copy: *mut u8 = merge.ext_copy.cast();
            if ext_copy.is_null() {
                ext_copy = crate::common::pg_alloc_bytes((*merge.ht).cxt(), stride as usize, 16, false)?;
                merge.ext_copy = ext_copy.cast();
            }
            opt_slice_mut(ext_copy, stride as usize).copy_from_slice(opt_slice(rec.add(OWN_HDR), stride as usize));
            let rec_len = rec.cast::<u32>().read_unaligned() as usize;
            let keys_off = OWN_HDR + stride as usize;
            let mut tail = opt_slice(rec.add(keys_off), rec_len.saturating_sub(keys_off));
            let layout = SetKeys {
                indices: &set.kidx[..set.nk as usize],
                pack: set.packed.then_some(&set.pack),
                wide: set.wide,
            };
            let slot = group_keys_take(&mut *owner, layout, &mut *merge.ht, nulls, &mut tail)?;
            let mut at = tail.as_ptr().cast::<c_char>();
            let dst = (*merge.ht).state_ptr(slot);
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
                        first.add(record_text_offset(
                            owner_r,
                            opt_slice(rec.add(OWN_HDR), stride as usize),
                            (same - 1) as i32,
                        ))
                    } else {
                        at
                    };
                    let d_acc = dst.add(offs[j] as usize);
                    crate::group::ext::group_ext_merge_text(
                        &mut (*owner).tx,
                        call,
                        &mut *d_acc.cast(),
                        &*s_acc.cast(),
                        opt_slice(bytes.cast(), ts.v1 as usize),
                    )?;
                    if !inl && same == 0 {
                        at = at.add((ts.v1 as u32) as usize);
                    }
                }
            }
            for (j, call) in calls_s.iter().enumerate() {
                let d_acc = dst.add(offs[j] as usize);
                let s_acc = ext_copy.add(j * SIZEOF_AGG_ACC);
                if !agen.is_null() && crate::common::agg_is_gen(call.kind) {
                    at = crate::generic::exports::agg_gen_state_take(
                        &mut *agen,
                        j as i32,
                        &mut *d_acc.cast(),
                        &*s_acc.cast(),
                        at,
                    )?;
                } else if !is_text_slot(call) {
                    crate::leaf::sift_r3_cells_merge_acc(&mut *owner, call, &mut *d_acc.cast(), &*s_acc.cast())?;
                }
            }
            sift_rs_group_mem_check(&mut *owner, false)
        })();
        crate::common::status(res, err)
    }
}
pub(crate) fn recycle_sets(g: &mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    unsafe {
        if g.spilled {
            return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::Invariant {
                msg: "a state whose tables went to the spill was recycled".into(),
            }));
        }
        if g.fold_owed {
            return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::Invariant {
                msg: "a state was recycled before its grouping sets were summed".into(),
            }));
        }
        let naggs = (*g.spec).calls.count();
        for set in g.sets_mut() {
            crate::group::compact_emit::group_compact_free(set);
            if set.nk == 0 {
                opt_slice_mut(set.plain.cast::<u8>(), (naggs.max(1) as usize) * SIZEOF_AGG_ACC).fill(0);
            } else {
                crate::hash::table::sift_ht_clear(&raw mut set.ht);
            }
            set.plain_row = false;
            set.emitted = false;
            set.last_ng = 0;
            set.last_n = 0;
            set.gid_skip = 0;
        }
        g.fold_off = false;
        crate::group::dist_ops::group_dist_recycle(g);
        crate::group::rec::group_bulk_free(g);
        Ok(())
    }
}
pub(crate) fn reset_state(g: &mut CSiftAggGroup, mode: c_int) -> Result<(), sift_host::SiftError> {
    unsafe {
        let codes_in_flight = g.codes_in_flight;
        if mode != AGG_RESET_SPILL && codes_in_flight {
            return Err(sift_host::SiftError::new(sift_host::SiftErrorKind::Invariant {
                msg: "the values of the groups were given back while a batch holds their codes".into(),
            }));
        }
        if mode == AGG_RESET_RECYCLE as i32 {
            recycle_sets(g)?;
        } else if mode == AGG_RESET_EXPORT as i32 {
            let folded = g.fold >= 0 && !g.fold_off;
            let avail = g.budget.saturating_sub(g.dist_budget);
            let div = if folded { 1 } else { g.nsets().max(1) } as u64;
            let room = avail / div / 2;
            let cap = prevpower2_32(
                (SIFT_HT_MIN_SLOTS as u64).max((room / (SIZEOF_SLOT64 + 1 + g.stride as u64)).min(SIFT_SPILL_LOCAL_CAP))
                    as u32,
            );
            let fold = g.fold;
            for (s, set) in g.sets_mut().iter_mut().enumerate() {
                if set.nk > 0 {
                    let target = if folded && s as i32 != fold { SIFT_HT_MIN_SLOTS } else { cap };
                    crate::hash::table::shrink_to(&mut set.ht, target)?;
                }
            }
        }
        if !g.gkeys.is_null() && !codes_in_flight {
            sift_agg_genkeys_reset(g.gkeys);
        }
        if let Some(ag) = g.r#gen.as_mut() {
            (if mode == AGG_RESET_RECYCLE as i32 {
                crate::generic::exports::agg_gen_restart(ag)
            } else {
                crate::generic::exports::agg_gen_release(ag)
            })?;
        }
        if mode == AGG_RESET_SPILL {
            crate::leaf::spill_stream::sift_r3_sp_tx_reset(g)
        } else {
            crate::abi::handles::sift_tarena_reset(&mut g.tx);
            Ok(())
        }
    }
}
pub(crate) fn native_values_reset(g: &mut CSiftAggGroup) -> Result<(), sift_host::SiftError> {
    if g.sets().iter().any(|set| set.is_compact() || (set.nk > 0 && set.ht.count() > 0)) {
        return Ok(());
    }
    reset_state(g, AGG_RESET_SPILL)
}
pub extern "C" fn sift_rs_group_own_begin(
    sh: Option<&crate::abi::vec::CSiftRadixShape>,
    err: Option<&mut SiftErrBuf>,
) -> SiftStatus {
    let (Some(sh), Some(err)) = (sh, err) else { return SiftStatus::Ok };
    unsafe {
        let set = set_from_shape(sh);
        crate::common::status(native_values_reset(&mut *(*set).owner), err)
    }
}
pub extern "C" fn sift_rs_group_own_held(sh: Option<&crate::abi::vec::CSiftRadixShape>) -> u64 {
    let Some(sh) = sh else { return 0 };
    unsafe {
        let set = set_from_shape(sh);
        values_held(&*(*set).owner)
    }
}
