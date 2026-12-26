//! C-ABI FFI exports for KLL quantile sketch lifecycle, ingestion, and merging
//! (`src/col/kll.h`), replacing `src/col/kll.c` together with `kll_wire.rs`.

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_sketches::kll::{KLL_MAX_LEVELS, KLL_MIN_LEVEL_CAP, Kll, dirty_ok};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::kll_wire::sift_kll_decode;

/// C-ABI mirror of `SiftKll` in `src/col/kll.h`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftKll {
    pub cxt: *mut HostMemCtx,
    pub k: u16,
    pub nlevels: u8,
    pub l0_sorted: bool,
    pub n: u64,
    pub min: f64,
    pub max: f64,
    pub rng: u64,
    pub flips: u64,
    pub cap: u32,
    pub tcap: u32,
    pub tmp_cap: u32,
    pub tmp: *mut f64,
    pub lvl: [u32; KLL_MAX_LEVELS + 1],
    pub items: *mut f64,
}

/// C-ABI mirror of `SiftKllSecIn` in `src/col/kll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKllSecIn {
    pub col: u16,
    pub granule: u32,
    pub sketch: *mut SiftKll,
}

/// C-ABI mirror of `SiftKllSpecCol` in `src/col/kll.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftKllSpecCol {
    pub name: *const c_char,
    pub len: u32,
    pub k: u16,
    pub kll: bool,
    pub quoted: bool,
}

pub(crate) fn kll_fill_caps(k: u32, nlevels: usize, by_depth: &mut [u32; KLL_MAX_LEVELS]) -> u32 {
    let mut c = k;
    let mut sum = 0u32;
    for slot in by_depth.iter_mut().take(nlevels) {
        *slot = c.max(KLL_MIN_LEVEL_CAP);
        sum += *slot;
        c = (2 * c).div_ceil(3);
    }
    sum
}

pub(crate) fn kll_total_cap(k: u32, nlevels: usize) -> u32 {
    let mut by_depth = [0u32; KLL_MAX_LEVELS];
    kll_fill_caps(k, nlevels, &mut by_depth)
}

