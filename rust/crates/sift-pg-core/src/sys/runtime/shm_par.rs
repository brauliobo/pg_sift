use core::ffi::{c_char, c_int, c_void};
use core::ptr;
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
/// C-ABI mirror of `SiftArena` in `src/core/sift.h`.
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
    a.base = slab;
    a.cap = cap;
    a.used = 0;
    a.high_water = 0;
}
#[inline]
pub(crate) unsafe fn arena_alloc_raw(arena: &mut CShmArena, n: usize, align: usize) -> *mut u8 {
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
    unsafe { arena.base.add(off) }
}
#[inline]
pub(crate) unsafe fn arena_alloc0_raw(a: *mut CShmArena, n: usize, align: usize) -> *mut u8 {
    let p = unsafe { arena_alloc_raw(&mut *a, n, align) };
    if !p.is_null() && n > 0 {
        unsafe { sift_pg_base::guard::opt_slice_mut(p, n).fill(0) };
    }
    p
}
/// C-ABI mirror of `SiftErr` in `src/core/sift.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CShmErr {
    pub code: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub hint: *const c_char,
    pub msg: [u8; 96],
}
sift_pg_base::from_zeros!(CShmErr);
/// C-ABI mirror of `SiftErrLatch` in `src/core/sift.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CShmErrLatch {
    pub state: AtomicU32,
    pub first: CShmErr,
}
pub unsafe extern "C" fn sift_errlatch_init(latch: *mut CShmErrLatch) {
    let Some(latch) = (unsafe { latch.as_ref() }) else {
        return;
    };
    latch.state.store(LATCH_IDLE, Ordering::Relaxed);
}
pub unsafe extern "C" fn sift_errlatch_post(latch: *mut CShmErrLatch, err: *const CShmErr) -> bool {
    let (Some(latch), Some(err)) = (unsafe { latch.as_mut() }, unsafe { err.as_ref() }) else {
        return false;
    };
    if latch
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
    latch.first = *err;
    latch.state.store(LATCH_SET, Ordering::Release);
    true
}
pub unsafe extern "C" fn sift_errlatch_peek(latch: *const CShmErrLatch) -> bool {
    unsafe { latch.as_ref() }.is_some_and(|l| l.state.load(Ordering::Relaxed) != LATCH_IDLE)
}
pub unsafe extern "C" fn sift_errlatch_get(latch: *const CShmErrLatch, err: *mut CShmErr) -> bool {
    let (Some(latch), Some(err)) = (unsafe { latch.as_ref() }, unsafe { err.as_mut() }) else {
        return false;
    };
    if latch.state.load(Ordering::Acquire) != LATCH_SET {
        return false;
    }
    *err = latch.first;
    true
}
pub unsafe extern "C" fn sift_err_fill(
    err: *mut CShmErr,
    code: u32,
    arg0: u32,
    arg1: u32,
    msg: *const c_char,
) {
    let Some(err) = (unsafe { err.as_mut() }) else {
        return;
    };
    *err = sift_pg_base::zero::FromZeros::new_zeroed();
    err.code = code;
    err.arg0 = arg0;
    err.arg1 = arg1;
    if !msg.is_null() {
        let cap = err.msg.len() - 1;
        let mut n = 0usize;
        while n < cap {
            let b = unsafe { *msg.cast::<u8>().add(n) };
            if b == 0 {
                break;
            }
            err.msg[n] = b;
            n += 1;
        }
        err.msg[n] = 0;
    }
}
pub type TopKBetterFn = unsafe extern "C" fn(*const c_void, *const c_void, *const c_void) -> bool;
pub type TopKStoreFn = unsafe extern "C" fn(*mut c_void, *const c_void, *mut CParTopK) -> bool;
/// C-ABI mirror of `SiftParTopK` in `src/core/sift.h`.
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
/// C-ABI mirror of `SiftAtomicBound` in `src/core/sift.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CAtomicBound {
    pub key: AtomicU64,
}
#[inline]
unsafe fn topk_elem(tk: &CParTopK, i: u32) -> *mut u8 {
    unsafe { tk.slot.add((i as usize) * tk.elem_size) }
}
unsafe fn topk_swap(tk: &CParTopK, i: u32, j: u32) {
    unsafe {
        let a = topk_elem(tk, i);
        let b = topk_elem(tk, j);
        ptr::swap_nonoverlapping(a, b, tk.elem_size);
    }
}
unsafe fn topk_sift_up(tk: *const CParTopK, mut i: u32) {
    let tk = unsafe { &*tk };
    let Some(better) = tk.better else {
        return;
    };
    unsafe {
        let ctx = tk.ctx;
        while i > 0 {
            let parent = (i - 1) / 2;
            if !better(topk_elem(tk, parent).cast(), topk_elem(tk, i).cast(), ctx) {
                break;
            }
            topk_swap(tk, i, parent);
            i = parent;
        }
    }
}
unsafe fn topk_sift_down(tk: *const CParTopK, mut i: u32) {
    let tk = unsafe { &*tk };
    let Some(better) = tk.better else {
        return;
    };
    unsafe {
        let n = tk.n;
        let ctx = tk.ctx;
        loop {
            let mut worst = i;
            let left = 2 * i + 1;
            let right = left + 1;
            if left < n && better(topk_elem(tk, worst).cast(), topk_elem(tk, left).cast(), ctx) {
                worst = left;
            }
            if right < n
                && better(
                    topk_elem(tk, worst).cast(),
                    topk_elem(tk, right).cast(),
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
    unsafe {
        let tk_ref = &*tk;
        if let Some(store_fn) = tk_ref.store {
            return store_fn(topk_elem(tk_ref, i).cast(), cand, tk);
        }
        sift_pg_base::guard::copy_opt(cand.cast::<u8>(), topk_elem(tk_ref, i), tk_ref.elem_size);
        true
    }
}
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
    let Some(tk) = (unsafe { tk.as_mut() }) else {
        return false;
    };
    if a.is_null() {
        return false;
    }
    let Some(total_bytes) = elem_size.checked_mul(k as usize) else {
        return false;
    };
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
            arena_alloc_raw(&mut *a, str_bytes, ARENA_ALIGN)
        } else {
            ptr::null_mut()
        };
        tk.slot = slot;
        if slot.is_null() || (str_bytes > 0 && str_ptr.is_null()) {
            return false;
        }
        if str_bytes > 0 {
            arena_init_raw(&mut tk.str_arena, str_ptr, str_bytes);
        }
        true
    }
}
pub unsafe extern "C" fn sift_par_topk_offer(tk: *mut CParTopK, cand: *const c_void) -> bool {
    if tk.is_null() || cand.is_null() {
        return false;
    }
    unsafe {
        let tk_ref = &mut *tk;
        if tk_ref.n < tk_ref.k {
            let idx = tk_ref.n;
            if !topk_store_into(tk, idx, cand) {
                return false;
            }
            (&mut *tk).n = idx + 1;
            topk_sift_up(tk, idx);
            return true;
        }
        let Some(better) = tk_ref.better else {
            return true;
        };
        if tk_ref.k == 0 || !better(cand, tk_ref.slot.cast(), tk_ref.ctx) {
            return true;
        }
        if !topk_store_into(tk, 0, cand) {
            return false;
        }
        topk_sift_down(tk, 0);
        true
    }
}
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
    unsafe {
        let heaps = sift_pg_base::guard::opt_slice(heap, nw_usize);
        let Some(first) = heaps[0].as_ref() else {
            return false;
        };
        let Some(better) = first.better else {
            return false;
        };
        let ctx = first.ctx;
        let mut total = 0usize;
        for &h in heaps {
            total = match total.checked_add((&*h).n as usize) {
                Some(v) => v,
                None => return false,
            };
        }
        let alloc_elems = total.max(1);
        let ptr_sz = core::mem::size_of::<*const c_void>();
        let Some(alloc_bytes) = alloc_elems.checked_mul(2 * ptr_sz) else {
            return false;
        };
        let raw = arena_alloc_raw(&mut *out, alloc_bytes, ptr_sz);
        if raw.is_null() {
            return false;
        }
        let v = raw.cast::<*const c_void>();
        let tmp = v.add(alloc_elems);
        let mut fill = 0usize;
        for &h in heaps {
            let hr = &*h;
            for i in 0..hr.n {
                *v.add(fill) = topk_elem(hr, i).cast();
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
            sift_pg_base::guard::copy_opt(tmp, v, total);
            width = width.saturating_mul(2);
        }
        *sorted = v;
        *n_out = total.min(first.k as usize) as u32;
        true
    }
}
pub unsafe extern "C" fn sift_bound_init(b: *mut CAtomicBound, key: u64) {
    if let Some(b) = unsafe { b.as_ref() } {
        b.key.store(key, Ordering::Relaxed);
    }
}
pub unsafe extern "C" fn sift_bound_load(b: *const CAtomicBound) -> u64 {
    unsafe { b.as_ref() }.map_or(0, |b| b.key.load(Ordering::Relaxed))
}
pub unsafe extern "C" fn sift_bound_raise(b: *mut CAtomicBound, key: u64) {
    if let Some(b) = unsafe { b.as_ref() } {
        let _ = atomic_raise_u64(&b.key, key);
    }
}
pub extern "C" fn sift_bound_key_i64(v: i64, desc: bool) -> u64 {
    let up = (v as u64) ^ (1u64 << 63);
    if desc { up } else { !up }
}
pub fn sift_bound_i64(key: u64, desc: bool) -> i64 {
    let up = if desc { key } else { !key };
    (up ^ (1u64 << 63)) as i64
}
pub extern "C" fn sift_bound_key_f32(v: f32) -> u64 {
    let u = v.to_bits();
    let k = if (u & 0x8000_0000) != 0 {
        !u
    } else {
        u | 0x8000_0000
    };
    u64::from(k)
}
pub extern "C" fn sift_bound_f32(key: u64) -> f32 {
    let u = key as u32;
    let bits = if (u & 0x8000_0000) != 0 {
        u & 0x7fff_ffff
    } else {
        !u
    };
    f32::from_bits(bits)
}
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
sift_pg_base::from_zeros!(CRadixOut);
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
        unsafe {
            let d = dst.cast::<__m256i>();
            let s = src.cast::<__m256i>();
            _mm256_stream_si256(d, _mm256_loadu_si256(s));
            _mm256_stream_si256(d.add(1), _mm256_loadu_si256(s.add(1)));
        }
        return;
    }
    unsafe { radix_line_copy_sse2(dst, src) };
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline]
unsafe fn radix_line_copy_sse2(dst: *mut u8, src: *const u8) {
    use core::arch::x86_64::{__m128i, _mm_loadu_si128, _mm_stream_si128};
    if (dst as usize) & 15 == 0 {
        unsafe {
            let d = dst.cast::<__m128i>();
            let s = src.cast::<__m128i>();
            for i in 0..4 {
                _mm_stream_si128(d.add(i), _mm_loadu_si128(s.add(i)));
            }
        }
        return;
    }
    unsafe { sift_pg_base::guard::copy_opt(src, dst, RADIX_LINE) };
}
#[inline]
unsafe fn radix_line_copy(dst: *mut u8, src: *const u8) {
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        let cpu = sift_simd::cpu_state();
        if cpu.active_level() > SIFT_SIMD_SCALAR {
            if cpu.use_avx2() {
                unsafe { sift_rs_radix_line_copy_avx2(dst, src) };
                return;
            }
            unsafe { radix_line_copy_sse2(dst, src) };
            return;
        }
    }
    #[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
    {
        let _ = SIFT_SIMD_SCALAR;
    }
    unsafe { sift_pg_base::guard::copy_opt(src, dst, RADIX_LINE) };
}
pub extern "C" fn sift_radix_simd_init() {}
pub extern "C" fn sift_radix_publish() {
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        if sift_simd::cpu_state().active_level() > SIFT_SIMD_SCALAR {
            unsafe { core::arch::x86_64::_mm_sfence() };
        }
    }
}
pub unsafe extern "C" fn sift_radix_init(o: *mut CRadixOut, a: *mut CShmArena) {
    let (Some(o), Some(a_ref)) = (unsafe { o.as_mut() }, unsafe { a.as_ref() }) else {
        return;
    };
    *o = sift_pg_base::zero::FromZeros::new_zeroed();
    o.arena = a;
    let scaled = a_ref.cap / (RADIX_PARTS * 8);
    let clamped = scaled
        .max(RADIX_BLOCK_FIRST as usize)
        .min(RADIX_BLOCK_MAX as usize);
    o.block_max = clamped as u32;
}
unsafe fn radix_stream_reserve(o: &mut CRadixOut, p: usize, len: u32) -> *mut u8 {
    unsafe {
        let block_max = o.block_max;
        let arena = o.arena;
        let st = &mut o.st[p];
        let mut b = st.tail;
        if b.is_null() || (&*b).cap.saturating_sub((&*b).used) < len {
            let grow = if b.is_null() {
                RADIX_BLOCK_FIRST
            } else {
                (&*b).cap.saturating_mul(2).min(block_max)
            };
            let cap = len.max(grow);
            let hdr_sz = core::mem::size_of::<CRadixBlock>();
            let nb = arena_alloc_raw(&mut *arena, hdr_sz + cap as usize, ARENA_ALIGN)
                .cast::<CRadixBlock>();
            if nb.is_null() {
                return ptr::null_mut();
            }
            let nb_ref = &mut *nb;
            nb_ref.next = ptr::null_mut();
            nb_ref.used = 0;
            nb_ref.cap = cap;
            if b.is_null() {
                st.head = nb;
            } else {
                (&mut *b).next = nb;
            }
            st.tail = nb;
            b = nb;
        }
        let b_ref = &mut *b;
        let off = b_ref.used;
        b_ref.used = off + len;
        b.add(1).cast::<u8>().add(off as usize)
    }
}
pub unsafe extern "C" fn sift_radix_reserve_flush(
    o: *mut CRadixOut,
    p: u32,
    len: u32,
) -> *mut c_void {
    let pi = p as usize;
    let Some(o) = (unsafe { o.as_mut() }) else {
        return ptr::null_mut();
    };
    if pi >= RADIX_PARTS {
        return ptr::null_mut();
    }
    unsafe {
        let fill = u32::from(o.fill[pi]);
        if fill > 0 {
            let dst = radix_stream_reserve(o, pi, fill);
            if dst.is_null() {
                return ptr::null_mut();
            }
            let src = o.line[pi].0.as_ptr();
            if fill as usize == RADIX_LINE {
                radix_line_copy(dst, src);
            } else {
                sift_pg_base::guard::copy_opt(src, dst, fill as usize);
            }
            o.fill[pi] = 0;
        }
        if (len as usize) > RADIX_LINE {
            let dst = radix_stream_reserve(o, pi, len);
            if !dst.is_null() {
                o.st[pi].nrec += 1;
            }
            return dst.cast();
        }
        o.fill[pi] = len as u8;
        o.st[pi].nrec += 1;
        o.line[pi].0.as_mut_ptr().cast()
    }
}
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
    let Some(o) = (unsafe { o.as_ref() }) else {
        return false;
    };
    if pi >= RADIX_PARTS {
        return false;
    }
    unsafe {
        let mut b = o.st[pi].head;
        while !b.is_null() {
            let br = &*b;
            if br.used > 0 && !cb(arg, b.add(1).cast::<u8>(), br.used) {
                return false;
            }
            b = br.next;
        }
        let fill = o.fill[pi];
        fill == 0 || cb(arg, o.line[pi].0.as_ptr(), u32::from(fill))
    }
}
pub unsafe fn sift_radix_mark(o: *const CRadixOut, m: *mut CRadixMark) {
    let (Some(o), Some(m)) = (unsafe { o.as_ref() }, unsafe { m.as_mut() }) else {
        return;
    };
    unsafe {
        m.arena = (&*o.arena).used;
        for p in 0..RADIX_PARTS {
            let tail = o.st[p].tail;
            m.tail[p] = tail;
            m.used[p] = tail.as_ref().map_or(0, |t| t.used);
            m.nrec[p] = o.st[p].nrec;
            m.fill[p] = o.fill[p];
            m.line[p] = o.line[p].0;
        }
    }
}
pub unsafe fn sift_radix_rewind(o: *mut CRadixOut, m: *const CRadixMark) {
    let (Some(o), Some(m)) = (unsafe { o.as_mut() }, unsafe { m.as_ref() }) else {
        return;
    };
    unsafe {
        for p in 0..RADIX_PARTS {
            let tail = m.tail[p];
            o.st[p].tail = tail;
            if let Some(t) = tail.as_mut() {
                t.next = ptr::null_mut();
                t.used = m.used[p];
            } else {
                o.st[p].head = ptr::null_mut();
            }
            o.st[p].nrec = m.nrec[p];
            o.fill[p] = m.fill[p];
            o.line[p].0 = m.line[p];
        }
        (&mut *o.arena).used = m.arena;
    }
}
