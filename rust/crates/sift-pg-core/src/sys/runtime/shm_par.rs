//! C-ABI FFI exports for portable parallel runtime primitives (`sift-shm`):
//! - Top-K binary heap, multi-heap merge, and monotonic `SiftAtomicBound`
//!   (replacing `src/core/par/topk.c`).
//! - Software write-combining 64-partition radix output streams
//!   (replacing `src/core/par/radix.c`).
//! - Lock-free `SiftErrLatch` and `SiftErr` formatting (from `src/core/par/arena.c`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use sift_abi::SIFT_SIMD_SCALAR;
use sift_shm::morsel::atomic_raise_u64;

const ARENA_ALIGN: usize = 64;
const RADIX_PARTS: usize = 64;
const RADIX_LINE: usize = 64;
const RADIX_BLOCK_FIRST: u32 = 4096;
const RADIX_BLOCK_MAX: u32 = 65536;

const LATCH_IDLE: u32 = 0;
const LATCH_WRITING: u32 = 1;
const LATCH_SET: u32 = 2;

// ============================================================================
// 1. Arena & Error Latch (`src/core/par/portable.h`)
// ============================================================================

/// C-ABI mirror of `SiftArena` in `src/core/par/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CShmArena {
    pub base: *mut u8,
    pub cap: usize,
    pub used: usize,
    pub high_water: usize,
}

#[inline]
unsafe fn arena_init_raw(a: &mut CShmArena, slab: *mut u8, cap: usize) {
    // SAFETY: caller passes a valid writable `CShmArena` pointer.
    {
        a.base = slab;
        a.cap = cap;
        a.used = 0;
        a.high_water = 0;
    }
}

#[inline]
pub(crate) unsafe fn arena_alloc_raw(a: *mut CShmArena, n: usize, align: usize) -> *mut u8 {
    // SAFETY: caller passes a valid writable `CShmArena` pointer.
    let arena = unsafe { &mut *a };
    let pad = (arena.base as usize)
        .wrapping_add(arena.used)
        .wrapping_neg()
        & (align - 1);
    let need = match pad.checked_add(n) {
        Some(v) if v <= arena.cap.saturating_sub(arena.used) => v,
        _ => return ptr::null_mut(),
    };
    let off = arena.used + pad;
    arena.used += need;
    arena.high_water = arena.high_water.max(arena.used);
    // SAFETY: `off + n <= arena.cap` within the caller-owned arena slab.
    unsafe { arena.base.add(off) }
}

#[inline]
pub(crate) unsafe fn arena_alloc0_raw(a: *mut CShmArena, n: usize, align: usize) -> *mut u8 {
    // SAFETY: forwarded to `arena_alloc_raw`.
    let p = unsafe { arena_alloc_raw(a, n, align) };
    if !p.is_null() && n > 0 {
        // SAFETY: `p` points to `n` newly reserved writable bytes in the arena.
        unsafe { ptr::write_bytes(p, 0, n) };
    }
    p
}

/// C-ABI mirror of `SiftErr` in `src/core/par/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CShmErr {
    pub code: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub hint: *const c_char,
    pub msg: [u8; 96],
}

/// C-ABI mirror of `SiftErrLatch` in `src/core/par/portable.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CShmErrLatch {
    pub state: AtomicU32,
    pub first: CShmErr,
}

/// # Safety
/// `latch` must point to a valid writable `SiftErrLatch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errlatch_init(latch: *mut CShmErrLatch) {
    if latch.is_null() {
        return;
    }
    // SAFETY: caller guarantees `latch` is valid and properly aligned.
    unsafe { (*latch).state.store(LATCH_IDLE, Ordering::Relaxed) };
}

/// # Safety
/// `latch` and `err` must point to valid `SiftErrLatch` and `SiftErr`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errlatch_post(latch: *mut CShmErrLatch, err: *const CShmErr) -> bool {
    if latch.is_null() || err.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `latch` and `err` are valid.
    unsafe {
        if (*latch)
            .state
            .compare_exchange(
                LATCH_IDLE,
                LATCH_WRITING,
                Ordering::Relaxed,
                Ordering::Relaxed,
            )
            .is_err()
        {
            return false;
        }
        (*latch).first = *err;
        (*latch).state.store(LATCH_SET, Ordering::Release);
        true
    }
}

