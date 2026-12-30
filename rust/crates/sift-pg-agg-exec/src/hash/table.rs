use crate::abi::vec::CSiftStrView;
use crate::abi::vec::{
    CSiftAggSlot64, CSiftDistSet, CSiftSaltedHT, SIFT_HT_EXT_ALIGN, SIFT_HT_GROUP_WIDTH,
    SIFT_HT_MAX_LOAD_DEN, SIFT_HT_MAX_LOAD_NUM, SIFT_HT_MIN_SLOTS, SIFT_HT_NO_EXT, align_up,
    allocate, sift_host_current_mcxt,
};
use crate::c::sift_host_free;
use crate::common::ht_bytes;
use crate::hash::dist::sift_dist_free;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_host::SiftError;
use sift_ht::hash::{hash_bytes, hash_salt};
#[unsafe(no_mangle)]
pub static sift_ht_use_simd: AtomicBool = AtomicBool::new(true);
#[cfg(target_arch = "x86_64")]
#[unsafe(no_mangle)]
pub static sift_ht_use_avx2: AtomicBool = AtomicBool::new(false);
#[repr(C)]
struct HtChunkHdr {
    next: *mut HtChunkHdr,
    cap: usize,
    used: usize,
}
use crate::abi::inline::WideKeyHdr;
const WIDE_KEY_BYTES_OFF: usize = size_of::<WideKeyHdr>();
pub unsafe extern "C" fn sift_ht_match16_scalar(ctrl: *const u8, b: u8) -> u32 {
    let bytes = unsafe { crate::guard::opt_slice(ctrl, SIFT_HT_GROUP_WIDTH) };
    let mut m = 0u32;
    for (i, &c) in bytes.iter().enumerate() {
        m |= u32::from(c == b) << i;
    }
    m
}
#[inline(always)]
unsafe fn match16_fast(ctrl: *const u8, b: u8) -> u32 {
    unsafe {
        #[cfg(target_arch = "x86_64")]
        if sift_ht_use_simd.load(Ordering::Relaxed) {
            use core::arch::x86_64::{
                __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8,
            };
            return _mm_movemask_epi8(_mm_cmpeq_epi8(
                _mm_loadu_si128(ctrl.cast::<__m128i>()),
                _mm_set1_epi8(b as i8),
            )) as u32;
        }
        sift_ht_match16_scalar(ctrl, b)
    }
}
pub unsafe extern "C" fn sift_ht_match16(ctrl: *const u8, b: u8) -> u32 {
    unsafe { match16_fast(ctrl, b) }
}
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ht_next_occupied_avx2(ht: *const CSiftSaltedHT, mut pos: u32) -> u32 {
    use core::arch::x86_64::{
        __m128i, __m256i, _mm_loadu_si128, _mm_movemask_epi8, _mm256_loadu_si256,
        _mm256_movemask_epi8,
    };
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
        for pos in (pos..cap).step_by(16) {
            let m =
                _mm_movemask_epi8(_mm_loadu_si128(ctrl.add(pos as usize).cast::<__m128i>())) as u32;
            if m != 0 {
                return (pos + m.trailing_zeros()).min(cap);
            }
        }
        cap
    }
}
pub unsafe extern "C" fn sift_hash_bytes(p: *const c_void, len: u32) -> u64 {
    let slice_b = if len == 0 || p.is_null() {
        &[]
    } else {
        unsafe { crate::guard::opt_slice(p.cast::<u8>(), len as usize) }
    };
    hash_bytes(slice_b)
}
pub fn sift_rs_ht_set_simd(use_simd: bool, use_avx2: bool) {
    sift_ht_use_simd.store(use_simd, Ordering::Relaxed);
    #[cfg(target_arch = "x86_64")]
    sift_ht_use_avx2.store(use_avx2, Ordering::Relaxed);
    #[cfg(not(target_arch = "x86_64"))]
    let _ = use_avx2;
}
#[inline]
fn ht_new_gen(ht: &mut CSiftSaltedHT) {
    ht.gen_id = ht.gen_id.wrapping_add(1);
    if ht.gen_id == 0 {
        ht.gen_id = 1;
    }
}
#[inline]
fn ctrl_set(ht: &mut CSiftSaltedHT, i: u32, salt: u8) {
    unsafe {
        *ht.ctrl.add(i as usize) = salt;
        if (i as usize) < SIFT_HT_GROUP_WIDTH {
            *ht.ctrl.add(ht.capacity as usize + i as usize) = salt;
        }
    }
}
fn ht_arena_clear(ht: &mut CSiftSaltedHT) {
    let mut chunk = ht.arena.cast::<HtChunkHdr>();
    unsafe {
        while !chunk.is_null() {
            let next = (*chunk).next;
            sift_host_free(chunk);
            chunk = next;
        }
    }
    ht.arena = ptr::null_mut();
    ht.arena_cap = 0;
    ht.arena_used = 0;
}
fn ht_free_sets(ht: &mut CSiftSaltedHT) {
    if ht.ext_dist_off == SIFT_HT_NO_EXT || ht.ext_slab.is_null() {
        return;
    }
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
fn ht_alloc(ht: &mut CSiftSaltedHT, capacity: u32) -> Result<(), SiftError> {
    let slots_bytes = (capacity as usize) * size_of::<CSiftAggSlot64>();
    let ctrl_bytes = (capacity as usize) + SIFT_HT_GROUP_WIDTH;
    unsafe {
        let slots = allocate(ht.cxt, slots_bytes, 64, false)?.cast::<CSiftAggSlot64>();
        let ctrl = match allocate(ht.cxt, ctrl_bytes, 16, true) {
            Ok(p) => p.cast::<u8>(),
            Err(st) => {
                sift_host_free(slots);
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
fn ht_find_empty(ht: &CSiftSaltedHT, hash: u64) -> u32 {
    let (mut pos, mut step) = ((hash as u32) & ht.mask, SIFT_HT_GROUP_WIDTH as u32);
    loop {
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
    let clamped = min_slots.min(1u32 << 31);
    clamped.max(SIFT_HT_MIN_SLOTS).next_power_of_two()
}
#[cold]
#[inline(never)]
fn ht_err_limit() -> SiftError {
    SiftError::limit(
        "an aggregate has more groups than one group table holds",
        "Group by fewer keys, or run the statement with sift.enable_agg = off.",
    )
}
fn ht_capacity_for(mut cap: u32, n: u64) -> Result<u32, SiftError> {
    while n > (u64::from(cap) * SIFT_HT_MAX_LOAD_NUM) / SIFT_HT_MAX_LOAD_DEN {
        if cap > u32::MAX / 2 {
            return Err(ht_err_limit());
        }
        cap <<= 1;
    }
    Ok(cap)
}
fn ht_grow(ht: &mut CSiftSaltedHT, capacity: u32) -> Result<(), SiftError> {
    let (old_ctrl, old_slots, old_cap) = (ht.ctrl, ht.slots, ht.capacity);
    unsafe {
        ht_alloc(ht, capacity)?;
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
        sift_host_free(old_ctrl);
        sift_host_free(old_slots);
    }
    Ok(())
}
fn ext_resize(ht: &mut CSiftSaltedHT, cap: u32) -> Result<(), SiftError> {
    let bytes = (cap as usize) * (ht.ext_stride as usize);
    unsafe {
        let slab = allocate(ht.cxt, bytes, SIFT_HT_EXT_ALIGN, true)?.cast::<u8>();
        if !ht.ext_slab.is_null() {
            sift_pg_base::guard::copy_opt(
                ht.ext_slab,
                slab,
                (ht.ext_used as usize) * (ht.ext_stride as usize),
            );
            sift_host_free(ht.ext_slab);
        }
        ht.ext_slab = slab;
        ht.ext_cap = cap;
    }
    Ok(())
}
fn ht_ext_new(ht: &mut CSiftSaltedHT) -> Result<u32, SiftError> {
    if ht.ext_used == ht.ext_cap {
        if ht.ext_cap > u32::MAX / 2 {
            return Err(ht_err_limit());
        }
        let next = if ht.ext_cap != 0 {
            ht.ext_cap << 1
        } else {
            SIFT_HT_MIN_SLOTS
        };
        ext_resize(ht, next)?;
    }
    let idx = ht.ext_used;
    unsafe {
        sift_pg_base::guard::opt_slice_mut(
            ht.ext_slab.add((idx as usize) * (ht.ext_stride as usize)),
            ht.ext_stride as usize,
        )
        .fill(0);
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
) -> Result<*mut WideKeyHdr, SiftError> {
    let total = (len as usize) + (tail_len as usize);
    let need = align_up(WIDE_KEY_BYTES_OFF + total, 8);
    let mut chunk = ht.arena.cast::<HtChunkHdr>();
    unsafe {
        if chunk.is_null() || need > (*chunk).cap - (*chunk).used {
            let def_cap = if chunk.is_null() {
                4096usize
            } else {
                ((*chunk).cap * 2).min(64 * 1024)
            };
            let cap = need.max(def_cap);
            let alloc_sz = size_of::<HtChunkHdr>() + cap;
            let new_chunk = allocate(ht.cxt, alloc_sz, 8, false)?.cast::<HtChunkHdr>();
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
            copy_key(key, payload, len as usize);
        }
        if tail_len > 0 && !tail.is_null() {
            copy_key(tail, payload.add(len as usize), tail_len as usize);
        }
        (*chunk).used += need;
        ht.arena_used += need as u64;
        Ok(dst)
    }
}
#[inline(always)]
pub(crate) unsafe fn copy_key(src: *const u8, dst: *mut u8, len: usize) {
    unsafe {
        let pair = |width: usize| {
            sift_pg_base::guard::copy_opt(src, dst, width);
            sift_pg_base::guard::copy_opt(src.add(len - width), dst.add(len - width), width);
        };
        match len {
            0 => (),
            1 => *dst = *src,
            2..=3 => pair(2),
            4..=7 => pair(4),
            8..=15 => pair(8),
            16..=32 => pair(16),
            _ => sift_pg_base::guard::copy_opt(src, dst, len),
        }
    }
}
#[derive(Copy, Clone)]
pub(crate) enum InsertKey {
    Inline([u64; 2]),
    Wide(*const u8, u32, *const u8, u32, u64),
}
#[inline(always)]
unsafe fn eq_pair<T: Copy + PartialEq>(a: *const u8, b: *const u8, len: usize) -> bool {
    let sz = size_of::<T>();
    unsafe {
        (ptr::read_unaligned(a.cast::<T>()) == ptr::read_unaligned(b.cast::<T>()))
            & (ptr::read_unaligned(a.add(len - sz).cast::<T>())
                == ptr::read_unaligned(b.add(len - sz).cast::<T>()))
    }
}
#[inline(always)]
unsafe fn eq32(a: *const u8, b: *const u8) -> bool {
    unsafe {
        let x0 = ptr::read_unaligned(a.cast::<u128>()) ^ ptr::read_unaligned(b.cast::<u128>());
        let x1 = ptr::read_unaligned(a.add(16).cast::<u128>())
            ^ ptr::read_unaligned(b.add(16).cast::<u128>());
        (x0 | x1) == 0
    }
}
#[inline(always)]
unsafe fn key_eq(a: *const u8, b: *const u8, len: usize) -> bool {
    unsafe {
        match len {
            8 => ptr::read_unaligned(a.cast::<u64>()) == ptr::read_unaligned(b.cast::<u64>()),
            16 => ptr::read_unaligned(a.cast::<u128>()) == ptr::read_unaligned(b.cast::<u128>()),
            24 => {
                (ptr::read_unaligned(a.cast::<u128>()) == ptr::read_unaligned(b.cast::<u128>()))
                    & (ptr::read_unaligned(a.add(16).cast::<u64>())
                        == ptr::read_unaligned(b.add(16).cast::<u64>()))
            }
            0 => true,
            1 => *a == *b,
            2..=3 => eq_pair::<u16>(a, b, len),
            4..=7 => eq_pair::<u32>(a, b, len),
            9..=15 => eq_pair::<u64>(a, b, len),
            17..=32 => eq_pair::<u128>(a, b, len),
            33..=64 => eq32(a, b) && eq32(a.add(len - 32), b.add(len - 32)),
            _ => {
                let mut off = 0usize;
                while off + 16 <= len {
                    if ptr::read_unaligned(a.add(off).cast::<u128>())
                        != ptr::read_unaligned(b.add(off).cast::<u128>())
                    {
                        return false;
                    }
                    off += 16;
                }
                ptr::read_unaligned(a.add(len - 16).cast::<u128>())
                    == ptr::read_unaligned(b.add(len - 16).cast::<u128>())
            }
        }
    }
}
#[cold]
#[inline(never)]
fn ht_insert_miss(
    ht: &mut CSiftSaltedHT,
    at: u32,
    hash: u64,
    k: InsertKey,
    grow_on_miss: bool,
    lock_at: u32,
) -> Result<*mut CSiftAggSlot64, SiftError> {
    if lock_at != 0 && ht.count >= lock_at {
        return Ok(ptr::null_mut());
    }
    unsafe {
        let dst_at = if grow_on_miss && ht.count >= ht.grow_at {
            let cap = ht_capacity_for(ht.capacity, u64::from(ht.count) + 1)?;
            ht_grow(ht, cap)?;
            ht_find_empty(ht, hash)
        } else {
            at
        };
        let key = match k {
            InsertKey::Inline(inl) => inl,
            InsertKey::Wide(bytes, len, tail, tail_len, nulls) => [
                ht_arena_put(ht, bytes, len, tail, tail_len)? as usize as u64,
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
            ht_ext_new(ht)?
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
    ht: &mut CSiftSaltedHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    unsafe { ht_probe_insert(ht, hash, InsertKey::Inline(*key), false, found, out) }
}
#[cold]
#[inline(never)]
unsafe fn ht_upsert_lenpfx_slow(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    p: *const c_void,
    len: u32,
    found: &mut bool,
    out: &mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    let len_bytes = len.to_ne_bytes();
    let k = InsertKey::Wide(len_bytes.as_ptr(), 4, p.cast::<u8>(), len, 0);
    unsafe { ht_probe_insert(&mut *ht, hash, k, true, found, out) }
}
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn sse2_first_group_mask(ctrl: *const u8, pos: u32, hash: u64) -> u32 {
    use core::arch::x86_64::{
        __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi64x,
    };
    let s8 = u64::from(hash_salt(hash)).wrapping_mul(0x0101_0101_0101_0101);
    unsafe {
        let cv = _mm_loadu_si128(ctrl.add(pos as usize).cast::<__m128i>());
        _mm_movemask_epi8(_mm_cmpeq_epi8(cv, _mm_set1_epi64x(s8 as i64))) as u32
    }
}
#[inline(always)]
pub(crate) unsafe fn ht_probe_insert_with<const CHECK_GROW: bool, const USE_SIMD: bool>(
    ht: &mut CSiftSaltedHT,
    hash: u64,
    k: InsertKey,
    lazy: bool,
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    unsafe {
        if CHECK_GROW && !lazy && ht.count >= ht.grow_at {
            reserve(ht, 1)?;
        }
        let (salt, mask, ctrl, slots) = (hash_salt(hash), ht.mask, ht.ctrl, ht.slots);
        let (mut pos, mut step) = ((hash as u32) & mask, SIFT_HT_GROUP_WIDTH as u32);
        #[cfg(target_arch = "x86_64")]
        let (salt_vec, zero_vec) = if USE_SIMD {
            use core::arch::x86_64::{_mm_set1_epi8, _mm_setzero_si128};
            (_mm_set1_epi8(salt as i8), _mm_setzero_si128())
        } else {
            use core::arch::x86_64::_mm_setzero_si128;
            (_mm_setzero_si128(), _mm_setzero_si128())
        };
        let at = loop {
            #[cfg(target_arch = "x86_64")]
            let (mut m, e) = if USE_SIMD {
                use core::arch::x86_64::{
                    __m128i, _mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8,
                };
                let cv = _mm_loadu_si128(ctrl.add(pos as usize).cast::<__m128i>());
                (
                    _mm_movemask_epi8(_mm_cmpeq_epi8(cv, salt_vec)) as u32,
                    _mm_movemask_epi8(_mm_cmpeq_epi8(cv, zero_vec)) as u32,
                )
            } else {
                (
                    sift_ht_match16_scalar(ctrl.add(pos as usize), salt),
                    sift_ht_match16_scalar(ctrl.add(pos as usize), 0),
                )
            };
            #[cfg(not(target_arch = "x86_64"))]
            let (mut m, e) = (
                match16_fast(ctrl.add(pos as usize), salt),
                match16_fast(ctrl.add(pos as usize), 0),
            );
            while m != 0 {
                let s = slots.add((pos.wrapping_add(m.trailing_zeros()) & mask) as usize);
                m &= m - 1;
                let hit = (*s).hash64 == hash
                    && match k {
                        InsertKey::Inline(inl) => (*s).key == inl,
                        InsertKey::Wide(bytes, len, tail, tail_len, nulls) => {
                            if (*s).key[1] != nulls {
                                false
                            } else {
                                let wk = crate::abi::pg_leaves::u64_p::<WideKeyHdr>((*s).key[0])
                                    .cast_const();
                                let at = wk.cast::<u8>().add(WIDE_KEY_BYTES_OFF);
                                (*wk).len == len + tail_len
                                    && key_eq(at, bytes, len as usize)
                                    && (tail_len == 0
                                        || key_eq(at.add(len as usize), tail, tail_len as usize))
                            }
                        }
                    };
                if hit {
                    *found = true;
                    *out = s;
                    return Ok(());
                }
            }
            if e != 0 {
                break pos.wrapping_add(e.trailing_zeros()) & mask;
            }
            pos = pos.wrapping_add(step) & mask;
            step += SIFT_HT_GROUP_WIDTH as u32;
        };
        let lock_at = if lazy { ht.lock_at } else { 0 };
        *out = ht_insert_miss(ht, at, hash, k, lazy, lock_at)?;
        *found = false;
        Ok(())
    }
}

#[inline(always)]
pub(crate) unsafe fn ht_probe_insert(
    ht: &mut CSiftSaltedHT,
    hash: u64,
    k: InsertKey,
    lazy: bool,
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    if sift_ht_use_simd.load(Ordering::Relaxed) {
        unsafe { ht_probe_insert_with::<true, true>(ht, hash, k, lazy, found, out) }
    } else {
        unsafe { ht_probe_insert_with::<true, false>(ht, hash, k, lazy, found, out) }
    }
}
pub(crate) unsafe fn init(
    ht: *mut CSiftSaltedHT,
    min_slots: u32,
    wide_key: bool,
    ext_stride: u32,
    ext_dist_off: u32,
) -> Result<(), SiftError> {
    let cap = ht_clamp_cap(min_slots);
    unsafe {
        let cxt = sift_host_current_mcxt();
        sift_pg_base::guard::opt_slice_mut(ht.cast::<u8>(), size_of::<CSiftSaltedHT>()).fill(0);
        let t = &mut *ht;
        (t.gen_id, t.cxt, t.key_is_wide, t.ext_dist_off) = (1, cxt, wide_key, ext_dist_off);
        t.ext_stride = align_up(ext_stride as usize, 16) as u32;
        ht_alloc(t, cap)
    }
}
pub unsafe extern "C" fn sift_ht_destroy(ht: *mut CSiftSaltedHT) {
    if ht.is_null() {
        return;
    }
    unsafe {
        let t = &mut *ht;
        let bytes = ht_bytes(t);
        ht_free_sets(t);
        sift_host_free(t.ctrl);
        sift_host_free(t.slots);
        if !t.ext_slab.is_null() {
            sift_host_free(t.ext_slab);
        }
        ht_arena_clear(t);
        sift_pg_base::guard::opt_slice_mut(ht.cast::<u8>(), size_of::<CSiftSaltedHT>()).fill(0);
        crate::host::sift_mem_release_os(bytes as usize);
    }
}
pub unsafe fn sift_ht_clear(ht: *mut CSiftSaltedHT) {
    unsafe {
        let t = &mut *ht;
        ht_free_sets(t);
        ht_new_gen(t);
        sift_pg_base::guard::opt_slice_mut(t.ctrl, (t.capacity as usize) + SIFT_HT_GROUP_WIDTH)
            .fill(0);
        (t.count, t.ext_used) = (0, 0);
        ht_arena_clear(t);
    }
}
pub(crate) fn shrink_to(t: &mut CSiftSaltedHT, min_slots: u32) -> Result<(), SiftError> {
    let cap = ht_clamp_cap(min_slots);
    unsafe {
        if !t.ext_slab.is_null() {
            sift_host_free(t.ext_slab);
        }
        ht_arena_clear(t);
        (t.ext_slab, t.ext_cap) = (ptr::null_mut(), 0);
        if t.capacity <= cap {
            return Ok(());
        }
        sift_host_free(t.ctrl);
        sift_host_free(t.slots);
        (t.ctrl, t.slots, t.capacity, t.mask) = (ptr::null_mut(), ptr::null_mut(), 0, 0);
        ht_alloc(t, cap)
    }
}
pub(crate) fn reserve(t: &mut CSiftSaltedHT, n: u32) -> Result<(), SiftError> {
    let cap = ht_capacity_for(t.capacity, u64::from(t.count) + u64::from(n))?;
    if cap != t.capacity {
        ht_grow(t, cap)?;
    }
    Ok(())
}
pub(crate) fn reserve_batch(t: &mut CSiftSaltedHT, mut n: u32) -> Result<(), SiftError> {
    if t.lock_at != 0 {
        n = n.min(t.lock_at.saturating_sub(t.count));
    }
    reserve(t, n)
}
#[cfg(target_arch = "x86_64")]
macro_rules! sse2_first_group_hit {
    ($t:expr, $hash:expr, $found:expr, $out:expr, $hit:expr, |$s:ident| $eq:expr) => {{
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
                return $hit;
            }
        }
    }};
}
#[inline]
pub(crate) unsafe fn upsert_inline(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const [u64; 2],
    found: *mut bool,
    out: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    unsafe {
        #[cfg(target_arch = "x86_64")]
        if (*ht).count < (*ht).grow_at && sift_ht_use_simd.load(Ordering::Relaxed) {
            let key_v = *key;
            sse2_first_group_hit!(&*ht, hash, found, out, Ok(()), |s| (*s).key == key_v);
        }
        ht_upsert_inline_slow(&mut *ht, hash, key, found, out)
    }
}
pub(crate) unsafe fn upsert_wide(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    key: *const u8,
    len: u32,
    nulls: u64,
    lazy: bool,
    found: *mut bool,
    out: &mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    let k = InsertKey::Wide(key, len, ptr::null(), 0, nulls);
    unsafe { ht_probe_insert(&mut *ht, hash, k, lazy, found, out) }
}
pub(crate) unsafe fn upsert_lenpfx_lazy(
    ht: *mut CSiftSaltedHT,
    hash: u64,
    p: *const c_void,
    len: u32,
    found: &mut bool,
    out: &mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    unsafe {
        #[cfg(target_arch = "x86_64")]
        if len <= 32 && sift_ht_use_simd.load(Ordering::Relaxed) {
            let pp = p.cast::<u8>();
            sse2_first_group_hit!(&*ht, hash, found, out, Ok(()), |s| {
                if (*s).key[1] != 0 {
                    false
                } else {
                    let wk = crate::abi::pg_leaves::u64_p::<WideKeyHdr>((*s).key[0]).cast_const();
                    let at = wk.cast::<u8>().add(WIDE_KEY_BYTES_OFF);
                    (*wk).len == len + 4
                        && ptr::read_unaligned(at.cast::<u32>()) == len
                        && key_eq(at.add(4), pp, len as usize)
                }
            });
        }
        ht_upsert_lenpfx_slow(ht, hash, p, len, found, out)
    }
}
pub(crate) unsafe fn upsert_str(
    t: &mut CSiftSaltedHT,
    v: &CSiftStrView,
    found: *mut bool,
    out: &mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    unsafe {
        let bytes = v.as_bytes();
        let key = InsertKey::Wide(bytes.as_ptr(), v.len, ptr::null(), 0, 0);
        ht_probe_insert(t, hash_bytes(bytes), key, false, found, out)
    }
}
#[inline(always)]
fn probe_inline_slot(t: &CSiftSaltedHT, hash: u64, key_v: [u64; 2]) -> (*mut CSiftAggSlot64, u32) {
    let (salt, mask, ctrl, slots) = (hash_salt(hash), t.mask, t.ctrl, t.slots);
    let (mut pos, mut step) = ((hash as u32) & mask, SIFT_HT_GROUP_WIDTH as u32);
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
pub unsafe extern "C" fn sift_ht_find(
    ht: *const CSiftSaltedHT,
    hash: u64,
    key: *const [u64; 2],
) -> *mut CSiftAggSlot64 {
    unsafe { probe_inline_slot(&*ht, hash, *key).0 }
}
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) fn prefetch_probe(t: &CSiftSaltedHT, hash: u64) {
    use core::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
    let pos = ((hash as u32) & t.mask) as usize;
    unsafe {
        _mm_prefetch(t.ctrl.add(pos).cast(), _MM_HINT_T0);
        _mm_prefetch(t.slots.add(pos).cast(), _MM_HINT_T0);
    }
}
#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(crate) unsafe fn prefetch_wide_key(t: &CSiftSaltedHT, hash: u64) {
    use core::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
    let pos = ((hash as u32) & t.mask) as usize;
    // SAFETY: `pos <= t.mask < t.capacity`; for an occupied slot in a wide-key table,
    // `key[0]` stores the `*const WideKeyHdr` pointer. `_mm_prefetch` is non-faulting.
    unsafe {
        if (*t.ctrl.add(pos) & 0x80) != 0 {
            let wk = crate::abi::pg_leaves::u64_p::<i8>((*t.slots.add(pos)).key[0]).cast_const();
            _mm_prefetch(wk, _MM_HINT_T0);
        }
    }
}
pub(crate) unsafe fn upsert_batch(
    t: &mut CSiftSaltedHT,
    hashes: *const u64,
    keys: *const [u64; 2],
    n: u32,
    out: *mut *mut CSiftAggSlot64,
) -> Result<(), SiftError> {
    unsafe {
        reserve_batch(t, n)?;
        let (lock_at, n_us) = (t.lock_at, n as usize);
        for i in 0..n_us {
            #[cfg(target_arch = "x86_64")]
            if i + 8 < n_us {
                prefetch_probe(t, *hashes.add(i + 8));
            }
            let (h, key_v) = (*hashes.add(i), *keys.add(i));
            let (hit, at) = probe_inline_slot(t, h, key_v);
            *out.add(i) = if !hit.is_null() {
                hit
            } else {
                ht_insert_miss(t, at, h, InsertKey::Inline(key_v), false, lock_at)?
            };
        }
        Ok(())
    }
}
