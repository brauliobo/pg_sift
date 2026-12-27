//! Live C-ABI exports for `src/agg/group/fast.h`, replacing `src/agg/group/fast.c` (429 LOC).
//!
//! Covers fixed-width inline key packing (`sift_pack_*`), batched byte keys
//! (`sift_wide_batch_*`), composite dictionary-code caching (`sift_wide_dict_upsert`),
//! and zero-copy string key batch upsert (`sift_str_batch_upsert`).

use crate::vexpr::agg_kern::sift_aggk_hash_str_batch;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use core::slice;
use sift_pg_core::sys::simd::agg_kern::agg_hash_bytes;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_group::pack::{inline_pack_get, inline_pack_key, inline_pack_plan};
use sift_ht::hash::{hash_bytes, hash1};

use crate::abi::vec::{CSiftAggSlot64, CSiftGranuleDict, CSiftSaltedHT, PG_MAX_ALLOC_SIZE};
use crate::abi::vec::{CSiftStrView, SVEC_BOOL, SVEC_DICT32, SVEC_I32, SVEC_STRVIEW};
use crate::c_host::sift_host_free;
use crate::group::cmp::CSiftPackSpec;
use crate::hash::table::{InsertKey, ht_probe_insert, reserve_batch, upsert_lenpfx_lazy};
use crate::shared::exec_abi_vec::CSiftVec;

use crate::abi::agg::CSiftKeyDict;
use crate::abi::vec::{allocate, resize};
use crate::common::{vec_int_at, vec_is_valid};
use sift_host::SiftError;

use crate::consts::SIFT_PACK_MAX_KEYS;
const WIDE_BATCH_STACK_KEYS: usize = 32;
const WIDE_DICT_KEYS: usize = 4;
const WIDE_DICT_CAP: usize = 1024;
const WIDE_DICT_PROBE: usize = 4;

/// C-ABI mirror of `SiftInlineKey16` (`src/agg/ht/ht.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftInlineKey16 {
    pub u64s: [u64; 2],
}

/// C-ABI mirror of `SiftWideBatch` (`src/agg/group/fast.h`, size 64).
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

/// Opaque C-ABI cache for `SiftWideDictCache` (`src/agg/group/fast.c`).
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
unsafe fn batch_room_grow(wb: &mut CSiftWideBatch, need: usize) -> Result<(), SiftError> {
    let new_cap = grow_cap(wb.cap, need).ok_or_else(|| SiftError::Limit {
        msg: "the keys of a batch of groups exceed MaxAllocSize".into(),
        detail: String::new(),
        hint: String::new(),
    })?;
    wb.buf = unsafe { resize(wb.buf.cast(), new_cap)? }.cast();
    wb.cap = new_cap;
    Ok(())
}

#[inline(always)]
unsafe fn batch_room(wb: &mut CSiftWideBatch, need: usize) -> Result<(), SiftError> {
    if need <= wb.cap {
        return Ok(());
    }
    // SAFETY: `wb` is valid and `need > wb.cap`.
    unsafe { batch_room_grow(wb, need) }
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
    const EMPTY: Self = Self {
        vtype: 0,
        all_valid: true,
        valid: ptr::null(),
        data: ptr::null(),
        dict: ptr::null(),
    };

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
        // SAFETY: `self.valid` covers word `r >> 6` when `!self.all_valid`.
        self.all_valid || ((unsafe { *self.valid.add(r >> 6) } >> (r & 63)) & 1) != 0
    }

    #[inline(always)]
    unsafe fn int_at(&self, r: usize) -> i64 {
        // SAFETY: `self.data` holds lanes matching `self.vtype` covering `r`.
        unsafe {
            match self.vtype {
                SVEC_I32 => i64::from(*self.data.cast::<i32>().add(r)),
                SVEC_BOOL => i64::from(*self.data.add(r)),
                _ => *self.data.cast::<i64>().add(r),
            }
        }
    }
}

