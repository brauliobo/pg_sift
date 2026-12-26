//! Live C-ABI exports for `src/agg/ht/ht.h`, replacing `src/agg/ht/ht.c`.
use crate::agg::exec::abi::vec::CSiftStrView;
use crate::agg::exec::abi::vec::{
    CSiftAggSlot64, CSiftDistSet, CSiftSaltedHT, SIFT_HT_EXT_ALIGN, SIFT_HT_GROUP_WIDTH,
    SIFT_HT_MAX_LOAD_DEN, SIFT_HT_MAX_LOAD_NUM, SIFT_HT_MIN_SLOTS, SIFT_HT_NO_EXT, align_up,
    host_alloc_huge, sift_host_current_mcxt, sift_host_mem_release_os, write_err_buf,
};
use crate::agg::exec::hash::dist::sift_dist_free;
use crate::c_host::sift_host_free;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_ht::hash::{hash_bytes, hash_salt};

/// Runtime SIMD toggle exported for inline helpers in `src/agg/ht/ht.h`.
#[unsafe(no_mangle)]
pub static sift_ht_use_simd: AtomicBool = AtomicBool::new(true);

/// Runtime AVX2 toggle exported for inline helpers in `src/agg/ht/ht.h`.
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub static sift_ht_use_avx2: AtomicBool = AtomicBool::new(false);

#[repr(C)]
struct HtChunkHdr {
    next: *mut HtChunkHdr,
    cap: usize,
    used: usize,
}

#[repr(C)]
struct WideKeyHdr {
    len: u32,
}

const WIDE_KEY_BYTES_OFF: usize = size_of::<WideKeyHdr>();

/// Scalar 16-byte control match (`sift_ht_match16_scalar`).
/// # Safety
/// `ctrl` must point to at least 16 readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_match16_scalar(ctrl: *const u8, b: u8) -> u32 {
    // SAFETY: caller guarantees at least 16 readable bytes at `ctrl`.
    let bytes = unsafe { slice::from_raw_parts(ctrl, SIFT_HT_GROUP_WIDTH) };
    let mut m = 0u32;
    for (i, &c) in bytes.iter().enumerate() {
        m |= u32::from(c == b) << i;
    }
    m
}

#[inline(always)]
unsafe fn match16_fast(ctrl: *const u8, b: u8) -> u32 {
    #[cfg(target_arch = "x86_64")]
    if sift_ht_use_simd.load(Ordering::Relaxed) {
        use core::arch::x86_64::{
            __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
        };
        // SAFETY: SSE2 is baseline on x86_64; `ctrl` has >= 16 readable bytes.
        return unsafe {
            _mm_movemask_epi8(_mm_cmpeq_epi8(
                _mm_loadu_si128(ctrl.cast::<__m128i>()),
                _mm_set1_epi8(b as i8),
            )) as u32
        };
    }
    // SAFETY: `ctrl` has >= 16 readable bytes.
    unsafe { sift_ht_match16_scalar(ctrl, b) }
}

/// 16-byte control match respecting `sift_ht_use_simd` (`sift_ht_match16`).
/// # Safety
/// `ctrl` must point to at least 16 readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_match16(ctrl: *const u8, b: u8) -> u32 {
    // SAFETY: `ctrl` has >= 16 readable bytes.
    unsafe { match16_fast(ctrl, b) }
}

/// AVX2 occupied-slot scanner (`sift_ht_next_occupied_avx2`), allowed by `isa-scan.sh` (`_avx2$`).
/// # Safety
/// `ht` must be a valid `CSiftSaltedHT`; caller must only call when AVX2 is active.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_next_occupied_avx2(ht: *const CSiftSaltedHT, mut pos: u32) -> u32 {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm_movemask_epi8, _mm256_loadu_si256,
        _mm256_movemask_epi8,
    };
    // SAFETY: `ht` is valid; `ctrl` has `capacity + 16` readable bytes.
    unsafe {
        let (ctrl, cap) = ((*ht).ctrl, (*ht).capacity);
        let ctrl_end = cap + SIFT_HT_GROUP_WIDTH as u32;
        while pos + 32 <= ctrl_end {
            let m =
                _mm256_movemask_epi8(_mm256_loadu_si256(ctrl.add(pos as usize).cast::<__m256i>()))
                    as u32;
            if m != 0 {
                return (pos + m.trailing_zeros()).min(cap);
            }
            pos += 32;
        }
        while pos < cap {
            let m =
                _mm_movemask_epi8(_mm_loadu_si128(ctrl.add(pos as usize).cast::<__m128i>())) as u32;
            if m != 0 {
                return (pos + m.trailing_zeros()).min(cap);
            }
            pos += 16;
        }
        cap
    }
}