/// # Safety
/// `latch` must point to a valid `SiftErrLatch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errlatch_peek(latch: *const CShmErrLatch) -> bool {
    if latch.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `latch` is valid.
    unsafe { (*latch).state.load(Ordering::Relaxed) != LATCH_IDLE }
}

/// # Safety
/// `latch` and `err` must point to valid `SiftErrLatch` and writable `SiftErr`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_errlatch_get(latch: *const CShmErrLatch, err: *mut CShmErr) -> bool {
    if latch.is_null() || err.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `latch` and `err` are valid; `Acquire` pairs with `Release` in `post`.
    unsafe {
        if (*latch).state.load(Ordering::Acquire) != LATCH_SET {
            return false;
        }
        *err = (*latch).first;
        true
    }
}

/// # Safety
/// `err` must point to a valid writable `SiftErr`; `msg` must be a valid NUL-terminated C string or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_err_fill(
    err: *mut CShmErr,
    code: u32,
    arg0: u32,
    arg1: u32,
    msg: *const c_char,
) {
    if err.is_null() {
        return;
    }
    // SAFETY: caller guarantees `err` is valid and `msg` is either null or NUL-terminated.
    unsafe {
        ptr::write_bytes(err, 0, 1);
        (*err).code = code;
        (*err).arg0 = arg0;
        (*err).arg1 = arg1;
        if !msg.is_null() {
            let cap = (*err).msg.len() - 1;
            let mut n = 0usize;
            while n < cap {
                let b = *msg.cast::<u8>().add(n);
                if b == 0 {
                    break;
                }
                (*err).msg[n] = b;
                n += 1;
            }
            (*err).msg[n] = 0;
        }
    }
}

// ============================================================================
// 2. Parallel Top-K Heap & Atomic Bound (`src/core/par/portable.h`)
// ============================================================================

pub type TopKBetterFn = unsafe extern "C" fn(*const c_void, *const c_void, *const c_void) -> bool;
pub type TopKStoreFn = unsafe extern "C" fn(*mut c_void, *const c_void, *mut CParTopK) -> bool;

/// C-ABI mirror of `SiftParTopK` in `src/core/par/portable.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CParTopK {
    pub slot: *mut u8,
    pub elem_size: usize,
    pub k: u32,
    pub n: u32,
    pub str_arena: CShmArena,
    pub better: Option<TopKBetterFn>,
    pub store: Option<TopKStoreFn>,
    pub ctx: *const c_void,
}

/// C-ABI mirror of `SiftAtomicBound` in `src/core/par/portable.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CAtomicBound {
    pub key: AtomicU64,
}

#[inline]
unsafe fn topk_elem(tk: &CParTopK, i: u32) -> *mut u8 {
    // SAFETY: caller ensures `i < tk.k` and `tk.slot` holds `k * elem_size` bytes.
    unsafe { tk.slot.add((i as usize) * tk.elem_size) }
}

unsafe fn topk_swap(tk: *const CParTopK, i: u32, j: u32) {
    // SAFETY: `i != j`, both in bounds within `tk.slot`, non-overlapping `elem_size` regions.
    unsafe {
        let a = topk_elem(&*(tk), i);
        let b = topk_elem(&*(tk), j);
        let sz = (*tk).elem_size;
        ptr::swap_nonoverlapping(a, b, sz);
    }
}

unsafe fn topk_sift_up(tk: *const CParTopK, mut i: u32) {
    // SAFETY: `tk.better` is a non-null comparator set by `sift_par_topk_init`.
    let Some(better) = (unsafe { (*tk).better }) else {
        return;
    };
    // SAFETY: parent and child indices remain in `0..tk.n`.
    unsafe {
        let ctx = (*tk).ctx;
        while i > 0 {
            let parent = (i - 1) / 2;
            if !better(
                topk_elem(&*(tk), parent).cast(),
                topk_elem(&*(tk), i).cast(),
                ctx,
            ) {
                break;
            }
            topk_swap(tk, i, parent);
            i = parent;
        }
    }
}

unsafe fn topk_sift_down(tk: *const CParTopK, mut i: u32) {
    // SAFETY: `tk.better` is a non-null comparator set by `sift_par_topk_init`.
    let Some(better) = (unsafe { (*tk).better }) else {
        return;
    };
    // SAFETY: indices remain in `0..tk.n`.
    unsafe {
        let n = (*tk).n;
        let ctx = (*tk).ctx;
        loop {
            let mut worst = i;
            let left = 2 * i + 1;
            let right = left + 1;
            if left < n
                && better(
                    topk_elem(&*(tk), worst).cast(),
                    topk_elem(&*(tk), left).cast(),
                    ctx,
                )
            {
                worst = left;
            }
            if right < n
                && better(
                    topk_elem(&*(tk), worst).cast(),
                    topk_elem(&*(tk), right).cast(),
                    ctx,
                )
            {
                worst = right;
            }
            if worst == i {
                return;
            }
            topk_swap(tk, i, worst);
            i = worst;
        }
    }
}