pub(crate) unsafe fn kll_alloc_in(cxt: *mut HostMemCtx, bytes: usize, align: usize) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` handles PG/SQLite MemoryContext allocation without longjmp.
    unsafe { sift_host_alloc(cxt, ptr::null_mut(), bytes, align, false, &mut eb) }
}

unsafe fn kll_regrow(s: &mut SiftKll, new_cap: u32) {
    let bytes = (new_cap as usize) * core::mem::size_of::<f64>();
    // SAFETY: allocates `new_cap` doubles in `s.cxt`.
    let p = unsafe { kll_alloc_in(s.cxt, bytes, 8).cast::<f64>() };
    if p.is_null() {
        return;
    }
    let used = (s.lvl[usize::from(s.nlevels)] - s.lvl[0]) as usize;
    let delta = new_cap - s.cap;
    if used > 0 {
        // SAFETY: `s.items + lvl[0]` holds `used` doubles; `p + new_cap - used` is disjoint.
        unsafe {
            ptr::copy_nonoverlapping(
                s.items.add(s.lvl[0] as usize),
                p.add(new_cap as usize - used),
                used,
            );
        }
    }
    if !s.items.is_null() {
        // SAFETY: `s.items` was allocated via `sift_host_alloc`.
        unsafe { sift_host_free(s.items.cast()) };
    }
    s.items = p;
    s.cap = new_cap;
    for h in 0..=usize::from(s.nlevels) {
        s.lvl[h] += delta;
    }
}

unsafe fn kll_scratch(s: &mut SiftKll, n: u32) -> *mut f64 {
    if n > s.tmp_cap {
        let new_cap = n + n / 2 + 16;
        let bytes = (new_cap as usize) * core::mem::size_of::<f64>();
        // SAFETY: allocates `new_cap` doubles in `s.cxt`.
        let p = unsafe { kll_alloc_in(s.cxt, bytes, 8).cast::<f64>() };
        if p.is_null() {
            return ptr::null_mut();
        }
        if !s.tmp.is_null() {
            // SAFETY: `s.tmp` was allocated via `sift_host_alloc`.
            unsafe { sift_host_free(s.tmp.cast()) };
        }
        s.tmp = p;
        s.tmp_cap = new_cap;
    }
    s.tmp
}

fn kll_level_to_compact(s: &SiftKll) -> Option<usize> {
    let mut by_depth = [0u32; KLL_MAX_LEVELS];
    let nlevels = usize::from(s.nlevels);
    let top = if nlevels == KLL_MAX_LEVELS {
        nlevels - 1
    } else {
        nlevels
    };
    kll_fill_caps(u32::from(s.k), nlevels, &mut by_depth);
    (0..top).find(|&h| s.lvl[h + 1] - s.lvl[h] >= by_depth[nlevels - 1 - h])
}

unsafe fn kll_compact_level(s: &mut SiftKll, h: usize) {
    let lo = s.lvl[h] as usize;
    let sz = (s.lvl[h + 1] - s.lvl[h]) as usize;
    let left = sz & 1;
    let count = sz >> 1;
    let par = ((s.flips >> h) & 1) as usize;
    s.flips ^= 1u64 << h;
    if h == 0 && !s.l0_sorted && sz > 1 {
        // SAFETY: `s.items[lo..lo+sz]` is initialized and within `s.cap`.
        let l0 = unsafe { slice::from_raw_parts_mut(s.items.add(lo), sz) };
        l0.sort_unstable_by(f64::total_cmp);
    }
    if h + 1 == usize::from(s.nlevels) {
        s.nlevels += 1;
        s.lvl[usize::from(s.nlevels)] = s.lvl[h + 1];
        s.tcap = kll_total_cap(u32::from(s.k), usize::from(s.nlevels));
    }
    // SAFETY: allocates scratch buffer of at least `count` doubles in `s.cxt`.
    let picks = unsafe { kll_scratch(s, count as u32) };
    if picks.is_null() {
        return;
    }
    let it = s.items;
    // SAFETY: all level offsets `lvl[0..=nlevels]` lie within `0..=s.cap`.
    unsafe {
        let keep = if left != 0 { *it.add(lo) } else { 0.0 };
        let src = it.add(lo + left + par);
        for j in 0..count {
            *picks.add(j) = *src.add(2 * j);
        }
        let up_lo = s.lvl[h + 1] as usize;
        let up_sz = (s.lvl[h + 2] - s.lvl[h + 1]) as usize;
        let mut w = up_lo - count;
        let mut p = 0usize;
        let mut u = 0usize;
        while p < count || u < up_sz {
            let take_pick = u == up_sz || (p < count && *picks.add(p) <= *it.add(up_lo + u));
            *it.add(w) = if take_pick {
                let v = *picks.add(p);
                p += 1;
                v
            } else {
                let v = *it.add(up_lo + u);
                u += 1;
                v
            };
            w += 1;
        }
        let l0_start = s.lvl[0] as usize;
        let lower = lo - l0_start;
        if lower > 0 {
            ptr::copy(it.add(l0_start), it.add(l0_start + count), lower);
        }
        if left != 0 {
            *it.add(lo + count) = keep;
        }
    }
    for i in 0..=h {
        s.lvl[i] += count as u32;
    }
    s.lvl[h + 1] = (lo + count + left) as u32;
    if h == 0 {
        s.l0_sorted = true;
    }
}

unsafe fn kll_compress(s: &mut SiftKll) {
    while s.lvl[usize::from(s.nlevels)] - s.lvl[0] >= s.tcap {
        let Some(h) = kll_level_to_compact(s) else {
            break;
        };
        // SAFETY: `h < s.nlevels` and `s` is initialized.
        unsafe { kll_compact_level(s, h) };
    }
}

/// # Safety
/// `s` must point to writable `SiftKll` storage; `cxt` must be a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_init_seeded(
    s: *mut SiftKll,
    k: u16,
    seed: u64,
    cxt: *mut HostMemCtx,
) -> bool {
    if s.is_null() {
        return false;
    }
    let Ok(seed_kll) = Kll::with_seed(k, seed) else {
        return false;
    };
    let cap = 64u32;
    let bytes = (cap as usize) * core::mem::size_of::<f64>();
    // SAFETY: allocates `cap` doubles in `cxt`.
    let items = unsafe { kll_alloc_in(cxt, bytes, 8).cast::<f64>() };
    if items.is_null() {
        return false;
    }
    let mut lvl = [0u32; KLL_MAX_LEVELS + 1];
    lvl[0] = cap;
    lvl[1] = cap;
    // SAFETY: `s` is valid writable storage.
    unsafe {
        ptr::write(
            s,
            SiftKll {
                cxt,
                k,
                nlevels: 1,
                l0_sorted: true,
                n: 0,
                min: 0.0,
                max: 0.0,
                rng: seed_kll.rng_state(),
                flips: seed_kll.flips(),
                cap,
                tcap: kll_total_cap(u32::from(k), 1),
                tmp_cap: 0,
                tmp: ptr::null_mut(),
                lvl,
                items,
            },
        );
    }
    true
}

/// # Safety
/// `s` must point to writable `SiftKll` storage; `cxt` must be a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_init(s: *mut SiftKll, k: u16, cxt: *mut HostMemCtx) -> bool {
    // SAFETY: forwards caller preconditions to `sift_kll_init_seeded`.
    unsafe { sift_kll_init_seeded(s, k, 0, cxt) }
}

/// # Safety
/// `s` must point to an initialized `SiftKll`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_free(s: *mut SiftKll) {
    if s.is_null() {
        return;
    }
    // SAFETY: `s` is valid; frees host allocations owned by `s`.
    unsafe {
        let sk = &mut *s;
        if !sk.items.is_null() {
            sift_host_free(sk.items.cast());
            sk.items = ptr::null_mut();
        }
        if !sk.tmp.is_null() {
            sift_host_free(sk.tmp.cast());
            sk.tmp = ptr::null_mut();
        }
        sk.cap = 0;
        sk.tmp_cap = 0;
    }
}

/// # Safety
/// `s` must point to an initialized `SiftKll`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_size(s: *const SiftKll) -> u32 {
    if s.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid initialized `s`.
    let sk = unsafe { &*s };
    sk.lvl[usize::from(sk.nlevels)] - sk.lvl[0]
}

/// # Safety
/// `s` must point to an initialized `SiftKll`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_weight(s: *const SiftKll) -> u64 {
    if s.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid initialized `s`.
    let sk = unsafe { &*s };
    let mut w = 0u64;
    for h in (1..=usize::from(sk.nlevels)).rev() {
        w = 2 * w + u64::from(sk.lvl[h] - sk.lvl[h - 1]);
    }
    w
}

/// # Safety
/// `s` must point to an initialized `SiftKll`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_add(s: *mut SiftKll, mut v: f64) -> bool {
    if s.is_null() || v.is_nan() {
        return false;
    }
    if v == 0.0 {
        v = 0.0;
    }
    // SAFETY: caller guarantees valid mutable `s`.
    let sk = unsafe { &mut *s };
    if sk.lvl[0] == 0 {
        let new_cap = if sk.cap < 32 { 64 } else { sk.cap * 2 };
        // SAFETY: grows `sk.items` in `sk.cxt`.
        unsafe { kll_regrow(sk, new_cap) };
        if sk.lvl[0] == 0 {
            return false;
        }
    }
    if sk.n == 0 {
        sk.min = v;
        sk.max = v;
    } else if v < sk.min {
        sk.min = v;
    } else if v > sk.max {
        sk.max = v;
    }
    let l0_empty = sk.lvl[1] == sk.lvl[0];
    // SAFETY: when `!l0_empty`, `sk.lvl[0] < sk.cap` is an initialized element.
    let top_ok = l0_empty || v <= unsafe { *sk.items.add(sk.lvl[0] as usize) };
    sk.l0_sorted = sk.l0_sorted && top_ok;
    sk.lvl[0] -= 1;
    // SAFETY: `sk.lvl[0] < sk.cap` after decrement.
    unsafe { *sk.items.add(sk.lvl[0] as usize) = v };
    sk.n += 1;
    if sk.lvl[usize::from(sk.nlevels)] - sk.lvl[0] >= sk.tcap {
        // SAFETY: `sk` is valid and initialized.
        unsafe { kll_compress(sk) };
    }
    true
}

/// # Safety
/// `dst` and `src` must point to initialized `SiftKll` structs (may not alias).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_merge(dst: *mut SiftKll, src: *const SiftKll) {
    if dst.is_null() || src.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid initialized `dst` and `src`.
    let (d, s) = unsafe { (&mut *dst, &*src) };
    if s.n == 0 {
        return;
    }
    let nl = usize::from(d.nlevels.max(s.nlevels));
    let d_sz = d.lvl[usize::from(d.nlevels)] - d.lvl[0];
    let s_sz = s.lvl[usize::from(s.nlevels)] - s.lvl[0];
    let total = d_sz + s_sz;
    let new_cap = total + 32;
    let bytes = (new_cap as usize) * core::mem::size_of::<f64>();
    // SAFETY: allocates merged items buffer in `d.cxt`.
    let p = unsafe { kll_alloc_in(d.cxt, bytes, 8).cast::<f64>() };
    if p.is_null() {
        return;
    }
    let mut lvl = [0u32; KLL_MAX_LEVELS + 1];
    lvl[0] = new_cap - total;
    for h in 0..nl {
        let da = if h < usize::from(d.nlevels) {
            (d.lvl[h + 1] - d.lvl[h]) as usize
        } else {
            0
        };
        let sa = if h < usize::from(s.nlevels) {
            (s.lvl[h + 1] - s.lvl[h]) as usize
        } else {
            0
        };
        // SAFETY: level offsets are within `d.cap` / `s.cap`, and `p` holds `new_cap` doubles.
        unsafe {
            let out_base = p.add(lvl[h] as usize);
            if h == 0 {
                if da > 0 {
                    ptr::copy_nonoverlapping(d.items.add(d.lvl[0] as usize), out_base, da);
                }
                if sa > 0 {
                    ptr::copy_nonoverlapping(s.items.add(s.lvl[0] as usize), out_base.add(da), sa);
                }
            } else {
                let a = if da > 0 {
                    d.items.add(d.lvl[h] as usize)
                } else {
                    ptr::null()
                };
                let b = if sa > 0 {
                    s.items.add(s.lvl[h] as usize)
                } else {
                    ptr::null()
                };
                let (mut i, mut j, mut w) = (0usize, 0usize, 0usize);
                while i < da || j < sa {
                    let take_a = j == sa || (i < da && *a.add(i) <= *b.add(j));
                    *out_base.add(w) = if take_a {
                        let v = *a.add(i);
                        i += 1;
                        v
                    } else {
                        let v = *b.add(j);
                        j += 1;
                        v
                    };
                    w += 1;
                }
            }
        }
        lvl[h + 1] = lvl[h] + (da + sa) as u32;
    }
    let d_l0_empty = d.lvl[1] == d.lvl[0];
    let s_l0_empty = s.lvl[1] == s.lvl[0];
    // SAFETY: when non-empty, `d.lvl[1] - 1` and `s.lvl[0]` are valid initialized elements.
    let join_sorted = d_l0_empty
        || s_l0_empty
        || unsafe { *d.items.add((d.lvl[1] - 1) as usize) <= *s.items.add(s.lvl[0] as usize) };
    d.l0_sorted = d.l0_sorted && s.l0_sorted && join_sorted;
    if !d.items.is_null() {
        // SAFETY: `d.items` was allocated in `d.cxt`.
        unsafe { sift_host_free(d.items.cast()) };
    }
    d.items = p;
    d.cap = new_cap;
    d.lvl[..=nl].copy_from_slice(&lvl[..=nl]);
    if d.n == 0 {
        d.min = s.min;
        d.max = s.max;
    } else {
        if s.min < d.min {
            d.min = s.min;
        }
        if s.max > d.max {
            d.max = s.max;
        }
    }
    d.k = d.k.max(s.k);
    d.n += s.n;
    d.nlevels = nl as u8;
    d.tcap = kll_total_cap(u32::from(d.k), nl);
    // SAFETY: `d` is valid and initialized.
    unsafe { kll_compress(d) };
}

/// # Safety
/// `dst` must be initialized; `blob` must be valid for `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_kll_merge_wire(dst: *mut SiftKll, blob: *const u8, len: u32) -> bool {
    if dst.is_null() {
        return false;
    }
    let mut tmp = core::mem::MaybeUninit::<SiftKll>::uninit();
    // SAFETY: `dst` is valid; `sift_kll_decode` initializes `tmp` iff it returns `true`.
    unsafe {
        let cxt = (*dst).cxt;
        if !sift_kll_decode(tmp.as_mut_ptr(), blob, len, cxt) {
            return false;
        }
        sift_kll_merge(dst, tmp.as_ptr());
        sift_kll_free(tmp.as_mut_ptr());
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_kll_dirty_ok(rows: u64, dirty: u64, ppm: u32) -> bool {
    dirty_ok(rows, dirty, ppm)
}
