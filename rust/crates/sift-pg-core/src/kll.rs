use crate::c::{sift_host_alloc, sift_host_free};
use crate::kll_wire::sift_kll_decode;
use core::ffi::c_char;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_sketches::kll::{KLL_MAX_LEVELS, KLL_MIN_LEVEL_CAP, Kll, dirty_ok};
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
    pub parity_bits: u64,
    pub cap: u32,
    pub tcap: u32,
    pub tmp_cap: u32,
    pub tmp: *mut f64,
    pub lvl: [u32; KLL_MAX_LEVELS + 1],
    pub items: *mut f64,
}
sift_pg_base::from_zeros!(SiftKll);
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
sift_pg_base::from_zeros!(SiftKllSpecCol);
pub(crate) fn kll_fill_caps(k: u32, nlevels: usize, by_depth: &mut [u32; KLL_MAX_LEVELS]) -> u32 {
    let (mut c, mut sum) = (k, 0u32);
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
pub(crate) unsafe fn kll_alloc_in(cxt: *mut HostMemCtx, bytes: usize, align: usize) -> *mut u8 {
    let mut eb = SiftErrBuf::default();
    unsafe { sift_host_alloc(cxt, ptr::null_mut(), bytes, align, false, &mut eb) }
}
fn kll_regrow(s: &mut SiftKll, new_cap: u32) {
    unsafe {
        let bytes = (new_cap as usize) * core::mem::size_of::<f64>();
        let p = kll_alloc_in(s.cxt, bytes, 8).cast::<f64>();
        if p.is_null() {
            return;
        }
        let used = (s.lvl[usize::from(s.nlevels)] - s.lvl[0]) as usize;
        let delta = new_cap - s.cap;
        if used > 0 {
            sift_pg_base::guard::copy_opt(
                s.items.add(s.lvl[0] as usize),
                p.add(new_cap as usize - used),
                used,
            );
        }
        if !s.items.is_null() {
            sift_host_free(s.items);
        }
        s.items = p;
        s.cap = new_cap;
        for h in 0..=usize::from(s.nlevels) {
            s.lvl[h] += delta;
        }
    }
}
fn kll_scratch(s: &mut SiftKll, n: u32) -> *mut f64 {
    unsafe {
        if n > s.tmp_cap {
            let new_cap = n + n / 2 + 16;
            let bytes = (new_cap as usize) * core::mem::size_of::<f64>();
            let p = kll_alloc_in(s.cxt, bytes, 8).cast::<f64>();
            if p.is_null() {
                return ptr::null_mut();
            }
            if !s.tmp.is_null() {
                sift_host_free(s.tmp);
            }
            s.tmp = p;
            s.tmp_cap = new_cap;
        }
        s.tmp
    }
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
fn kll_compact_level(s: &mut SiftKll, h: usize) {
    unsafe {
        let lo = s.lvl[h] as usize;
        let sz = (s.lvl[h + 1] - s.lvl[h]) as usize;
        let left = sz & 1;
        let count = sz >> 1;
        let par = ((s.parity_bits >> h) & 1) as usize;
        s.parity_bits ^= 1u64 << h;
        if h == 0 && !s.l0_sorted && sz > 1 {
            let l0 = sift_pg_base::guard::opt_slice_mut(s.items.add(lo), sz);
            sift_host::sort::sort_unstable_by(&mut l0[..], &mut |a, b| f64::total_cmp(a, b));
        }
        if h + 1 == usize::from(s.nlevels) {
            s.nlevels += 1;
            s.lvl[usize::from(s.nlevels)] = s.lvl[h + 1];
            s.tcap = kll_total_cap(u32::from(s.k), usize::from(s.nlevels));
        }
        let picks_ptr = kll_scratch(s, count as u32);
        if picks_ptr.is_null() {
            return;
        }
        let it = opt_slice_mut(s.items, s.cap as usize);
        let picks = opt_slice_mut(picks_ptr, count);
        let keep = if left != 0 { it[lo] } else { 0.0 };
        let src_start = lo + left + par;
        for (j, slot) in picks.iter_mut().enumerate() {
            *slot = it[src_start + 2 * j];
        }
        let up_lo = s.lvl[h + 1] as usize;
        let up_sz = (s.lvl[h + 2] - s.lvl[h + 1]) as usize;
        let w0 = up_lo - count;
        let (mut p, mut u) = (0usize, 0usize);
        for w in w0..(w0 + count + up_sz) {
            let take_pick = u == up_sz || (p < count && picks[p] <= it[up_lo + u]);
            it[w] = if take_pick {
                let v = picks[p];
                p += 1;
                v
            } else {
                let v = it[up_lo + u];
                u += 1;
                v
            };
        }
        let l0_start = s.lvl[0] as usize;
        let lower = lo - l0_start;
        if lower > 0 {
            it.copy_within(l0_start..l0_start + lower, l0_start + count);
        }
        if left != 0 {
            it[lo + count] = keep;
        }
        for i in 0..=h {
            s.lvl[i] += count as u32;
        }
        s.lvl[h + 1] = (lo + count + left) as u32;
        if h == 0 {
            s.l0_sorted = true;
        }
    }
}
fn kll_compress(s: &mut SiftKll) {
    while s.lvl[usize::from(s.nlevels)] - s.lvl[0] >= s.tcap {
        let Some(h) = kll_level_to_compact(s) else {
            break;
        };
        kll_compact_level(s, h);
    }
}
pub unsafe extern "C" fn sift_kll_init_seeded(
    s: *mut SiftKll,
    k: u16,
    seed: u64,
    cxt: *mut HostMemCtx,
) -> bool {
    unsafe {
        if s.is_null() {
            return false;
        }
        let Ok(seed_kll) = Kll::with_seed(k, seed) else {
            return false;
        };
        let cap = 64u32;
        let bytes = (cap as usize) * core::mem::size_of::<f64>();
        let items = kll_alloc_in(cxt, bytes, 8).cast::<f64>();
        if items.is_null() {
            return false;
        }
        let mut lvl = [0u32; KLL_MAX_LEVELS + 1];
        lvl[0] = cap;
        lvl[1] = cap;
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
                parity_bits: seed_kll.parity_bits(),
                cap,
                tcap: kll_total_cap(u32::from(k), 1),
                tmp_cap: 0,
                tmp: ptr::null_mut(),
                lvl,
                items,
            },
        );
        true
    }
}
pub unsafe extern "C" fn sift_kll_init(s: *mut SiftKll, k: u16, cxt: *mut HostMemCtx) -> bool {
    unsafe { sift_kll_init_seeded(s, k, 0, cxt) }
}
pub unsafe extern "C" fn sift_kll_free(s: *mut SiftKll) {
    if s.is_null() {
        return;
    }
    unsafe {
        let sk = &mut *s;
        if !sk.items.is_null() {
            sift_host_free(sk.items);
            sk.items = ptr::null_mut();
        }
        if !sk.tmp.is_null() {
            sift_host_free(sk.tmp);
            sk.tmp = ptr::null_mut();
        }
        sk.cap = 0;
        sk.tmp_cap = 0;
    }
}
pub unsafe extern "C" fn sift_kll_size(s: *const SiftKll) -> u32 {
    if s.is_null() {
        return 0;
    }
    let sk = unsafe { &*s };
    sk.lvl[usize::from(sk.nlevels)] - sk.lvl[0]
}
pub unsafe extern "C" fn sift_kll_weight(s: *const SiftKll) -> u64 {
    if s.is_null() {
        return 0;
    }
    let sk = unsafe { &*s };
    let mut w = 0u64;
    for h in (1..=usize::from(sk.nlevels)).rev() {
        w = 2 * w + u64::from(sk.lvl[h] - sk.lvl[h - 1]);
    }
    w
}
pub unsafe extern "C" fn sift_kll_add(s: *mut SiftKll, mut v: f64) -> bool {
    unsafe {
        if s.is_null() || v.is_nan() {
            return false;
        }
        if v == 0.0 {
            v = 0.0;
        }
        let sk = &mut *s;
        if sk.lvl[0] == 0 {
            let new_cap = if sk.cap < 32 { 64 } else { sk.cap * 2 };
            kll_regrow(sk, new_cap);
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
        let items = opt_slice_mut(sk.items, sk.cap as usize);
        let l0_empty = sk.lvl[1] == sk.lvl[0];
        let top_ok = l0_empty || v <= items[sk.lvl[0] as usize];
        sk.l0_sorted = sk.l0_sorted && top_ok;
        sk.lvl[0] -= 1;
        items[sk.lvl[0] as usize] = v;
        sk.n += 1;
        if sk.lvl[usize::from(sk.nlevels)] - sk.lvl[0] >= sk.tcap {
            kll_compress(sk);
        }
        true
    }
}
pub unsafe extern "C" fn sift_kll_merge(dst: *mut SiftKll, src: *const SiftKll) {
    unsafe {
        if dst.is_null() || src.is_null() {
            return;
        }
        let (d, s) = (&mut *dst, &*src);
        if s.n == 0 {
            return;
        }
        let nl = usize::from(d.nlevels.max(s.nlevels));
        let d_sz = d.lvl[usize::from(d.nlevels)] - d.lvl[0];
        let s_sz = s.lvl[usize::from(s.nlevels)] - s.lvl[0];
        let total = d_sz + s_sz;
        let new_cap = total + 32;
        let bytes = (new_cap as usize) * core::mem::size_of::<f64>();
        let p = kll_alloc_in(d.cxt, bytes, 8).cast::<f64>();
        if p.is_null() {
            return;
        }
        let mut lvl = [0u32; KLL_MAX_LEVELS + 1];
        lvl[0] = new_cap - total;
        let d_items = opt_slice(d.items, d.cap as usize);
        let s_items = opt_slice(s.items, s.cap as usize);
        let out_items = opt_slice_mut(p, new_cap as usize);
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
            let out_base = lvl[h] as usize;
            if h == 0 {
                if da > 0 {
                    let dl0 = d.lvl[0] as usize;
                    out_items[out_base..out_base + da].copy_from_slice(&d_items[dl0..dl0 + da]);
                }
                if sa > 0 {
                    let sl0 = s.lvl[0] as usize;
                    out_items[out_base + da..out_base + da + sa]
                        .copy_from_slice(&s_items[sl0..sl0 + sa]);
                }
            } else {
                let a = if da > 0 {
                    let lo = d.lvl[h] as usize;
                    &d_items[lo..lo + da]
                } else {
                    &[]
                };
                let b = if sa > 0 {
                    let lo = s.lvl[h] as usize;
                    &s_items[lo..lo + sa]
                } else {
                    &[]
                };
                let (mut i, mut j) = (0usize, 0usize);
                for slot in &mut out_items[out_base..out_base + da + sa] {
                    let take_a = j == sa || (i < da && a[i] <= b[j]);
                    *slot = if take_a {
                        let v = a[i];
                        i += 1;
                        v
                    } else {
                        let v = b[j];
                        j += 1;
                        v
                    };
                }
            }
            lvl[h + 1] = lvl[h] + (da + sa) as u32;
        }
        let d_l0_empty = d.lvl[1] == d.lvl[0];
        let s_l0_empty = s.lvl[1] == s.lvl[0];
        let join_sorted = d_l0_empty
            || s_l0_empty
            || d_items[(d.lvl[1] - 1) as usize] <= s_items[s.lvl[0] as usize];
        d.l0_sorted = d.l0_sorted && s.l0_sorted && join_sorted;
        if !d.items.is_null() {
            sift_host_free(d.items);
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
        kll_compress(d);
    }
}
pub unsafe fn sift_kll_merge_wire(dst: *mut SiftKll, blob: *const u8, len: u32) -> bool {
    if dst.is_null() {
        return false;
    }
    let mut tmp = core::mem::MaybeUninit::<SiftKll>::uninit();
    unsafe {
        let cxt = (&*dst).cxt;
        if !sift_kll_decode(tmp.as_mut_ptr(), blob, len, cxt) {
            return false;
        }
        sift_kll_merge(dst, tmp.as_ptr());
        sift_kll_free(tmp.as_mut_ptr());
    }
    true
}
pub fn sift_kll_dirty_ok(rows: u64, dirty: u64, ppm: u32) -> bool {
    dirty_ok(rows, dirty, ppm)
}