unsafe fn topk_store_into(tk: *mut CParTopK, i: u32, cand: *const c_void) -> bool {
    // SAFETY: `i < tk.k` and `cand` points to a readable candidate element.
    unsafe {
        if let Some(store_fn) = (*tk).store {
            return store_fn(topk_elem(&*(tk), i).cast(), cand, tk);
        }
        ptr::copy_nonoverlapping(cand.cast::<u8>(), topk_elem(&*(tk), i), (*tk).elem_size);
        true
    }
}

/// # Safety
/// `tk` and `a` must be valid writable pointers; `better` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_topk_init(
    tk: *mut CParTopK,
    a: *mut CShmArena,
    k: u32,
    elem_size: usize,
    str_bytes: usize,
    better: Option<TopKBetterFn>,
    store: Option<TopKStoreFn>,
    ctx: *const c_void,
) -> bool {
    if tk.is_null() || a.is_null() {
        return false;
    }
    let Some(total_bytes) = elem_size.checked_mul(k as usize) else {
        return false;
    };
    // SAFETY: `tk` and `a` are valid pointers per contract.
    unsafe {
        *tk = CParTopK {
            slot: ptr::null_mut(),
            elem_size,
            k,
            n: 0,
            str_arena: CShmArena {
                base: ptr::null_mut(),
                cap: 0,
                used: 0,
                high_water: 0,
            },
            better,
            store,
            ctx,
        };
        let slot = arena_alloc0_raw(a, total_bytes, ARENA_ALIGN);
        let str_ptr = if str_bytes > 0 {
            arena_alloc_raw(a, str_bytes, ARENA_ALIGN)
        } else {
            ptr::null_mut()
        };
        (*tk).slot = slot;
        if slot.is_null() || (str_bytes > 0 && str_ptr.is_null()) {
            return false;
        }
        if str_bytes > 0 {
            arena_init_raw(&mut (*tk).str_arena, str_ptr, str_bytes);
        }
        true
    }
}

/// # Safety
/// `tk` must be initialized by `sift_par_topk_init`; `cand` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_topk_offer(tk: *mut CParTopK, cand: *const c_void) -> bool {
    if tk.is_null() || cand.is_null() {
        return false;
    }
    // SAFETY: `tk` is valid and initialized.
    unsafe {
        if (*tk).n < (*tk).k {
            let idx = (*tk).n;
            if !topk_store_into(tk, idx, cand) {
                return false;
            }
            (*tk).n = idx + 1;
            topk_sift_up(tk, idx);
            return true;
        }
        let Some(better) = (*tk).better else {
            return true;
        };
        if (*tk).k == 0 || !better(cand, (*tk).slot.cast(), (*tk).ctx) {
            return true;
        }
        if !topk_store_into(tk, 0, cand) {
            return false;
        }
        topk_sift_down(tk, 0);
        true
    }
}

