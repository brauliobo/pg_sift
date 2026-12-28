use crate::abi::agg::CSiftKeyDict;
use crate::abi::vec::{CSiftAggSlot64, CSiftGranuleDict, CSiftSaltedHT, PG_MAX_ALLOC_SIZE};
use crate::abi::vec::{CSiftStrView, SVEC_BOOL, SVEC_DICT32, SVEC_I32, SVEC_STRVIEW};
use crate::abi::vec::{allocate, resize};
use crate::c::sift_host_free;
use crate::common::{vec_int_at, vec_is_valid};
use crate::consts::{SIFT_AGG_MAX_KEYS, SIFT_PACK_MAX_KEYS};
use crate::group::cmp::CSiftPackSpec;
use crate::hash::table::{
    InsertKey, copy_key, ht_probe_insert, ht_probe_insert_with, reserve_batch, sift_ht_use_simd,
    upsert_lenpfx_lazy,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::vexpr::agg_kern::sift_aggk_hash_str_batch;
use core::ffi::c_int;
use core::mem::size_of;
use core::{ptr, slice};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_group::pack::{inline_pack_get, inline_pack_key, inline_pack_plan};
use sift_host::SiftError;
use sift_ht::hash::{hash_bytes, hash1};
use sift_pg_core::sys::simd::agg_kern::agg_hash_bytes;
const WIDE_DICT_KEYS: usize = 4;
const WIDE_DICT_CAP: usize = 1024;
const WIDE_DICT_PROBE: usize = 4;
/// C-ABI mirror of `SiftInlineKey16` (`src/agg/planning.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftInlineKey16 {
    pub u64s: [u64; 2],
}
/// C-ABI mirror of `SiftWideBatch` (`src/agg/gen/gen.h`, size 64).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWideBatch {
    pub buf: *mut u8,
    pub cap: usize,
    pub off: *mut u32,
    pub len: *mut u32,
    pub nulls: *mut u64,
    pub hash: *mut u64,
    pub cap_rows: u16,
    pub dcache: *mut CSiftWideDictCache,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct WideDictEnt {
    k: [u64; WIDE_DICT_KEYS],
    nulls: u64,
    hash: u64,
    slot: *mut CSiftAggSlot64,
    epoch: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWideDictCache {
    ent: [WideDictEnt; WIDE_DICT_CAP],
    epoch: u32,
    ht: *const CSiftSaltedHT,
    ht_gen: u32,
    ht_cap: u64,
    ht_lock_at: u64,
    nk: c_int,
    dgen: [u64; WIDE_DICT_KEYS],
    dn: [u32; WIDE_DICT_KEYS],
    dbytes: [u32; WIDE_DICT_KEYS],
}
#[inline]
fn null_key_hash() -> u64 {
    hash1(hash_bytes(&[]) ^ 1)
}
#[inline]
fn grow_cap(cur: usize, need: usize) -> Option<usize> {
    if need > PG_MAX_ALLOC_SIZE {
        return None;
    }
    let mut cap = cur.max(4096);
    while cap < need {
        if cap >= PG_MAX_ALLOC_SIZE / 2 {
            cap = PG_MAX_ALLOC_SIZE;
            break;
        }
        cap *= 2;
    }
    Some(cap)
}
#[cold]
#[inline(never)]
fn batch_room_grow(wb: &mut CSiftWideBatch, need: usize) -> Result<(), SiftError> {
    let new_cap = grow_cap(wb.cap, need).ok_or_else(|| {
        SiftError::limit(
            "the keys of a batch of groups exceed MaxAllocSize",
            "Group by a shorter value.",
        )
    })?;
    wb.buf = unsafe { resize(wb.buf.cast(), new_cap)? }.cast();
    wb.cap = new_cap;
    Ok(())
}
#[inline(always)]
fn batch_room(wb: &mut CSiftWideBatch, need: usize) -> Result<(), SiftError> {
    if need <= wb.cap {
        return Ok(());
    }
    batch_room_grow(wb, need)
}
#[derive(Copy, Clone)]
struct WideKeyMeta {
    vtype: u32,
    all_valid: bool,
    valid: *const u64,
    data: *const u8,
    dict: *const CSiftGranuleDict,
}
impl WideKeyMeta {
    #[inline(always)]
    fn from_vec(kv: &CSiftVec) -> Self {
        Self {
            vtype: kv.r#type,
            all_valid: kv.all_valid,
            valid: kv.valid.cast_const(),
            data: kv.data.cast_const().cast::<u8>(),
            dict: kv.dict.cast::<CSiftGranuleDict>(),
        }
    }
    #[inline(always)]
    unsafe fn is_valid(&self, r: usize) -> bool {
        self.all_valid || ((unsafe { *self.valid.add(r >> 6) } >> (r & 63)) & 1) != 0
    }
    #[inline(always)]
    unsafe fn int_at(&self, r: usize) -> i64 {
        unsafe {
            match self.vtype {
                SVEC_I32 => i64::from(*self.data.cast::<i32>().add(r)),
                SVEC_BOOL => i64::from(*self.data.add(r)),
                _ => *self.data.cast::<i64>().add(r),
            }
        }
    }
}
pub unsafe fn sift_pack_plan(
    width: *const u8,
    sign: *const bool,
    nk: c_int,
    ps: *mut CSiftPackSpec,
) -> bool {
    unsafe {
        let mut spec = CSiftPackSpec {
            nk,
            width: [0; SIFT_PACK_MAX_KEYS],
            sign: [false; SIFT_PACK_MAX_KEYS],
            shift: [0; SIFT_PACK_MAX_KEYS],
        };
        if nk < 2 || (nk as usize) > SIFT_PACK_MAX_KEYS {
            *ps = spec;
            return false;
        }
        let n = nk as usize;
        let (ws, ss) = (
            slice::from_raw_parts(width, n),
            slice::from_raw_parts(sign, n),
        );
        spec.width[..n].copy_from_slice(ws);
        spec.sign[..n].copy_from_slice(ss);
        let ok = inline_pack_plan(&spec.width[..n], &mut spec.shift[..n]);
        *ps = spec;
        ok
    }
}
pub unsafe fn sift_pack_key(
    ps: *const CSiftPackSpec,
    x: *const i64,
    nulls: u64,
    k: &mut CSiftInlineKey16,
) -> u64 {
    let (spec, vals) = unsafe {
        let spec = &*ps;
        (spec, slice::from_raw_parts(x, spec.nk as usize))
    };
    let n = spec.nk as usize;
    let (u64s, h) = inline_pack_key(&spec.width[..n], &spec.shift[..n], vals, nulls);
    *k = CSiftInlineKey16 { u64s };
    h
}
pub unsafe fn sift_pack_batch(
    ps: *const CSiftPackSpec,
    kv: *const *mut CSiftVec,
    sel: *const u16,
    n: u16,
    hash: *mut u64,
    keys: *mut CSiftInlineKey16,
) {
    let n_u = usize::from(n);
    let (spec, kvs, sel_s, hash_s, keys_s) = unsafe {
        let spec = &*ps;
        let nk = spec.nk as usize;
        (
            spec,
            slice::from_raw_parts(kv, nk),
            slice::from_raw_parts(sel, n_u),
            slice::from_raw_parts_mut(hash, n_u),
            slice::from_raw_parts_mut(keys, n_u),
        )
    };
    let nk = spec.nk as usize;
    for k in 0..n_u {
        let mut x = [0i64; SIFT_PACK_MAX_KEYS];
        let mut nulls = 0u64;
        let r = usize::from(sel_s[k]);
        for (i, xi) in x.iter_mut().enumerate().take(nk) {
            let (valid, val) = unsafe {
                let v = &*kvs[i];
                let valid = vec_is_valid(v, r);
                (valid, if valid { vec_int_at(v, r) } else { 0 })
            };
            *xi = val;
            nulls |= u64::from(!valid) << i;
        }
        let (u64s, h) = inline_pack_key(&spec.width[..nk], &spec.shift[..nk], &x[..nk], nulls);
        keys_s[k] = CSiftInlineKey16 { u64s };
        hash_s[k] = h;
    }
}
pub unsafe fn sift_pack_get(
    ps: *const CSiftPackSpec,
    k: *const CSiftInlineKey16,
    i: c_int,
    x: &mut i64,
) -> bool {
    let idx = i as usize;
    let (spec, key) = unsafe { (&*ps, &*k) };
    let Some(val) = inline_pack_get(
        spec.width[idx],
        spec.shift[idx],
        spec.sign[idx],
        key.u64s,
        idx,
    ) else {
        return false;
    };
    *x = val;
    true
}
pub(crate) unsafe fn wide_batch_init(
    wb: *mut CSiftWideBatch,
    cx: *mut HostMemCtx,
    rows: u16,
) -> Result<(), SiftError> {
    let r = usize::from(rows);
    unsafe {
        let alloc = |len: usize| allocate(cx, len.max(1), 8, false);
        let buf = alloc(4096)?.cast();
        let off = alloc(r * size_of::<u32>())?.cast();
        let len = alloc(r * size_of::<u32>())?.cast();
        let nulls = alloc(r * size_of::<u64>())?.cast();
        let hash = alloc(r * size_of::<u64>())?.cast();
        *wb = CSiftWideBatch {
            buf,
            cap: 4096,
            off,
            len,
            nulls,
            hash,
            cap_rows: rows,
            dcache: ptr::null_mut(),
        };
    }
    Ok(())
}
pub unsafe fn sift_wide_batch_free(wb: *mut CSiftWideBatch) {
    let b = unsafe { &mut *wb };
    let ptrs: [*mut core::ffi::c_void; 6] = [
        b.buf.cast(),
        b.off.cast(),
        b.len.cast(),
        b.nulls.cast(),
        b.hash.cast(),
        b.dcache.cast(),
    ];
    for p in ptrs {
        if !p.is_null() {
            unsafe { sift_host_free(p) };
        }
    }
}
fn append_dict32_code(
    b: &mut CSiftWideBatch,
    at: &mut usize,
    kv: &CSiftVec,
    code: usize,
) -> Result<(), SiftError> {
    let (src, slen) = unsafe {
        let d = &*kv.dict.cast::<CSiftGranuleDict>();
        let off0 = *d.off.add(code) as usize;
        (
            d.bytes.cast::<u8>().add(off0),
            (*d.off.add(code + 1) as usize - off0) as u32,
        )
    };
    let (mut buf, mut cap) = (b.buf, b.cap);
    unsafe { write_len_bytes(b, &mut buf, &mut cap, at, src, slen) }
}
struct UpsertStrviewPassArgs {
    ht: *mut CSiftSaltedHT,
    sel: *const u16,
    valid: *const u64,
    views: *const CSiftStrView,
    hash: *mut u64,
    slots: *mut *mut CSiftAggSlot64,
    n_usize: usize,
    null_hash: Option<u64>,
}
unsafe fn upsert_strview_pass(
    UpsertStrviewPassArgs {
        ht,
        sel,
        valid,
        views,
        hash,
        slots,
        n_usize,
        null_hash,
    }: UpsertStrviewPassArgs,
) -> Result<(), SiftError> {
    unsafe {
        for k in 0..n_usize {
            let r = usize::from(*sel.add(k));
            let is_null = !valid.is_null() && (((*valid.add(r >> 6)) >> (r & 63)) & 1) == 0;
            if is_null && let Some(nh) = null_hash {
                *hash.add(k) = nh;
            }
            let mut found = false;
            let mut slot = ptr::null_mut();
            {
                let hk = *hash.add(k);
                if is_null {
                    ht_probe_insert(
                        &mut *ht,
                        hk,
                        InsertKey::Wide(ptr::null(), 0, ptr::null(), 0, 1),
                        true,
                        &mut found,
                        &mut slot,
                    )
                } else {
                    let sv = &*views.add(r);
                    let bytes = sv.as_bytes();
                    upsert_lenpfx_lazy(ht, hk, bytes.as_ptr().cast(), sv.len, &mut found, &mut slot)
                }
            }?;
            *slots.add(k) = slot;
        }
        Ok(())
    }
}
#[inline(always)]
fn ensure_cached_room(
    b: &mut CSiftWideBatch,
    buf: &mut *mut u8,
    cap: &mut usize,
    need: usize,
) -> Result<(), SiftError> {
    if need > *cap {
        batch_room_grow(b, need)?;
        *buf = b.buf;
        *cap = b.cap;
    }
    Ok(())
}
#[inline(always)]
unsafe fn write_len_bytes(
    b: &mut CSiftWideBatch,
    buf: &mut *mut u8,
    cap: &mut usize,
    at: &mut usize,
    src: *const u8,
    slen: u32,
) -> Result<(), SiftError> {
    let need = *at + 4 + slen as usize;
    ensure_cached_room(b, buf, cap, need)?;
    unsafe {
        ptr::write_unaligned((*buf).add(*at).cast::<u32>(), slen);
        if slen > 0 {
            copy_key(src, (*buf).add(*at + 4), slen as usize);
        }
    }
    *at = need;
    Ok(())
}
#[inline(always)]
unsafe fn append_meta_key(
    b: &mut CSiftWideBatch,
    buf: &mut *mut u8,
    cap: &mut usize,
    at: &mut usize,
    m: &WideKeyMeta,
    r: usize,
) -> Result<(), SiftError> {
    unsafe {
        if m.vtype == SVEC_DICT32 {
            let (src, slen) = {
                let d = &*m.dict;
                let code = *m.data.cast::<u32>().add(r) as usize;
                let off0 = *d.off.add(code) as usize;
                let off1 = *d.off.add(code + 1) as usize;
                (d.bytes.cast::<u8>().add(off0), (off1 - off0) as u32)
            };
            return write_len_bytes(b, buf, cap, at, src, slen);
        }
        if m.vtype == SVEC_STRVIEW {
            let s = &*m.data.cast::<CSiftStrView>().add(r);
            return write_len_bytes(b, buf, cap, at, s.as_bytes().as_ptr(), s.len);
        }
        let need = *at + 8;
        ensure_cached_room(b, buf, cap, need)?;
        ptr::write_unaligned((*buf).add(*at).cast::<i64>(), m.int_at(r));
        *at = need;
        Ok(())
    }
}
pub unsafe fn sift_rs_wide_batch_build(
    wb: *mut CSiftWideBatch,
    kidx: *const c_int,
    nk: c_int,
    keyvec: *const *mut CSiftVec,
    sel: *const u16,
    n: u16,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(wide_batch_build(&mut *wb, kidx, nk, keyvec, sel, n), err) }
}
pub(crate) unsafe fn wide_batch_build(
    b: &mut CSiftWideBatch,
    kidx: *const c_int,
    nk: c_int,
    keyvec: *const *mut CSiftVec,
    sel: *const u16,
    n: u16,
) -> Result<(), SiftError> {
    unsafe {
        if n > b.cap_rows {
            let nr = usize::from(n);
            b.off = resize(b.off.cast(), nr * size_of::<u32>())?.cast();
            b.len = resize(b.len.cast(), nr * size_of::<u32>())?.cast();
            b.nulls = resize(b.nulls.cast(), nr * size_of::<u64>())?.cast();
            b.hash = resize(b.hash.cast(), nr * size_of::<u64>())?.cast();
            b.cap_rows = n;
        }
        let mut at = 0usize;
        let n_usize = usize::from(n);
        let nk_usize = nk as usize;
        let mut storage = [core::mem::MaybeUninit::<WideKeyMeta>::uninit(); SIFT_AGG_MAX_KEYS];
        let mut all_fixed = true;
        let mut all_valid = true;
        for i in 0..nk_usize {
            let kv = &*(*keyvec.add(*kidx.add(i) as usize));
            if kv.r#type == SVEC_DICT32 || kv.r#type == SVEC_STRVIEW {
                all_fixed = false;
            }
            if !kv.all_valid {
                all_valid = false;
            }
            storage[i].write(WideKeyMeta::from_vec(kv));
        }
        let metas = slice::from_raw_parts(storage.as_ptr().cast::<WideKeyMeta>(), nk_usize);
        let pre_need = n_usize.saturating_mul(nk_usize).saturating_mul(8);
        batch_room(b, pre_need)?;
        let (off_ptr, len_ptr, nulls_ptr, hash_ptr) = (b.off, b.len, b.nulls, b.hash);
        let (mut buf, mut cap) = (b.buf, b.cap);
        if all_fixed && all_valid {
            let row_bytes = nk_usize * 8;
            for k in 0..n_usize {
                let r = usize::from(*sel.add(k));
                let start = at;
                for m in metas {
                    ptr::write_unaligned(buf.add(at).cast::<i64>(), m.int_at(r));
                    at += 8;
                }
                *off_ptr.add(k) = start as u32;
                *len_ptr.add(k) = row_bytes as u32;
                *nulls_ptr.add(k) = 0;
            }
        } else if all_valid {
            for k in 0..n_usize {
                let r = usize::from(*sel.add(k));
                let start = at;
                for m in metas {
                    append_meta_key(b, &mut buf, &mut cap, &mut at, m, r)?;
                }
                *off_ptr.add(k) = start as u32;
                *len_ptr.add(k) = (at - start) as u32;
                *nulls_ptr.add(k) = 0;
            }
        } else {
            for k in 0..n_usize {
                let r = usize::from(*sel.add(k));
                let start = at;
                let mut nulls = 0u64;
                for (i, m) in metas.iter().enumerate() {
                    if !m.is_valid(r) {
                        nulls |= 1u64 << i;
                    } else if all_fixed {
                        ptr::write_unaligned(buf.add(at).cast::<i64>(), m.int_at(r));
                        at += 8;
                    } else {
                        append_meta_key(b, &mut buf, &mut cap, &mut at, m, r)?;
                    }
                }
                *off_ptr.add(k) = start as u32;
                *len_ptr.add(k) = (at - start) as u32;
                *nulls_ptr.add(k) = nulls;
            }
        }
        if !sift_simd::agg::wide_batch_hash_hw(buf, off_ptr, len_ptr, nulls_ptr, hash_ptr, n_usize)
        {
            for k in 0..n_usize {
                let start = *off_ptr.add(k) as usize;
                let len = *len_ptr.add(k) as usize;
                let bytes = slice::from_raw_parts(buf.add(start), len);
                *hash_ptr.add(k) = hash1(agg_hash_bytes(bytes) ^ *nulls_ptr.add(k));
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_wide_batch_upsert(
    ht: *mut CSiftSaltedHT,
    wb: *const CSiftWideBatch,
    n: u16,
    slots: *mut *mut CSiftAggSlot64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(wide_batch_upsert(ht, wb, n, slots), err) }
}
unsafe fn wide_batch_upsert_loop<const USE_SIMD: bool>(
    ht: &mut CSiftSaltedHT,
    b: &CSiftWideBatch,
    n: usize,
    slots: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    // SAFETY: caller reserved `ht` for `n` rows so `ht.ctrl`/`ht.slots` do not reallocate,
    // and `b.{hash,off,len,nulls}` + `slots` are valid for `n` elements.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        const PREFETCH_PROBE_AHEAD: usize = 12;
        #[cfg(target_arch = "x86_64")]
        const PREFETCH_KEY_AHEAD: usize = 4;
        #[cfg(target_arch = "x86_64")]
        for p in 0..n.min(PREFETCH_PROBE_AHEAD) {
            crate::hash::table::prefetch_probe(ht, *b.hash.add(p));
        }
        for k in 0..n {
            #[cfg(target_arch = "x86_64")]
            {
                if k + PREFETCH_PROBE_AHEAD < n {
                    crate::hash::table::prefetch_probe(ht, *b.hash.add(k + PREFETCH_PROBE_AHEAD));
                }
                if k + PREFETCH_KEY_AHEAD < n {
                    crate::hash::table::prefetch_wide_key(ht, *b.hash.add(k + PREFETCH_KEY_AHEAD));
                }
            }
            let mut found = false;
            let mut slot = ptr::null_mut();
            let h = *b.hash.add(k);
            let off = *b.off.add(k) as usize;
            let len = *b.len.add(k);
            let nulls = *b.nulls.add(k);
            ht_probe_insert_with::<false, USE_SIMD>(
                ht,
                h,
                InsertKey::Wide(b.buf.add(off), len, ptr::null(), 0, nulls),
                true,
                &mut found,
                &mut slot,
            )?;
            *slots.add(k) = slot;
        }
        Ok(())
    }
}
pub(crate) unsafe fn wide_batch_upsert(
    ht: *mut CSiftSaltedHT,
    wb: *const CSiftWideBatch,
    n: u16,
    slots: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    unsafe {
        reserve_batch(&mut *ht, u32::from(n))?;
        let b = &*wb;
        let n_us = usize::from(n);
        if sift_ht_use_simd.load(core::sync::atomic::Ordering::Relaxed) {
            wide_batch_upsert_loop::<true>(&mut *ht, b, n_us, slots)
        } else {
            wide_batch_upsert_loop::<false>(&mut *ht, b, n_us, slots)
        }
    }
}
#[derive(Debug)]
pub struct SiftRsWideDictUpsertArgs<'a0> {
    pub wb: *mut CSiftWideBatch,
    pub cx: *mut HostMemCtx,
    pub ht: *mut CSiftSaltedHT,
    pub kidx: *const c_int,
    pub nk: c_int,
    pub keyvec: *const *mut CSiftVec,
    pub sel: *const u16,
    pub n: u16,
    pub hash: *mut u64,
    pub slots: *mut *mut CSiftAggSlot64,
    pub handled_out: *mut bool,
    pub err: &'a0 mut SiftErrBuf,
}
pub unsafe fn sift_rs_wide_dict_upsert(
    SiftRsWideDictUpsertArgs {
        wb,
        cx,
        ht,
        kidx,
        nk,
        keyvec,
        sel,
        n,
        hash,
        slots,
        handled_out,
        err,
    }: SiftRsWideDictUpsertArgs<'_>,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            wide_dict_upsert(WideDictUpsertArgs {
                wb,
                cx,
                ht,
                kidx,
                nk,
                keyvec,
                sel,
                n,
                hash,
                slots,
                handled_out,
            }),
            err,
        )
    }
}
pub(crate) struct WideDictUpsertArgs {
    pub(crate) wb: *mut CSiftWideBatch,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) ht: *mut CSiftSaltedHT,
    pub(crate) kidx: *const c_int,
    pub(crate) nk: c_int,
    pub(crate) keyvec: *const *mut CSiftVec,
    pub(crate) sel: *const u16,
    pub(crate) n: u16,
    pub(crate) hash: *mut u64,
    pub(crate) slots: *mut *mut CSiftAggSlot64,
    pub(crate) handled_out: *mut bool,
}
pub(crate) unsafe fn wide_dict_upsert(
    WideDictUpsertArgs {
        wb,
        cx,
        ht,
        kidx,
        nk,
        keyvec,
        sel,
        n,
        hash,
        slots,
        handled_out,
    }: WideDictUpsertArgs,
) -> Result<(), SiftError> {
    unsafe {
        *handled_out = false;
        if nk < 2 || (nk as usize) > WIDE_DICT_KEYS {
            return Ok(());
        }
        let nk_usize = nk as usize;
        let mut has_dict = false;
        for i in 0..nk_usize {
            let t = { (*(*keyvec.add(*kidx.add(i) as usize))).r#type };
            if t == SVEC_DICT32 {
                has_dict = true;
            } else if t == SVEC_STRVIEW {
                return Ok(());
            }
        }
        if !has_dict {
            return Ok(());
        }
        reserve_batch(&mut *ht, u32::from(n))?;
        let b = &mut *wb;
        if b.dcache.is_null() {
            let p = allocate(cx, size_of::<CSiftWideDictCache>(), 8, true)?;
            b.dcache = p.cast();
        }
        let (dc, htr) = (&mut *b.dcache, &*ht);
        let mut reset = dc.epoch == 0
            || dc.ht != ht.cast_const()
            || dc.ht_gen != htr.gen_id
            || dc.ht_cap != u64::from(htr.capacity)
            || dc.ht_lock_at != u64::from(htr.lock_at)
            || dc.nk != nk;
        if !reset {
            for i in 0..nk_usize {
                let kv = &*(*keyvec.add(*kidx.add(i) as usize));
                if kv.r#type == SVEC_DICT32 {
                    let kd = &*kv.dict.cast::<CSiftKeyDict>();
                    let dbytes = *kd.d.off.add(kd.d.n as usize);
                    if kd.gen_id == 0
                        || dc.dgen[i] != kd.gen_id
                        || dc.dn[i] != kd.d.n
                        || dc.dbytes[i] != dbytes
                    {
                        reset = true;
                        break;
                    }
                }
            }
        }
        if reset {
            dc.epoch = dc.epoch.wrapping_add(1);
            if dc.epoch == 0 {
                for ent in &mut dc.ent {
                    ent.epoch = 0;
                }
                dc.epoch = 1;
            }
            dc.ht = ht;
            dc.ht_gen = htr.gen_id;
            dc.ht_cap = u64::from(htr.capacity);
            dc.ht_lock_at = u64::from(htr.lock_at);
            dc.nk = nk;
            for i in 0..nk_usize {
                let kv = &*(*keyvec.add(*kidx.add(i) as usize));
                if kv.r#type == SVEC_DICT32 {
                    let kd = &*kv.dict.cast::<CSiftKeyDict>();
                    dc.dgen[i] = kd.gen_id;
                    dc.dn[i] = kd.d.n;
                    dc.dbytes[i] = *kd.d.off.add(kd.d.n as usize);
                } else {
                    dc.dgen[i] = 0;
                }
            }
        }
        for k in 0..usize::from(n) {
            let r = usize::from(*sel.add(k));
            let mut vals = [0u64; WIDE_DICT_KEYS];
            let mut nulls = 0u64;
            for (i, slot_val) in vals.iter_mut().enumerate().take(nk_usize) {
                let kv = &*(*keyvec.add(*kidx.add(i) as usize));
                if !vec_is_valid(kv, r) {
                    nulls |= 1u64 << i;
                } else if kv.r#type == SVEC_DICT32 {
                    *slot_val = u64::from(*kv.data.cast::<u32>().add(r));
                } else {
                    *slot_val = vec_int_at(kv, r) as u64;
                }
            }
            let ch = hash1(vals[0] ^ hash1(vals[1] ^ hash1(vals[2] ^ vals[3] ^ nulls)));
            let home = (ch as usize) & (WIDE_DICT_CAP - 1);
            let mut hit_idx: Option<usize> = None;
            let mut cached = false;
            for p in 0..WIDE_DICT_PROBE {
                let idx = (home + p) & (WIDE_DICT_CAP - 1);
                let e = &dc.ent[idx];
                if e.epoch != dc.epoch {
                    hit_idx = Some(idx);
                    break;
                }
                if e.nulls == nulls && e.k == vals {
                    *slots.add(k) = e.slot;
                    *hash.add(k) = e.hash;
                    cached = true;
                    break;
                }
            }
            if cached {
                continue;
            }
            let mut at = 0usize;
            for (i, &val_i) in vals.iter().enumerate().take(nk_usize) {
                if ((nulls >> i) & 1) != 0 {
                    continue;
                }
                let kv = &*(*keyvec.add(*kidx.add(i) as usize));
                if kv.r#type == SVEC_DICT32 {
                    append_dict32_code(b, &mut at, kv, val_i as usize)?;
                } else {
                    batch_room(b, at + 8)?;
                    ptr::copy_nonoverlapping(val_i.to_ne_bytes().as_ptr(), b.buf.add(at), 8);
                    at += 8;
                }
            }
            let gh = hash1(hash_bytes(slice::from_raw_parts(b.buf, at)) ^ nulls);
            let mut found = false;
            let mut slot = ptr::null_mut();
            ht_probe_insert(
                &mut *ht,
                gh,
                InsertKey::Wide(b.buf, at as u32, ptr::null(), 0, nulls),
                true,
                &mut found,
                &mut slot,
            )?;
            let target = hit_idx.unwrap_or(home);
            dc.ent[target] = WideDictEnt {
                k: vals,
                nulls,
                hash: gh,
                slot,
                epoch: dc.epoch,
            };
            *slots.add(k) = slot;
            *hash.add(k) = gh;
        }
        *handled_out = true;
        Ok(())
    }
}
pub(crate) unsafe fn str_batch_upsert(
    ht: *mut CSiftSaltedHT,
    v_ref: &CSiftVec,
    sel: *const u16,
    n: u16,
    hash: *mut u64,
    slots: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    unsafe {
        let views = v_ref.data.cast::<CSiftStrView>();
        let valid = if v_ref.all_valid {
            ptr::null()
        } else {
            v_ref.valid.cast_const()
        };
        let gen0 = (*ht).gen_id;
        sift_aggk_hash_str_batch(hash, views.cast(), valid, sel, n);
        let nh = null_key_hash();
        let n_usize = usize::from(n);
        upsert_strview_pass(UpsertStrviewPassArgs {
            ht,
            sel,
            valid,
            views,
            hash,
            slots,
            n_usize,
            null_hash: Some(nh),
        })?;
        if (*ht).gen_id != gen0 {
            return upsert_strview_pass(UpsertStrviewPassArgs {
                ht,
                sel,
                valid,
                views,
                hash,
                slots,
                n_usize,
                null_hash: None,
            });
        }
        Ok(())
    }
}