/// Plans fixed-width inline key packing (`sift_pack_plan`).
///
/// # Safety
/// `width` and `sign` must cover `nk` elements (when `nk > 0`), and `ps` must be writable.
pub unsafe fn sift_pack_plan(
    width: *const u8,
    sign: *const bool,
    nk: c_int,
    ps: *mut CSiftPackSpec,
) -> bool {
    let mut spec = CSiftPackSpec {
        nk,
        width: [0; SIFT_PACK_MAX_KEYS],
        sign: [false; SIFT_PACK_MAX_KEYS],
        shift: [0; SIFT_PACK_MAX_KEYS],
    };
    if nk < 2 || (nk as usize) > SIFT_PACK_MAX_KEYS {
        // SAFETY: `ps` is writable.
        unsafe { *ps = spec };
        return false;
    }
    let n = nk as usize;
    // SAFETY: `width` and `sign` cover `n` readable elements.
    let (ws, ss) = unsafe {
        (
            slice::from_raw_parts(width, n),
            slice::from_raw_parts(sign, n),
        )
    };
    spec.width[..n].copy_from_slice(ws);
    spec.sign[..n].copy_from_slice(ss);
    let ok = inline_pack_plan(&spec.width[..n], &mut spec.shift[..n]);
    // SAFETY: `ps` is writable.
    unsafe { *ps = spec };
    ok
}

/// Packs one tuple of integer keys into a 16-byte inline key (`sift_pack_key`).
///
/// # Safety
/// `ps`, `x` (`ps.nk` entries), and `k` must be valid pointers.
pub unsafe fn sift_pack_key(
    ps: *const CSiftPackSpec,
    x: *const i64,
    nulls: u64,
    k: *mut CSiftInlineKey16,
) -> u64 {
    // SAFETY: `ps`, `x[..ps.nk]`, and `k` are valid per caller contract.
    let (spec, vals) = unsafe {
        let spec = &*ps;
        (spec, slice::from_raw_parts(x, spec.nk as usize))
    };
    let n = spec.nk as usize;
    let (u64s, h) = inline_pack_key(&spec.width[..n], &spec.shift[..n], vals, nulls);
    // SAFETY: `k` is writable.
    unsafe { *k = CSiftInlineKey16 { u64s } };
    h
}

/// Batch-packs rows `sel[0..n]` into hashes and inline keys (`sift_pack_batch`).
///
/// # Safety
/// `ps`, `kv`, `sel`, `hash`, and `keys` must cover their respective lengths.
pub unsafe extern "C" fn sift_pack_batch(
    ps: *const CSiftPackSpec,
    kv: *const *mut CSiftVec,
    sel: *const u16,
    n: u16,
    hash: *mut u64,
    keys: *mut CSiftInlineKey16,
) {
    let n_u = usize::from(n);
    // SAFETY: caller guarantees all arrays cover `nk` / `n`.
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
            // SAFETY: `kvs[i]` is a valid `CSiftVec *` covering row `r`.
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

/// Extracts key `i` from a packed inline key (`sift_pack_get`).
///
/// # Safety
/// `ps`, `k`, and `x` must be valid pointers.
pub unsafe fn sift_pack_get(
    ps: *const CSiftPackSpec,
    k: *const CSiftInlineKey16,
    i: c_int,
    x: *mut i64,
) -> bool {
    let idx = i as usize;
    // SAFETY: `ps` and `k` are valid.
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
    // SAFETY: `x` is writable.
    unsafe { *x = val };
    true
}

/// Initializes a `SiftWideBatch` via safe PG host allocations (`sift_rs_wide_batch_init`).
///
/// # Safety
/// `wb` must be writable; `cx` and `err` must be valid or null.
pub(crate) unsafe fn wide_batch_init(
    wb: *mut CSiftWideBatch,
    cx: *mut HostMemCtx,
    rows: u16,
) -> Result<(), SiftError> {
    let r = usize::from(rows);
    // SAFETY: allocates buffers inside `cx` with `SIFT_HOST_TRY` and initializes `wb`.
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

/// Frees a `SiftWideBatch` (`sift_wide_batch_free`).
///
/// # Safety
/// `wb` must have been initialized by `sift_wide_batch_init`.
pub unsafe extern "C" fn sift_wide_batch_free(wb: *mut CSiftWideBatch) {
    // SAFETY: `wb` is valid.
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
            // SAFETY: all non-null fields are PG allocations owned by `wb`.
            unsafe { sift_host_free(p) };
        }
    }
}