/// # Safety
/// `heap` must point to `nw >= 1` valid `CParTopK` pointers; `out`, `sorted`, `n_out` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_par_topk_merge(
    heap: *const *mut CParTopK,
    nw: c_int,
    out: *mut CShmArena,
    sorted: *mut *const *const c_void,
    n_out: *mut u32,
) -> bool {
    if heap.is_null() || nw <= 0 || out.is_null() || sorted.is_null() || n_out.is_null() {
        return false;
    }
    let nw_usize = nw as usize;
    // SAFETY: caller guarantees `heap` has `nw` valid non-null `CParTopK` pointers.
    unsafe {
        let heaps = slice::from_raw_parts(heap, nw_usize);
        let first = heaps[0];
        if first.is_null() {
            return false;
        }
        let Some(better) = (*first).better else {
            return false;
        };
        let ctx = (*first).ctx;
        let mut total = 0usize;
        for &h in heaps {
            total = match total.checked_add((*h).n as usize) {
                Some(v) => v,
                None => return false,
            };
        }
        let alloc_elems = total.max(1);
        let ptr_sz = core::mem::size_of::<*const c_void>();
        let Some(alloc_bytes) = alloc_elems.checked_mul(2 * ptr_sz) else {
            return false;
        };
        let raw = arena_alloc_raw(out, alloc_bytes, ptr_sz);
        if raw.is_null() {
            return false;
        }
        let v = raw.cast::<*const c_void>();
        let tmp = v.add(alloc_elems);
        let mut fill = 0usize;
        for &h in heaps {
            for i in 0..(*h).n {
                *v.add(fill) = topk_elem(&*(h), i).cast();
                fill += 1;
            }
        }
        let mut width = 1usize;
        while width < total {
            let mut lo = 0usize;
            while lo < total {
                let mid = (lo + width).min(total);
                let hi = (lo + 2 * width).min(total);
                let mut i = lo;
                let mut j = mid;
                let mut o = lo;
                while i < mid && j < hi {
                    let vj = *v.add(j);
                    let vi = *v.add(i);
                    if better(vj, vi, ctx) {
                        *tmp.add(o) = vj;
                        j += 1;
                    } else {
                        *tmp.add(o) = vi;
                        i += 1;
                    }
                    o += 1;
                }
                while i < mid {
                    *tmp.add(o) = *v.add(i);
                    i += 1;
                    o += 1;
                }
                while j < hi {
                    *tmp.add(o) = *v.add(j);
                    j += 1;
                    o += 1;
                }
                lo += 2 * width;
            }
            ptr::copy_nonoverlapping(tmp, v, total);
            width = width.saturating_mul(2);
        }
        *sorted = v;
        *n_out = total.min((*first).k as usize) as u32;
        true
    }
}

/// # Safety
/// `b` must point to a valid `SiftAtomicBound`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_init(b: *mut CAtomicBound, key: u64) {
    if !b.is_null() {
        // SAFETY: caller guarantees `b` is valid and aligned.
        unsafe { (*b).key.store(key, Ordering::Relaxed) };
    }
}

/// # Safety
/// `b` must point to a valid `SiftAtomicBound`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_load(b: *const CAtomicBound) -> u64 {
    if b.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `b` is valid and aligned.
    unsafe { (*b).key.load(Ordering::Relaxed) }
}

/// # Safety
/// `b` must point to a valid `SiftAtomicBound`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_bound_raise(b: *mut CAtomicBound, key: u64) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller guarantees `b` is valid and aligned.
    let atom = unsafe { &(*b).key };
    let _ = atomic_raise_u64(atom, key);
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_bound_key_i64(v: i64, desc: bool) -> u64 {
    let up = (v as u64) ^ (1u64 << 63);
    if desc { up } else { !up }
}