/// Deterministic byte hash matching `sift_aggk_hash_bytes` (`sift_hash_bytes`).
///
/// # Safety
/// `p` must be valid for `len` bytes when `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hash_bytes(p: *const c_void, len: u32) -> u64 {
    let slice_b = if len == 0 || p.is_null() {
        &[]
    } else {
        // SAFETY: `p` is valid for `len` readable bytes.
        unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) }
    };
    hash_bytes(slice_b)
}

/// Updates `sift_ht_use_simd` and `sift_ht_use_avx2` from C `ht_rebind`.
pub extern "C" fn sift_rs_ht_set_simd(use_simd: bool, use_avx2: bool) {
    sift_ht_use_simd.store(use_simd, Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    sift_ht_use_avx2.store(use_avx2, Ordering::Relaxed);
    #[cfg(not(target_arch = "x86_64"))]
    let _ = use_avx2;
}

#[inline]
fn ht_bytes_of(ht: &CSiftSaltedHT) -> u64 {
    u64::from(ht.capacity) * (size_of::<CSiftAggSlot64>() as u64 + 1)
        + u64::from(ht.ext_cap) * u64::from(ht.ext_stride)
        + ht.arena_cap
}

#[inline]
fn ht_new_gen(ht: &mut CSiftSaltedHT) {
    ht.gen_id = ht.gen_id.wrapping_add(1);
    if ht.gen_id == 0 {
        ht.gen_id = 1;
    }
}

#[inline]
unsafe fn ctrl_set(ht: &mut CSiftSaltedHT, i: u32, salt: u8) {
    // SAFETY: `i < ht.capacity` and `ht.ctrl` has `capacity + 16` bytes.
    unsafe {
        *ht.ctrl.add(i as usize) = salt;
        if (i as usize) < SIFT_HT_GROUP_WIDTH {
            *ht.ctrl.add(ht.capacity as usize + i as usize) = salt;
        }
    }
}

unsafe fn ht_arena_clear(ht: &mut CSiftSaltedHT) {
    let mut chunk = ht.arena.cast::<HtChunkHdr>();
    // SAFETY: walks and frees linked chunks allocated in `ht.cxt`.
    unsafe {
        while !chunk.is_null() {
            let next = (*chunk).next;
            sift_host_free(chunk.cast());
            chunk = next;
        }
    }
    ht.arena = ptr::null_mut();
    ht.arena_cap = 0;
    ht.arena_used = 0;
}

unsafe fn ht_free_sets(ht: &mut CSiftSaltedHT) {
    if ht.ext_dist_off == SIFT_HT_NO_EXT || ht.ext_slab.is_null() {
        return;
    }
    // SAFETY: `ext_slab` holds `ext_used` blocks of `ext_stride` bytes with `SiftDistSet*` at `ext_dist_off`.
    unsafe {
        for i in 0..ht.ext_used as usize {
            let set_p = *ht
                .ext_slab
                .add(i * ht.ext_stride as usize + ht.ext_dist_off as usize)
                .cast::<*mut CSiftDistSet>();
            if !set_p.is_null() {
                sift_dist_free(set_p);
            }
        }
    }
}

unsafe fn ht_alloc(
    ht: &mut CSiftSaltedHT,
    capacity: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let slots_bytes = (capacity as usize) * size_of::<CSiftAggSlot64>();
    let ctrl_bytes = (capacity as usize) + SIFT_HT_GROUP_WIDTH;
    // SAFETY: allocates 64B-aligned slots and zeroed ctrl in `ht.cxt`.
    unsafe {
        let slots = host_alloc_huge(ht.cxt, slots_bytes, 64, false, err)?.cast::<CSiftAggSlot64>();
        let ctrl = match host_alloc_huge(ht.cxt, ctrl_bytes, 16, true, err) {
            Ok(p) => p.cast::<u8>(),
            Err(st) => {
                sift_host_free(slots.cast());
                return Err(st);
            }
        };
        ht.capacity = capacity;
        ht.mask = capacity - 1;
        ht.count = 0;
        ht.grow_at = ((u64::from(capacity) * SIFT_HT_MAX_LOAD_NUM) / SIFT_HT_MAX_LOAD_DEN) as u32;
        ht.slots = slots;
        ht.ctrl = ctrl;
    }
    Ok(())
}

#[inline]
unsafe fn ht_find_empty(ht: &CSiftSaltedHT, hash: u64) -> u32 {
    let (mut pos, mut step) = ((hash as u32) & ht.mask, SIFT_HT_GROUP_WIDTH as u32);
    loop {
        // SAFETY: `pos < ht.capacity` and `ht.ctrl` has 16 mirror bytes at the end.
        let e = unsafe { match16_fast(ht.ctrl.add(pos as usize), 0) };
        if e != 0 {
            return pos.wrapping_add(e.trailing_zeros()) & ht.mask;
        }
        pos = pos.wrapping_add(step) & ht.mask;
        step += SIFT_HT_GROUP_WIDTH as u32;
    }
}

#[inline]
fn ht_clamp_cap(min_slots: u32) -> u32 {
    let (mut cap, clamped) = (SIFT_HT_MIN_SLOTS, min_slots.min(1u32 << 31));
    while cap < clamped {
        cap <<= 1;
    }
    cap
}

#[cold]
#[inline(never)]
fn ht_err_limit(err: *mut SiftErrBuf) -> SiftStatus {
    write_err_buf(
        err,
        SiftStatus::ErrLimit,
        "an aggregate has more groups than one group table holds",
        None,
        Some("Group by fewer keys, or run the statement with sift.enable_agg = off."),
    );
    SiftStatus::ErrLimit
}

fn ht_capacity_for(mut cap: u32, n: u64, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> {
    while n > (u64::from(cap) * SIFT_HT_MAX_LOAD_NUM) / SIFT_HT_MAX_LOAD_DEN {
        if cap > u32::MAX / 2 {
            return Err(ht_err_limit(err));
        }
        cap <<= 1;
    }
    Ok(cap)
}

unsafe fn ht_grow(
    ht: &mut CSiftSaltedHT,
    capacity: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let (old_ctrl, old_slots, old_cap) = (ht.ctrl, ht.slots, ht.capacity);
    // SAFETY: allocates new arrays, rehashes occupied slots, and frees old arrays.
    unsafe {
        ht_alloc(ht, capacity, err)?;
        ht_new_gen(ht);
        for i in 0..old_cap as usize {
            if (*old_ctrl.add(i) & 0x80) != 0 {
                let slot = *old_slots.add(i);
                let at = ht_find_empty(ht, slot.hash64);
                *ht.slots.add(at as usize) = slot;
                ctrl_set(ht, at, hash_salt(slot.hash64));
                ht.count += 1;
            }
        }
        sift_host_free(old_ctrl.cast());
        sift_host_free(old_slots.cast());
    }
    Ok(())
}

unsafe fn ext_resize(
    ht: &mut CSiftSaltedHT,
    cap: u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let bytes = (cap as usize) * (ht.ext_stride as usize);
    // SAFETY: allocates 64B-aligned zeroed slab, copies existing entries, frees old slab.
    unsafe {
        let slab = host_alloc_huge(ht.cxt, bytes, SIFT_HT_EXT_ALIGN, true, err)?.cast::<u8>();
        if !ht.ext_slab.is_null() {
            ptr::copy_nonoverlapping(
                ht.ext_slab,
                slab,
                (ht.ext_used as usize) * (ht.ext_stride as usize),
            );
            sift_host_free(ht.ext_slab.cast());
        }
        ht.ext_slab = slab;
        ht.ext_cap = cap;
    }
    Ok(())
}

unsafe fn ht_ext_new(ht: &mut CSiftSaltedHT, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> {
    if ht.ext_used == ht.ext_cap {
        if ht.ext_cap > u32::MAX / 2 {
            return Err(ht_err_limit(err));
        }
        let next = if ht.ext_cap != 0 {
            ht.ext_cap << 1
        } else {
            SIFT_HT_MIN_SLOTS
        };
        // SAFETY: resizes extended state slab.
        unsafe { ext_resize(ht, next, err) }?;
    }
    let idx = ht.ext_used;
    // SAFETY: zeroes the new state block.
    unsafe {
        ptr::write_bytes(
            ht.ext_slab.add((idx as usize) * (ht.ext_stride as usize)),
            0,
            ht.ext_stride as usize,
        );
    }
    ht.ext_used += 1;
    Ok(idx)
}

unsafe fn ht_arena_put(
    ht: &mut CSiftSaltedHT,
    key: *const u8,
    len: u32,
    tail: *const u8,
    tail_len: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut WideKeyHdr, SiftStatus> {
    let total = (len as usize) + (tail_len as usize);
    let need = align_up(WIDE_KEY_BYTES_OFF + total, 8);
    let mut chunk = ht.arena.cast::<HtChunkHdr>();
    // SAFETY: checks whether current chunk has room; allocates new chunk if needed.
    unsafe {
        if chunk.is_null() || need > (*chunk).cap - (*chunk).used {
            let def_cap = if chunk.is_null() {
                4096usize
            } else {
                ((*chunk).cap * 2).min(64 * 1024)
            };
            let cap = need.max(def_cap);
            let alloc_sz = size_of::<HtChunkHdr>() + cap;
            let new_chunk = host_alloc_huge(ht.cxt, alloc_sz, 8, false, err)?.cast::<HtChunkHdr>();
            *new_chunk = HtChunkHdr {
                next: chunk,
                cap,
                used: 0,
            };
            ht.arena = new_chunk.cast();
            ht.arena_cap += alloc_sz as u64;
            chunk = new_chunk;
        }
        let dst_bytes = chunk
            .cast::<u8>()
            .add(size_of::<HtChunkHdr>() + (*chunk).used);
        let dst = dst_bytes.cast::<WideKeyHdr>();
        (*dst).len = total as u32;
        let payload = dst_bytes.add(WIDE_KEY_BYTES_OFF);
        if len > 0 && !key.is_null() {
            ptr::copy_nonoverlapping(key, payload, len as usize);
        }
        if tail_len > 0 && !tail.is_null() {
            ptr::copy_nonoverlapping(tail, payload.add(len as usize), tail_len as usize);
        }
        (*chunk).used += need;
        ht.arena_used += need as u64;
        Ok(dst)
    }
}

#[derive(Copy, Clone)]
enum InsertKey {
    Inline([u64; 2]),
    Wide(*const u8, u32, *const u8, u32, u64),
}

#[inline(always)]
unsafe fn eq_pair<T: Copy + PartialEq>(a: *const u8, b: *const u8, len: usize) -> bool {
    let sz = size_of::<T>();
    // SAFETY: caller guarantees `len >= sz` and `a`, `b` have `len` readable bytes.
    unsafe {
        ptr::read_unaligned(a.cast::<T>()) == ptr::read_unaligned(b.cast::<T>())
            && ptr::read_unaligned(a.add(len - sz).cast::<T>())
                == ptr::read_unaligned(b.add(len - sz).cast::<T>())
    }
}

#[inline(always)]
unsafe fn eq_bytes_le32(a: *const u8, b: *const u8, len: usize) -> bool {
    // SAFETY: caller guarantees `len <= 32` and `a`, `b` each have `len` readable bytes.
    unsafe {
        if len <= 16 {
            if len >= 8 {
                return eq_pair::<u64>(a, b, len);
            }
            if len >= 4 {
                return eq_pair::<u32>(a, b, len);
            }
            if len >= 2 {
                return eq_pair::<u16>(a, b, len);
            }
            return len == 0 || *a == *b;
        }
        eq_pair::<u64>(a, b, len) && eq_pair::<u64>(a.add(8), b.add(8), len - 16)
    }
}

#[cold]
#[inline(never)]
unsafe fn ht_insert_miss(
    ht: &mut CSiftSaltedHT,
    at: u32,
    hash: u64,
    k: InsertKey,
    grow_on_miss: bool,
    lock_at: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut CSiftAggSlot64, SiftStatus> {
    if lock_at != 0 && ht.count >= lock_at {
        return Ok(ptr::null_mut());
    }
    // SAFETY: grows table if needed, allocates key/ext state, and writes the new slot.
    unsafe {
        let dst_at = if grow_on_miss && ht.count >= ht.grow_at {
            let cap = ht_capacity_for(ht.capacity, u64::from(ht.count) + 1, err)?;
            ht_grow(ht, cap, err)?;
            ht_find_empty(ht, hash)
        } else {
            at
        };
        let key = match k {
            InsertKey::Inline(inl) => inl,
            InsertKey::Wide(bytes, len, tail, tail_len, nulls) => [
                ht_arena_put(ht, bytes, len, tail, tail_len, err)? as usize as u64,
                nulls,
            ],
        };
        let ext_idx = if ht.ext_stride == 0 {
            SIFT_HT_NO_EXT
        } else if ht.inline_ext {
            let idx = ht.ext_used;
            ht.ext_used += 1;
            idx
        } else {
            ht_ext_new(ht, err)?
        };
        let s = ht.slots.add(dst_at as usize);
        *s = CSiftAggSlot64 {
            hash64: hash,
            key,
            flags: 0,
            ext_idx,
            agg_raw: [0u8; 32],
        };
        ctrl_set(ht, dst_at, hash_salt(hash));
        ht.count += 1;
        Ok(s)
    }
}

#[cold]
#[inline(never)]
unsafe fn ht_upsert_inline_slow(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller forwards validated C-ABI pointers.
    unsafe {
        ht_upsert_slow(
            &mut *ht,
            hash,
            InsertKey::Inline(*key),
            false,
            found,
            out,
            err,
        )
    }
}

#[cold]
#[inline(never)]
unsafe fn ht_upsert_wide_slow(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const c_void,
    len: u32,
    nulls: u64,
    lazy: bool,
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let k = InsertKey::Wide(key.cast::<u8>(), len, ptr::null(), 0, nulls);
    // SAFETY: caller forwards validated C-ABI pointers.
    unsafe { ht_upsert_slow(&mut *ht, hash, k, lazy, found, out, err) }
}

#[cold]
#[inline(never)]
unsafe fn ht_upsert_lenpfx_slow(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    p: *const c_void,
    len: u32,
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let len_bytes = len.to_ne_bytes();
    let k = InsertKey::Wide(len_bytes.as_ptr(), 4, p.cast::<u8>(), len, 0);
    // SAFETY: caller forwards validated C-ABI pointers.
    unsafe { ht_upsert_slow(&mut *ht, hash, k, true, found, out, err) }
}

/// First-group SSE2 match mask on `x86_64` using 64-bit broadcast multiply.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn sse2_first_group_mask(ctrl: *const u8, pos: u32, hash: u64) -> u32 {
    use core::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi64x,
    };
    let s8 = u64::from(hash_salt(hash)).wrapping_mul(0x0101_0101_0101_0101);
    // SAFETY: SSE2 is baseline on x86_64; `ctrl` has `capacity + 16` bytes.
    unsafe {
        let cv = _mm_loadu_si128(ctrl.add(pos as usize).cast::<__m128i>());
        _mm_movemask_epi8(_mm_cmpeq_epi8(cv, _mm_set1_epi64x(s8 as i64))) as u32
    }
}

#[cold]
#[inline(never)]
unsafe fn ht_upsert_slow(
    ht: &mut CSiftSaltedHT,
    hash: u64,
    k: InsertKey,
    lazy: bool,
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: handles eager grow, long keys (> 32B), and scalar/non-x86_64 probing.
    unsafe {
        if !lazy && ht.count >= ht.grow_at {
            let cap = match ht_capacity_for(ht.capacity, u64::from(ht.count) + 1, err) {
                Ok(c) => c,
                Err(st) => return st,
            };
            if let Err(st) = ht_grow(ht, cap, err) {
                return st;
            }
        }
        let (salt, mask, ctrl, slots) = (hash_salt(hash), ht.mask, ht.ctrl, ht.slots);
        let (mut pos, mut step) = ((hash as u32) & mask, SIFT_HT_GROUP_WIDTH as u32);
        let at = loop {
            let mut m = match16_fast(ctrl.add(pos as usize), salt);
            while m != 0 {
                let s = slots.add((pos.wrapping_add(m.trailing_zeros()) & mask) as usize);
                m &= m - 1;
                let hit = (*s).hash64 == hash
                    && match k {
                        InsertKey::Inline(inl) => (*s).key == inl,
                        InsertKey::Wide(bytes, len, tail, tail_len, nulls) => {
                            let wk = (*s).key[0] as usize as *const WideKeyHdr;
                            let at = wk.cast::<u8>().add(WIDE_KEY_BYTES_OFF);
                            (*s).key[1] == nulls
                                && (*wk).len == len + tail_len
                                && (len == 0
                                    || slice::from_raw_parts(at, len as usize)
                                        == slice::from_raw_parts(bytes, len as usize))
                                && (tail_len == 0
                                    || slice::from_raw_parts(
                                        at.add(len as usize),
                                        tail_len as usize,
                                    ) == slice::from_raw_parts(tail, tail_len as usize))
                        }
                    };
                if hit {
                    *found = true;
                    *out = s;
                    return SiftStatus::Ok;
                }
            }
            let e = match16_fast(ctrl.add(pos as usize), 0);
            if e != 0 {
                break pos.wrapping_add(e.trailing_zeros()) & mask;
            }
            pos = pos.wrapping_add(step) & mask;
            step += SIFT_HT_GROUP_WIDTH as u32;
        };
        let lock_at = if lazy { ht.lock_at } else { 0 };
        match ht_insert_miss(ht, at, hash, k, lazy, lock_at, err) {
            Ok(slot) => {
                *found = false;
                *out = slot;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}

/// Initializes a `SiftSaltedHT` (`sift_ht_init_ex`).
/// # Safety
/// `ht`, `err` valid.
pub unsafe extern "C" fn sift_rs_ht_init_ex(
    ht: *mut CSiftSaltedHT,
    min_slots: u32,
    wide_key: bool,
    ext_stride: u32,
    ext_dist_off: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cap = ht_clamp_cap(min_slots);
    // SAFETY: queries `CurrentMemoryContext`, zeroes and initializes `ht`.
    unsafe {
        let cxt = sift_host_current_mcxt();
        ptr::write_bytes(ht, 0, 1);
        let t = &mut *ht;
        (t.gen_id, t.cxt, t.key_is_wide, t.ext_dist_off) = (1, cxt, wide_key, ext_dist_off);
        t.ext_stride = align_up(ext_stride as usize, 16) as u32;
        ht_alloc(t, cap, err).err().unwrap_or(SiftStatus::Ok)
    }
}

/// Destroys a `SiftSaltedHT` (`sift_ht_destroy`).
/// # Safety
/// `ht` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_destroy(ht: *mut CSiftSaltedHT) {
    if ht.is_null() {
        return;
    }
    // SAFETY: `ht` is valid; frees distinct sets, slots, ctrl, ext_slab, and arena.
    unsafe {
        let t = &mut *ht;
        let bytes = ht_bytes_of(t);
        ht_free_sets(t);
        sift_host_free(t.ctrl.cast());
        sift_host_free(t.slots.cast());
        if !t.ext_slab.is_null() {
            sift_host_free(t.ext_slab.cast());
        }
        ht_arena_clear(t);
        ptr::write_bytes(ht, 0, 1);
        sift_host_mem_release_os(bytes);
    }
}

/// Clears all groups in a `SiftSaltedHT` (`sift_ht_clear`).
/// # Safety
/// `ht` valid.
pub(crate) unsafe extern "C" fn sift_ht_clear(ht: *mut CSiftSaltedHT) {
    // SAFETY: `ht` is valid; frees distinct sets and clears ctrl bytes and arena.
    unsafe {
        let t = &mut *ht;
        ht_free_sets(t);
        ht_new_gen(t);
        ptr::write_bytes(t.ctrl, 0, (t.capacity as usize) + SIFT_HT_GROUP_WIDTH);
        (t.count, t.ext_used) = (0, 0);
        ht_arena_clear(t);
    }
}

/// Shrinks a cleared `SiftSaltedHT` down to `min_slots`.
/// # Safety
/// `ht`, `err` valid; `count == 0`.
pub unsafe extern "C" fn sift_rs_ht_shrink_to(
    ht: *mut CSiftSaltedHT,
    min_slots: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cap = ht_clamp_cap(min_slots);
    // SAFETY: `ht` is valid; frees ext slab, arena, and shrinks ctrl/slots if oversized.
    unsafe {
        let t = &mut *ht;
        if !t.ext_slab.is_null() {
            sift_host_free(t.ext_slab.cast());
        }
        ht_arena_clear(t);
        (t.ext_slab, t.ext_cap) = (ptr::null_mut(), 0);
        if t.capacity <= cap {
            return SiftStatus::Ok;
        }
        sift_host_free(t.ctrl.cast());
        sift_host_free(t.slots.cast());
        ht_alloc(t, cap, err).err().unwrap_or(SiftStatus::Ok)
    }
}

/// Reserves room for `n` more groups.
/// # Safety
/// `ht`, `err` valid.
pub unsafe extern "C" fn sift_rs_ht_reserve(
    ht: *mut CSiftSaltedHT,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ht` is valid; grows table if required capacity exceeds current capacity.
    unsafe {
        let t = &mut *ht;
        match ht_capacity_for(t.capacity, u64::from(t.count) + u64::from(n), err) {
            Ok(cap) if cap != t.capacity => ht_grow(t, cap, err).err().unwrap_or(SiftStatus::Ok),
            Ok(_) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}

/// Reserves room for a batch of up to `n` groups respecting `lock_at`.
/// # Safety
/// `ht`, `err` valid.
pub unsafe extern "C" fn sift_rs_ht_reserve_batch(
    ht: *mut CSiftSaltedHT,
    mut n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ht` is valid; delegates to `sift_rs_ht_reserve`.
    unsafe {
        let t = &*ht;
        if t.lock_at != 0 {
            n = n.min(t.lock_at.saturating_sub(t.count));
        }
        sift_rs_ht_reserve(ht, n, err)
    }
}

/// First-group SSE2 hit probe on `x86_64`; returns `SiftStatus::Ok` on hit.
#[cfg(target_arch = "x86_64")]
macro_rules! sse2_first_group_hit {
    ($t:expr, $hash:expr, $found:expr, $out:expr, |$s:ident| $eq:expr) => {{
        let mask = $t.mask;
        let pos = ($hash as u32) & mask;
        let mut m = sse2_first_group_mask($t.ctrl, pos, $hash);
        while m != 0 {
            let $s = $t
                .slots
                .add((pos.wrapping_add(m.trailing_zeros()) & mask) as usize);
            m &= m - 1;
            if (*$s).hash64 == $hash && $eq {
                *$found = true;
                *$out = $s;
                return SiftStatus::Ok;
            }
        }
    }};
}

/// Upserts an inline 16-byte key.
/// # Safety
/// pointers valid.
pub unsafe extern "C" fn sift_rs_ht_upsert(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ht`, `key`, `found`, `out`, and `err` are valid caller pointers.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        if (*ht).count < (*ht).grow_at && sift_ht_use_simd.load(Ordering::Relaxed) {
            let key_v = *key;
            sse2_first_group_hit!(&*ht, hash, found, out, |s| (*s).key == key_v);
        }
        ht_upsert_inline_slow(ht, hash, key, found, out, err)
    }
}

/// Upserts a wide key (eager or lazy-grow).
/// # Safety
/// pointers valid.
pub unsafe extern "C" fn sift_rs_ht_upsert_wide(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const c_void,
    len: u32,
    nulls: u64,
    lazy: bool,
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ht`, `key`, `found`, `out`, and `err` are valid caller pointers.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        if len <= 32
            && (lazy || (*ht).count < (*ht).grow_at)
            && sift_ht_use_simd.load(Ordering::Relaxed)
        {
            let kp = key.cast::<u8>();
            sse2_first_group_hit!(&*ht, hash, found, out, |s| {
                if (*s).key[1] != nulls {
                    false
                } else {
                    let wk = (*s).key[0] as usize as *const WideKeyHdr;
                    (*wk).len == len
                        && eq_bytes_le32(wk.cast::<u8>().add(WIDE_KEY_BYTES_OFF), kp, len as usize)
                }
            });
        }
        ht_upsert_wide_slow(ht, hash, key, len, nulls, lazy, found, out, err)
    }
}

/// Upserts a length-prefixed string key lazily.
/// # Safety
/// pointers valid.
pub unsafe extern "C" fn sift_rs_ht_upsert_lenpfx_lazy(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    p: *const c_void,
    len: u32,
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ht`, `p`, `found`, `out`, and `err` are valid caller pointers.
    unsafe {
        #[cfg(target_arch = "x86_64")]
        if len <= 32 && sift_ht_use_simd.load(Ordering::Relaxed) {
            let pp = p.cast::<u8>();
            sse2_first_group_hit!(&*ht, hash, found, out, |s| {
                if (*s).key[1] != 0 {
                    false
                } else {
                    let wk = (*s).key[0] as usize as *const WideKeyHdr;
                    let at = wk.cast::<u8>().add(WIDE_KEY_BYTES_OFF);
                    (*wk).len == len + 4
                        && ptr::read_unaligned(at.cast::<u32>()) == len
                        && eq_bytes_le32(at.add(4), pp, len as usize)
                }
            });
        }
        ht_upsert_lenpfx_slow(ht, hash, p, len, found, out, err)
    }
}

/// Upserts a `SiftStrView` into a text-keyed `SiftSaltedHT`.
/// # Safety
/// pointers valid.
pub unsafe extern "C" fn sift_rs_ht_upsert_str(
    ht: *mut CSiftSaltedHT,
    v: *const CSiftStrView,
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `v` is valid; delegates to eager wide upsert.
    unsafe {
        let b = (*v).as_bytes();
        sift_rs_ht_upsert_wide(
            ht,
            hash_bytes(b),
            b.as_ptr().cast(),
            b.len() as u32,
            0,
            false,
            found,
            out,
            err,
        )
    }
}

#[inline(always)]
unsafe fn probe_inline_slot(
    t: &CSiftSaltedHT,
    hash: u64,
    key_v: [u64; 2],
) -> (*mut CSiftAggSlot64, u32) {
    let (salt, mask, ctrl, slots) = (hash_salt(hash), t.mask, t.ctrl, t.slots);
    let (mut pos, mut step) = ((hash as u32) & mask, SIFT_HT_GROUP_WIDTH as u32);
    // SAFETY: `pos < t.capacity`, 16 mirror bytes present; matched slots are occupied.
    unsafe {
        loop {
            let mut m = match16_fast(ctrl.add(pos as usize), salt);
            while m != 0 {
                let s = slots.add((pos.wrapping_add(m.trailing_zeros()) & mask) as usize);
                m &= m - 1;
                if (*s).hash64 == hash && (*s).key == key_v {
                    return (s, 0);
                }
            }
            let e = match16_fast(ctrl.add(pos as usize), 0);
            if e != 0 {
                return (ptr::null_mut(), pos.wrapping_add(e.trailing_zeros()) & mask);
            }
            pos = pos.wrapping_add(step) & mask;
            step += SIFT_HT_GROUP_WIDTH as u32;
        }
    }
}

/// Looks up an inline key without mutating `ht` (`sift_ht_find`).
/// # Safety
/// pointers valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_find(
    ht: *const CSiftSaltedHT,
    hash: u64,
    key: *const [u64; 2],
) -> *mut CSiftAggSlot64 {
    // SAFETY: `ht` and `key` are valid.
    unsafe { probe_inline_slot(&*ht, hash, *key).0 }
}

/// Upserts a batch of `n` inline keys.
/// # Safety
/// all pointers valid for `n` elements.
pub unsafe extern "C" fn sift_rs_ht_upsert_batch(
    ht: *mut CSiftSaltedHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    out: *mut *mut CSiftAggSlot64,
    created: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ht`, `hashes`, `keys`, `out`, `created`, and `err` are valid pointers.
    unsafe {
        let t = &mut *ht;
        let before = t.count;
        let st = sift_rs_ht_reserve_batch(ht, n, err);
        if !st.is_ok() {
            return st;
        }
        let (lock_at, n_us) = (t.lock_at, n as usize);
        for i in 0..n_us {
            #[cfg(target_arch = "x86_64")]
            if i + 8 < n_us {
                let ph = ((*hashes.add(i + 8) as u32) & t.mask) as usize;
                core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(
                    t.ctrl.add(ph).cast(),
                );
                core::arch::x86_64::_mm_prefetch::<{ core::arch::x86_64::_MM_HINT_T0 }>(
                    t.slots.add(ph).cast(),
                );
            }
            let (h, key_v) = (*hashes.add(i), *keys.add(i));
            let (hit, at) = probe_inline_slot(t, h, key_v);
            *out.add(i) = if !hit.is_null() {
                hit
            } else {
                match ht_insert_miss(t, at, h, InsertKey::Inline(key_v), false, lock_at, err) {
                    Ok(s) => s,
                    Err(e) => return e,
                }
            };
        }
        *created = t.count - before;
        SiftStatus::Ok
    }
}