unsafe fn append_dict32_code(
    b: &mut CSiftWideBatch,
    at: &mut usize,
    kv: &CSiftVec,
    code: usize,
) -> Result<(), SiftError> {
    // SAFETY: `kv.dict` is a valid `CSiftGranuleDict`.
    let (src, slen) = unsafe {
        let d = &*kv.dict.cast::<CSiftGranuleDict>();
        let off0 = *d.off.add(code) as usize;
        (
            d.bytes.cast::<u8>().add(off0),
            (*d.off.add(code + 1) as usize - off0) as u32,
        )
    };
    let (mut buf, mut cap) = (b.buf, b.cap);
    // SAFETY: appends length-prefixed dict string into `b.buf`.
    unsafe { write_len_bytes(b, &mut buf, &mut cap, at, src, slen) }
}

#[allow(clippy::too_many_arguments)]
unsafe fn upsert_strview_pass(
    ht: *mut CSiftSaltedHT,
    sel: *const u16,
    valid: *const u64,
    views: *const CSiftStrView,
    hash: *mut u64,
    slots: *mut *mut CSiftAggSlot64,
    n_usize: usize,
    null_hash: Option<u64>,
) -> Result<(), SiftError> {
    for k in 0..n_usize {
        // SAFETY: `sel` covers `k`.
        let r = usize::from(unsafe { *sel.add(k) });
        let is_null = !valid.is_null()
            // SAFETY: `valid` covers word `r >> 6`.
            && ((unsafe { *valid.add(r >> 6) } >> (r & 63)) & 1) == 0;
        if is_null && let Some(nh) = null_hash {
            // SAFETY: `hash` covers `k`.
            unsafe { *hash.add(k) = nh };
        }
        let mut found = false;
        let mut slot = ptr::null_mut();
        // SAFETY: upserts key into `ht`.
        unsafe {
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
        // SAFETY: `slots` covers `k`.
        unsafe { *slots.add(k) = slot };
    }
    Ok(())
}

#[inline(always)]
unsafe fn ensure_cached_room(
    b: &mut CSiftWideBatch,
    buf: &mut *mut u8,
    cap: &mut usize,
    need: usize,
) -> Result<(), SiftError> {
    if need > *cap {
        // SAFETY: grows `b.buf` and refreshes cached `buf`/`cap`.
        unsafe { batch_room_grow(b, need) }?;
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
    // SAFETY: ensures `*buf` has room for `need` bytes.
    unsafe { ensure_cached_room(b, buf, cap, need) }?;
    // SAFETY: `*buf` has room for `need` bytes and `src` has `slen` bytes.
    unsafe {
        ptr::write_unaligned((*buf).add(*at).cast::<u32>(), slen);
        if slen > 0 {
            ptr::copy_nonoverlapping(src, (*buf).add(*at + 4), slen as usize);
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
    if m.vtype == SVEC_DICT32 {
        // SAFETY: `m.dict` and `m.data` cover `r`.
        let (src, slen) = unsafe {
            let d = &*m.dict;
            let code = *m.data.cast::<u32>().add(r) as usize;
            let off0 = *d.off.add(code) as usize;
            let off1 = *d.off.add(code + 1) as usize;
            (d.bytes.cast::<u8>().add(off0), (off1 - off0) as u32)
        };
        // SAFETY: appends length-prefixed dict string into `buf`.
        return unsafe { write_len_bytes(b, buf, cap, at, src, slen) };
    }
    if m.vtype == SVEC_STRVIEW {
        // SAFETY: `m.data` holds `CSiftStrView` entries covering `r`.
        let s = unsafe { &*m.data.cast::<CSiftStrView>().add(r) };
        // SAFETY: `s` is valid and `write_len_bytes` ensures capacity.
        return unsafe { write_len_bytes(b, buf, cap, at, s.as_bytes().as_ptr(), s.len) };
    }
    let need = *at + 8;
    // SAFETY: ensures `*buf` has room for `need` bytes.
    unsafe { ensure_cached_room(b, buf, cap, need) }?;
    // SAFETY: `m` holds integer at `r` and `*buf` has room for 8 bytes.
    unsafe { ptr::write_unaligned((*buf).add(*at).cast::<i64>(), m.int_at(r)) };
    *at = need;
    Ok(())
}

/// Builds wide byte keys and hashes for rows `sel[0..n]` (`sift_rs_wide_batch_build`).
///
/// # Safety
/// All pointers must be valid for their respective counts.
pub unsafe fn sift_rs_wide_batch_build(
    wb: *mut CSiftWideBatch,
    kidx: *const c_int,
    nk: c_int,
    keyvec: *const *mut CSiftVec,
    sel: *const u16,
    n: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(wide_batch_build(wb, kidx, nk, keyvec, sel, n), err) }
}
pub(crate) unsafe fn wide_batch_build(
    wb: *mut CSiftWideBatch,
    kidx: *const c_int,
    nk: c_int,
    keyvec: *const *mut CSiftVec,
    sel: *const u16,
    n: u16,
) -> Result<(), SiftError> {
    // SAFETY: `wb` is valid.
    let b = unsafe { &mut *wb };
    if n > b.cap_rows {
        let nr = usize::from(n);
        // SAFETY: `b.off`, `b.len`, `b.nulls`, `b.hash` are live PG allocations.
        unsafe {
            b.off = resize(b.off.cast(), nr * size_of::<u32>())?.cast();
            b.len = resize(b.len.cast(), nr * size_of::<u32>())?.cast();
            b.nulls = resize(b.nulls.cast(), nr * size_of::<u64>())?.cast();
            b.hash = resize(b.hash.cast(), nr * size_of::<u64>())?.cast();
            b.cap_rows = n;
        }
    }

    let mut at = 0usize;
    let n_usize = usize::from(n);
    let nk_usize = nk as usize;
    let mut metas = [WideKeyMeta::EMPTY; WIDE_BATCH_STACK_KEYS];
    let mut all_fixed = nk_usize <= WIDE_BATCH_STACK_KEYS;
    let meta_n = nk_usize.min(WIDE_BATCH_STACK_KEYS);
    for (i, slot) in metas.iter_mut().enumerate().take(meta_n) {
        // SAFETY: `kidx[i]` indexes into `keyvec`.
        let kv = unsafe { &*(*keyvec.add(*kidx.add(i) as usize)) };
        if kv.r#type == SVEC_DICT32 || kv.r#type == SVEC_STRVIEW {
            all_fixed = false;
        }
        *slot = WideKeyMeta::from_vec(kv);
    }
    let pre_need = n_usize.saturating_mul(nk_usize).saturating_mul(8);
    // SAFETY: pre-reserves `b.buf` once for the batch.
    unsafe { batch_room(b, pre_need) }?;
    let (off_ptr, len_ptr, nulls_ptr) = (b.off, b.len, b.nulls);
    let (mut buf, mut cap) = (b.buf, b.cap);
    for k in 0..n_usize {
        // SAFETY: sel covers n rows and each key vector covers the selected row.
        let r = usize::from(unsafe { *sel.add(k) });
        let start = at;
        let mut nulls = 0u64;
        for i in 0..nk_usize {
            let extra;
            let m = if i < meta_n {
                &metas[i]
            } else {
                // SAFETY: kidx[i] indexes keyvec.
                extra = WideKeyMeta::from_vec(unsafe { &*(*keyvec.add(*kidx.add(i) as usize)) });
                &extra
            };
            // SAFETY: m covers r.
            if !unsafe { m.is_valid(r) } {
                nulls |= 1u64 << i;
            } else if all_fixed {
                // SAFETY: n * nk * 8 bytes were reserved for fixed-width keys.
                unsafe { ptr::write_unaligned(buf.add(at).cast::<i64>(), m.int_at(r)) };
                at += 8;
            } else {
                // SAFETY: append refreshes buf and cap on growth.
                unsafe { append_meta_key(b, &mut buf, &mut cap, &mut at, m, r) }?;
            }
        }
        // SAFETY: arrays cover n rows and the encoded row occupies start..at.
        unsafe {
            *off_ptr.add(k) = start as u32;
            *len_ptr.add(k) = (at - start) as u32;
            *nulls_ptr.add(k) = nulls;
            let bytes = slice::from_raw_parts(buf.add(start), at - start);
            *b.hash.add(k) = hash1(agg_hash_bytes(bytes) ^ nulls);
        }
    }
    Ok(())
}

/// Upserts a `SiftWideBatch` into a wide `SiftSaltedHT` (`sift_rs_wide_batch_upsert`).
///
/// # Safety
/// `ht`, `wb`, `slots` (`n` entries), and `err` must be valid pointers.
pub unsafe fn sift_rs_wide_batch_upsert(
    ht: *mut CSiftSaltedHT,
    wb: *const CSiftWideBatch,
    n: u16,
    slots: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::common::status(wide_batch_upsert(ht, wb, n, slots), err) }
}
pub(crate) unsafe fn wide_batch_upsert(
    ht: *mut CSiftSaltedHT,
    wb: *const CSiftWideBatch,
    n: u16,
    slots: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    // SAFETY: reserves space in `ht` via Rust `flip5_agg_exec::ht`.
    unsafe { reserve_batch(&mut *ht, u32::from(n)) }?;
    // SAFETY: `wb` is valid.
    let b = unsafe { &*wb };
    for k in 0..usize::from(n) {
        let mut found = false;
        let mut slot = ptr::null_mut();
        // SAFETY: `b.hash`, `b.off`, `b.len`, `b.nulls`, `b.buf` cover `k`.
        unsafe {
            let h = *b.hash.add(k);
            let off = *b.off.add(k) as usize;
            let len = *b.len.add(k);
            let nulls = *b.nulls.add(k);
            ht_probe_insert(
                &mut *ht,
                h,
                InsertKey::Wide(b.buf.add(off).cast(), len, ptr::null(), 0, nulls),
                true,
                &mut found,
                &mut slot,
            )
        }?;
        // SAFETY: `slots` covers `n`.
        unsafe { *slots.add(k) = slot };
    }
    Ok(())
}

/// Composite key upsert with dictionary-code fast cache (`sift_rs_wide_dict_upsert`).
///
/// # Safety
/// All pointers must be valid for their respective counts.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_wide_dict_upsert(
    wb: *mut CSiftWideBatch,
    cx: *mut HostMemCtx,
    ht: *mut CSiftSaltedHT,
    kidx: *const c_int,
    nk: c_int,
    keyvec: *const *mut CSiftVec,
    sel: *const u16,
    n: u16,
    hash: *mut u64,
    slots: *mut *mut CSiftAggSlot64,
    handled_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::common::status(
            wide_dict_upsert(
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
            ),
            err,
        )
    }
}
pub(crate) unsafe fn wide_dict_upsert(
    wb: *mut CSiftWideBatch,
    cx: *mut HostMemCtx,
    ht: *mut CSiftSaltedHT,
    kidx: *const c_int,
    nk: c_int,
    keyvec: *const *mut CSiftVec,
    sel: *const u16,
    n: u16,
    hash: *mut u64,
    slots: *mut *mut CSiftAggSlot64,
    handled_out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: `handled_out` is writable.
    unsafe { *handled_out = false };
    if nk < 2 || (nk as usize) > WIDE_DICT_KEYS {
        return Ok(());
    }
    let nk_usize = nk as usize;
    let mut has_dict = false;
    for i in 0..nk_usize {
        // SAFETY: `kidx[i]` indexes into `keyvec`.
        let t = unsafe { (*(*keyvec.add(*kidx.add(i) as usize))).r#type };
        if t == SVEC_DICT32 {
            has_dict = true;
        } else if t == SVEC_STRVIEW {
            return Ok(());
        }
    }
    if !has_dict {
        return Ok(());
    }
    // SAFETY: reserves space in `ht`.
    unsafe { reserve_batch(&mut *ht, u32::from(n)) }?;
    // SAFETY: `wb` is valid.
    let b = unsafe { &mut *wb };
    if b.dcache.is_null() {
        // SAFETY: allocates zeroed `CSiftWideDictCache` inside `cx`.
        let p = unsafe { allocate(cx, size_of::<CSiftWideDictCache>(), 8, true)? };
        b.dcache = p.cast();
    }
    // SAFETY: `b.dcache` and `ht` are valid.
    let dc = unsafe { &mut *b.dcache };
    // SAFETY: `ht` is valid.
    let htr = unsafe { &*ht };
    let mut reset = dc.epoch == 0
        || dc.ht != ht.cast_const()
        || dc.ht_gen != htr.gen_id
        || dc.ht_cap != u64::from(htr.capacity)
        || dc.ht_lock_at != u64::from(htr.lock_at)
        || dc.nk != nk;
    if !reset {
        for i in 0..nk_usize {
            // SAFETY: `kidx[i]` indexes into `keyvec`.
            let kv = unsafe { &*(*keyvec.add(*kidx.add(i) as usize)) };
            if kv.r#type == SVEC_DICT32 {
                // SAFETY: `kv.dict` is a valid `CSiftKeyDict`.
                let kd = unsafe { &*kv.dict.cast::<CSiftKeyDict>() };
                // SAFETY: `kd.d.off` covers index `kd.d.n`.
                let dbytes = unsafe { *kd.d.off.add(kd.d.n as usize) };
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
            // SAFETY: `kidx[i]` indexes into `keyvec`.
            let kv = unsafe { &*(*keyvec.add(*kidx.add(i) as usize)) };
            if kv.r#type == SVEC_DICT32 {
                // SAFETY: `kv.dict` is a valid `CSiftKeyDict`.
                let kd = unsafe { &*kv.dict.cast::<CSiftKeyDict>() };
                dc.dgen[i] = kd.gen_id;
                dc.dn[i] = kd.d.n;
                // SAFETY: `kd.d.off` covers `kd.d.n`.
                dc.dbytes[i] = unsafe { *kd.d.off.add(kd.d.n as usize) };
            } else {
                dc.dgen[i] = 0;
            }
        }
    }

    for k in 0..usize::from(n) {
        // SAFETY: `sel` covers `n`.
        let r = usize::from(unsafe { *sel.add(k) });
        let mut vals = [0u64; WIDE_DICT_KEYS];
        let mut nulls = 0u64;
        for (i, slot_val) in vals.iter_mut().enumerate().take(nk_usize) {
            // SAFETY: `kidx[i]` indexes into `keyvec`.
            let kv = unsafe { &*(*keyvec.add(*kidx.add(i) as usize)) };
            // SAFETY: `kv` covers row `r`.
            if !unsafe { vec_is_valid(kv, r) } {
                nulls |= 1u64 << i;
            } else if kv.r#type == SVEC_DICT32 {
                // SAFETY: `kv.data` has `u32` codes.
                *slot_val = u64::from(unsafe { *kv.data.cast::<u32>().add(r) });
            } else {
                // SAFETY: `kv` holds integer at `r`.
                *slot_val = unsafe { vec_int_at(kv, r) } as u64;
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
                // SAFETY: `slots` and `hash` cover `k`.
                unsafe {
                    *slots.add(k) = e.slot;
                    *hash.add(k) = e.hash;
                }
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
            // SAFETY: `kidx[i]` indexes into `keyvec`.
            let kv = unsafe { &*(*keyvec.add(*kidx.add(i) as usize)) };
            if kv.r#type == SVEC_DICT32 {
                // SAFETY: appends length-prefixed dict string to `b`.
                unsafe { append_dict32_code(b, &mut at, kv, val_i as usize) }?;
            } else {
                // SAFETY: grows `b.buf` as needed.
                unsafe { batch_room(b, at + 8) }?;
                // SAFETY: `b.buf` has room for 8 bytes.
                unsafe {
                    ptr::copy_nonoverlapping(val_i.to_ne_bytes().as_ptr(), b.buf.add(at), 8);
                }
                at += 8;
            }
        }
        // SAFETY: `b.buf` has `at` valid bytes.
        let gh = hash1(hash_bytes(unsafe { slice::from_raw_parts(b.buf, at) }) ^ nulls);
        let mut found = false;
        let mut slot = ptr::null_mut();
        // SAFETY: upserts wide key into `ht`.
        unsafe {
            ht_probe_insert(
                &mut *ht,
                gh,
                InsertKey::Wide(b.buf.cast(), at as u32, ptr::null(), 0, nulls),
                true,
                &mut found,
                &mut slot,
            )
        }?;
        let target = hit_idx.unwrap_or(home);
        dc.ent[target] = WideDictEnt {
            k: vals,
            nulls,
            hash: gh,
            slot,
            epoch: dc.epoch,
        };
        // SAFETY: `slots` and `hash` cover `k`.
        unsafe {
            *slots.add(k) = slot;
            *hash.add(k) = gh;
        }
    }
    // SAFETY: `handled_out` is writable.
    unsafe { *handled_out = true };
    Ok(())
}