pub extern "C" fn sift_bound_i64(key: u64, desc: bool) -> i64 {
    let up = if desc { key } else { !key };
    (up ^ (1u64 << 63)) as i64
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_bound_key_f32(v: f32) -> u64 {
    let u = v.to_bits();
    let k = if (u & 0x8000_0000) != 0 {
        !u
    } else {
        u | 0x8000_0000
    };
    u64::from(k)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_bound_f32(key: u64) -> f32 {
    let u = key as u32;
    let bits = if (u & 0x8000_0000) != 0 {
        u & 0x7fff_ffff
    } else {
        !u
    };
    f32::from_bits(bits)
}

// ============================================================================
// 3. 64-Partition Software Write-Combining Radix Streams (`src/core/par/portable.h`)
// ============================================================================

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRadixBlock {
    pub next: *mut CRadixBlock,
    pub used: u32,
    pub cap: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRadixStream {
    pub head: *mut CRadixBlock,
    pub tail: *mut CRadixBlock,
    pub nrec: u64,
}

#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct CRadixLine(pub [u8; RADIX_LINE]);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRadixOut {
    pub arena: *mut CShmArena,
    pub block_max: u32,
    pub st: [CRadixStream; RADIX_PARTS],
    pub fill: [u8; RADIX_PARTS],
    pub line: [CRadixLine; RADIX_PARTS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRadixMark {
    pub arena: usize,
    pub tail: [*mut CRadixBlock; RADIX_PARTS],
    pub used: [u32; RADIX_PARTS],
    pub nrec: [u64; RADIX_PARTS],
    pub fill: [u8; RADIX_PARTS],
    pub line: [[u8; RADIX_LINE]; RADIX_PARTS],
}

pub type RadixChunkFn = unsafe extern "C" fn(*mut c_void, *const u8, u32) -> bool;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[target_feature(enable = "avx2")]
#[inline(never)]
unsafe fn sift_rs_radix_line_copy_avx2(dst: *mut u8, src: *const u8) {
    use core::arch::x86_64::{__m256i, _mm256_loadu_si256, _mm256_stream_si256};
    if (dst as usize) & 31 == 0 {
        // SAFETY: `dst` is 32-byte aligned and valid for 64 bytes; `src` is valid for 64 bytes.
        unsafe {
            let d = dst.cast::<__m256i>();
            let s = src.cast::<__m256i>();
            _mm256_stream_si256(d, _mm256_loadu_si256(s));
            _mm256_stream_si256(d.add(1), _mm256_loadu_si256(s.add(1)));
        }
        return;
    }
    // SAFETY: `dst` and `src` are valid 64-byte non-overlapping regions.
    unsafe { radix_line_copy_sse2(dst, src) };
}

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline]
unsafe fn radix_line_copy_sse2(dst: *mut u8, src: *const u8) {
    use core::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_stream_si128};
    if (dst as usize) & 15 == 0 {
        // SAFETY: `dst` is 16-byte aligned and valid for 64 bytes; `src` is valid for 64 bytes.
        unsafe {
            let d = dst.cast::<__m128i>();
            let s = src.cast::<__m128i>();
            for i in 0..4 {
                _mm_stream_si128(d.add(i), _mm_loadu_si128(s.add(i)));
            }
        }
        return;
    }
    // SAFETY: `dst` and `src` are valid 64-byte non-overlapping regions.
    unsafe { ptr::copy_nonoverlapping(src, dst, RADIX_LINE) };
}

#[inline]
unsafe fn radix_line_copy(dst: *mut u8, src: *const u8) {
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        let cpu = sift_simd::cpu_state();
        if cpu.active_level() > SIFT_SIMD_SCALAR {
            if cpu.use_avx2() {
                // SAFETY: `cpu.use_avx2()` verified AVX2 availability at runtime.
                unsafe { sift_rs_radix_line_copy_avx2(dst, src) };
                return;
            }
            // SAFETY: SSE2 is part of x86-64 baseline.
            unsafe { radix_line_copy_sse2(dst, src) };
            return;
        }
    }
    #[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
    {
        let _ = SIFT_SIMD_SCALAR;
    }
    // SAFETY: `dst` and `src` are valid 64-byte non-overlapping regions.
    unsafe { ptr::copy_nonoverlapping(src, dst, RADIX_LINE) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_radix_simd_init() {
    // Dispatch reads `sift_simd::cpu_state()`, kept up to date by `sift_rs_init`/`sift_rs_cpu_rebind`.
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_radix_publish() {
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        if sift_simd::cpu_state().active_level() > SIFT_SIMD_SCALAR {
            // SAFETY: `_mm_sfence` is baseline SSE/x86-64 and orders prior non-temporal stores.
            unsafe { core::arch::x86_64::_mm_sfence() };
        }
    }
}

/// # Safety
/// `o` and `a` must be valid writable pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_radix_init(o: *mut CRadixOut, a: *mut CShmArena) {
    if o.is_null() || a.is_null() {
        return;
    }
    // SAFETY: caller guarantees `o` and `a` are valid.
    unsafe {
        ptr::write_bytes(o, 0, 1);
        (*o).arena = a;
        let scaled = (*a).cap / (RADIX_PARTS * 8);
        let clamped = scaled
            .max(RADIX_BLOCK_FIRST as usize)
            .min(RADIX_BLOCK_MAX as usize);
        (*o).block_max = clamped as u32;
    }
}

unsafe fn radix_stream_reserve(o: *mut CRadixOut, p: usize, len: u32) -> *mut u8 {
    // SAFETY: `o` is valid and `p < RADIX_PARTS`.
    unsafe {
        let st = &mut (*o).st[p];
        let mut b = st.tail;
        if b.is_null() || (*b).cap.saturating_sub((*b).used) < len {
            let grow = if b.is_null() {
                RADIX_BLOCK_FIRST
            } else {
                (*b).cap.saturating_mul(2).min((*o).block_max)
            };
            let cap = len.max(grow);
            let hdr_sz = core::mem::size_of::<CRadixBlock>();
            let nb = arena_alloc_raw((*o).arena, hdr_sz + cap as usize, ARENA_ALIGN)
                .cast::<CRadixBlock>();
            if nb.is_null() {
                return ptr::null_mut();
            }
            (*nb).next = ptr::null_mut();
            (*nb).used = 0;
            (*nb).cap = cap;
            if b.is_null() {
                st.head = nb;
            } else {
                (*b).next = nb;
            }
            st.tail = nb;
            b = nb;
        }
        let off = (*b).used;
        (*b).used = off + len;
        b.add(1).cast::<u8>().add(off as usize)
    }
}

/// # Safety
/// `o` must be initialized by `sift_radix_init` and `p < 64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_radix_reserve_flush(
    o: *mut CRadixOut,
    p: u32,
    len: u32,
) -> *mut c_void {
    let pi = p as usize;
    if o.is_null() || pi >= RADIX_PARTS {
        return ptr::null_mut();
    }
    // SAFETY: `o` is valid and `pi < RADIX_PARTS`.
    unsafe {
        let fill = u32::from((*o).fill[pi]);
        if fill > 0 {
            let dst = radix_stream_reserve(o, pi, fill);
            if dst.is_null() {
                return ptr::null_mut();
            }
            let src = (*o).line[pi].0.as_ptr();
            if fill as usize == RADIX_LINE {
                radix_line_copy(dst, src);
            } else {
                ptr::copy_nonoverlapping(src, dst, fill as usize);
            }
            (*o).fill[pi] = 0;
        }
        if (len as usize) > RADIX_LINE {
            let dst = radix_stream_reserve(o, pi, len);
            if !dst.is_null() {
                (*o).st[pi].nrec += 1;
            }
            return dst.cast();
        }
        (*o).fill[pi] = len as u8;
        (*o).st[pi].nrec += 1;
        (*o).line[pi].0.as_mut_ptr().cast()
    }
}

/// # Safety
/// `o` must be initialized; `fn_cb` must not longjmp.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_radix_scan(
    o: *const CRadixOut,
    p: u32,
    fn_cb: Option<RadixChunkFn>,
    arg: *mut c_void,
) -> bool {
    let pi = p as usize;
    let Some(cb) = fn_cb else {
        return false;
    };
    if o.is_null() || pi >= RADIX_PARTS {
        return false;
    }
    // SAFETY: `o` is valid and `pi < RADIX_PARTS`; block list nodes belong to `o.arena`.
    unsafe {
        let mut b = (*o).st[pi].head;
        while !b.is_null() {
            if (*b).used > 0 && !cb(arg, b.add(1).cast::<u8>(), (*b).used) {
                return false;
            }
            b = (*b).next;
        }
        let fill = (*o).fill[pi];
        fill == 0 || cb(arg, (*o).line[pi].0.as_ptr(), u32::from(fill))
    }
}

