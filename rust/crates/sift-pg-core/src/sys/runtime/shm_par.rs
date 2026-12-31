use core::ffi::{c_char, c_void};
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
pub(crate) unsafe fn arena_alloc_raw(arena: &mut CShmArena, n: usize, align: usize) -> *mut u8 {
    let pad = (arena.base as usize).wrapping_add(arena.used).wrapping_neg() & (align - 1);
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
    if !latch.is_null() {
        unsafe { (&raw mut (*latch).state).write(AtomicU32::new(LATCH_IDLE)) };
    }
}
pub unsafe extern "C" fn sift_errlatch_post(latch: *mut CShmErrLatch, err: *const CShmErr) -> bool {
    if latch.is_null() || err.is_null() {
        return false;
    }
    // SAFETY: Only the winner writes the payload. Readers wait for the release store.
    unsafe {
        let state = &(*latch).state;
        if state.compare_exchange(LATCH_IDLE, LATCH_WRITING, Ordering::Relaxed, Ordering::Relaxed).is_err() {
            return false;
        }
        (&raw mut (*latch).first).write(err.read());
        state.store(LATCH_SET, Ordering::Release);
        true
    }
}
pub unsafe extern "C" fn sift_errlatch_peek(latch: *const CShmErrLatch) -> bool {
    !latch.is_null() && unsafe { (*latch).state.load(Ordering::Relaxed) != LATCH_IDLE }
}
pub unsafe extern "C" fn sift_errlatch_get(latch: *const CShmErrLatch, err: *mut CShmErr) -> bool {
    if latch.is_null() || err.is_null() {
        return false;
    }
    unsafe {
        if (*latch).state.load(Ordering::Acquire) != LATCH_SET {
            return false;
        }
        err.write((&raw const (*latch).first).read());
        true
    }
}
pub unsafe extern "C" fn sift_err_fill(err: *mut CShmErr, code: u32, arg0: u32, arg1: u32, msg: *const c_char) {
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
        for idx in 0..cap {
            let b = unsafe { *msg.cast::<u8>().add(idx) };
            if b == 0 {
                break;
            }
            err.msg[idx] = b;
            n = idx + 1;
        }
        err.msg[n] = 0;
    }
}
/// C-ABI mirror of `SiftAtomicBound` in `src/core/sift.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CAtomicBound {
    pub key: AtomicU64,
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
    let k = if (u & 0x8000_0000) != 0 { !u } else { u | 0x8000_0000 };
    u64::from(k)
}
pub extern "C" fn sift_bound_f32(key: u64) -> f32 {
    let u = key as u32;
    let bits = if (u & 0x8000_0000) != 0 { u & 0x7fff_ffff } else { !u };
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
pub fn sift_radix_publish() {
    #[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
    {
        if sift_simd::cpu_state().active_level() > SIFT_SIMD_SCALAR {
            unsafe { core::arch::x86_64::_mm_sfence() };
        }
    }
}
pub unsafe fn sift_radix_init(o: *mut CRadixOut, a: *mut CShmArena) {
    let (Some(o), Some(a_ref)) = (unsafe { o.as_mut() }, unsafe { a.as_ref() }) else {
        return;
    };
    *o = sift_pg_base::zero::FromZeros::new_zeroed();
    o.arena = a;
    let scaled = a_ref.cap / (RADIX_PARTS * 8);
    let clamped = scaled.max(RADIX_BLOCK_FIRST as usize).min(RADIX_BLOCK_MAX as usize);
    o.block_max = clamped as u32;
}
unsafe fn radix_stream_reserve(o: &mut CRadixOut, p: usize, len: u32) -> *mut u8 {
    unsafe {
        let block_max = o.block_max;
        let arena = o.arena;
        let st = &mut o.st[p];
        let mut b = st.tail;
        if b.is_null() || (&*b).cap.saturating_sub((&*b).used) < len {
            let grow = if b.is_null() { RADIX_BLOCK_FIRST } else { (&*b).cap.saturating_mul(2).min(block_max) };
            let cap = len.max(grow);
            let hdr_sz = core::mem::size_of::<CRadixBlock>();
            let nb = arena_alloc_raw(&mut *arena, hdr_sz + cap as usize, ARENA_ALIGN).cast::<CRadixBlock>();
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
pub unsafe fn sift_radix_reserve_flush(o: *mut CRadixOut, p: u32, len: u32) -> *mut c_void {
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
pub unsafe fn sift_radix_scan(o: *const CRadixOut, p: u32, fn_cb: Option<RadixChunkFn>, arg: *mut c_void) -> bool {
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