/// Zero-copy string key batch upsert (`sift_rs_str_batch_upsert`).
///
/// # Safety
/// `ht`, `kv`, `sel`, `hash`, `slots`, and `err` must be valid pointers.
pub(crate) unsafe fn str_batch_upsert(
    ht: *mut CSiftSaltedHT,
    kv: *const CSiftVec,
    sel: *const u16,
    n: u16,
    hash: *mut u64,
    slots: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    // SAFETY: `kv` and `ht` are valid.
    let v_ref = unsafe { &*kv };
    let views = v_ref.data.cast::<CSiftStrView>();
    let valid = if v_ref.all_valid {
        ptr::null()
    } else {
        v_ref.valid.cast_const()
    };
    // SAFETY: `ht` is valid.
    let gen0 = unsafe { (*ht).gen_id };
    // SAFETY: pure hash kernel.
    unsafe { sift_aggk_hash_str_batch(hash, views.cast(), valid, sel, n) };
    let nh = null_key_hash();
    let n_usize = usize::from(n);
    // SAFETY: upserts batch keys and updates null hashes on first pass.
    unsafe { upsert_strview_pass(ht, sel, valid, views, hash, slots, n_usize, Some(nh)) }?;
    // Re-resolve slot pointers if the table grew mid-batch.
    // SAFETY: `ht` is valid.
    if unsafe { (*ht).gen_id } != gen0 {
        // SAFETY: re-fetches stable slot pointers after grow.
        return unsafe { upsert_strview_pass(ht, sel, valid, views, hash, slots, n_usize, None) };
    }
    Ok(())
}