/// # Safety
/// `o` and `m` must be valid pointers.
pub unsafe extern "C" fn sift_radix_mark(o: *const CRadixOut, m: *mut CRadixMark) {
    if o.is_null() || m.is_null() {
        return;
    }
    // SAFETY: caller guarantees `o` and `m` are valid.
    unsafe {
        (*m).arena = (*(*o).arena).used;
        for p in 0..RADIX_PARTS {
            let tail = (*o).st[p].tail;
            (*m).tail[p] = tail;
            (*m).used[p] = if tail.is_null() { 0 } else { (*tail).used };
            (*m).nrec[p] = (*o).st[p].nrec;
            (*m).fill[p] = (*o).fill[p];
            (*m).line[p] = (*o).line[p].0;
        }
    }
}

/// # Safety
/// `o` and `m` must be valid pointers.
pub unsafe extern "C" fn sift_radix_rewind(o: *mut CRadixOut, m: *const CRadixMark) {
    if o.is_null() || m.is_null() {
        return;
    }
    // SAFETY: caller guarantees `o` and `m` are valid.
    unsafe {
        for p in 0..RADIX_PARTS {
            let tail = (*m).tail[p];
            (*o).st[p].tail = tail;
            if tail.is_null() {
                (*o).st[p].head = ptr::null_mut();
            } else {
                (*tail).next = ptr::null_mut();
                (*tail).used = (*m).used[p];
            }
            (*o).st[p].nrec = (*m).nrec[p];
            (*o).fill[p] = (*m).fill[p];
            (*o).line[p].0 = (*m).line[p];
        }
        (*(*o).arena).used = (*m).arena;
    }
}
