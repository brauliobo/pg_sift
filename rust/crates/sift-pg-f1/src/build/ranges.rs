use crate::bm25::SiftSegEntry;
use crate::build::{ColRangesC, sift_r3_bld_init_meta, sift_r3_bld_publish_dir};
use crate::common::alloc_huge_in;
use crate::guard::opt_slice;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
#[inline]
pub fn range_of_key(bounds: &[i64], key: i64) -> usize {
    let (mut lo, mut hi) = (0usize, bounds.len());
    while lo < hi {
        let mid = (lo + hi) / 2;
        if key <= bounds[mid] {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    lo
}
pub(crate) unsafe fn sift_rs_colb_range_of_key(gr: &ColRangesC, key: i64) -> c_int {
    unsafe {
        if gr.n <= 1 || gr.bound.is_null() {
            return 0;
        }
        let bounds = core::slice::from_raw_parts(gr.bound, (gr.n - 1) as usize);
        range_of_key(bounds, key) as i32
    }
}
pub(crate) struct SiftRsColbRangesCutArgs<'a0> {
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) g: *mut ColRangesC,
    pub(crate) leaf: c_int,
    pub(crate) def: *const c_void,
    pub(crate) nr: c_int,
    pub(crate) sample: *const i64,
    pub(crate) nsample: u32,
    pub(crate) out_ok: &'a0 mut bool,
}
pub(crate) unsafe fn sift_rs_colb_ranges_cut(
    SiftRsColbRangesCutArgs {
        cx,
        g,
        leaf,
        def,
        nr,
        sample,
        nsample,
        out_ok,
    }: SiftRsColbRangesCutArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nr_u = nr.max(1) as usize;
        let (bp, sp) = alloc_range_arrays(cx, nr_u)?;
        let s_slice = opt_slice(sample, nsample as usize);
        let mut n = 0usize;
        if !s_slice.is_empty() && nr_u > 1 {
            for i in 0..(nr_u - 1) {
                let idx =
                    ((i as u64 + 1) * (nsample as u64) / (nr_u as u64)).saturating_sub(1) as usize;
                let q = s_slice[idx.min(s_slice.len() - 1)];
                if n == 0 || q > *bp.add(n - 1) {
                    *bp.add(n) = q;
                    n += 1;
                }
            }
        }
        n += 1;
        *g = ColRangesC {
            n: n as i32,
            leaf,
            def,
            bound: bp,
            single: sp,
        };
        *out_ok = n >= 3;
        Ok(())
    }
}
unsafe fn alloc_range_arrays(
    cx: *mut HostMemCtx,
    cap: usize,
) -> Result<(*mut i64, *mut bool), sift_host::SiftError> {
    unsafe {
        let bound_p = alloc_huge_in(cx, cap * core::mem::size_of::<i64>(), false)?;
        let single_p = alloc_huge_in(cx, cap, true)?;
        Ok((bound_p.cast::<i64>(), single_p.cast::<bool>()))
    }
}
#[derive(Copy, Clone)]
struct KeyRun {
    key: i64,
    count: u32,
}
pub(crate) struct SiftRsColbRangesIsolateArgs<'a0, 'a1, 'a2> {
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) g: &'a0 mut ColRangesC,
    pub(crate) leaf: c_int,
    pub(crate) def: *const c_void,
    pub(crate) nr: c_int,
    pub(crate) entries: u64,
    pub(crate) ksample: &'a1 [i64],
    pub(crate) nksample: u32,
    pub(crate) heavy_rows: u64,
    pub(crate) max_single: c_int,
    pub(crate) out_nsingle: &'a2 mut c_int,
}
pub(crate) unsafe fn sift_rs_colb_ranges_isolate(
    SiftRsColbRangesIsolateArgs {
        cx,
        g,
        leaf,
        def,
        nr,
        entries,
        ksample,
        nksample,
        heavy_rows,
        max_single,
        out_nsingle,
    }: SiftRsColbRangesIsolateArgs<'_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let samples = ksample;
        let per_key = (entries as f64) / f64::from(nksample.max(1));
        let min_count = ((heavy_rows as f64) / per_key.max(1e-9)).ceil().max(3.0) as u32;
        let mut runs: Vec<KeyRun> = Vec::new();
        let mut i = 0usize;
        while i < samples.len() {
            let mut j = i;
            let k = samples[i];
            while j < samples.len() && samples[j] == k {
                j += 1;
            }
            runs.push(KeyRun {
                key: k,
                count: (j - i) as u32,
            });
            i = j;
        }
        sift_host::sort::sort_unstable_by(&mut runs[..], &mut |a, b| {
            b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key))
        });
        let max_s = max_single.max(0) as usize;
        let mut nsingle = 0usize;
        while nsingle < runs.len()
            && nsingle < max_s
            && runs[nsingle].count >= min_count
            && runs[nsingle].key > i64::MIN
        {
            nsingle += 1;
        }
        let mut tail = 0u64;
        for r in &runs[nsingle..] {
            tail += u64::from(r.count);
        }
        sift_host::sort::sort_unstable_by_key(&mut runs[..nsingle], |r| r.key);
        sift_host::sort::sort_unstable_by_key(&mut runs[nsingle..], |r| r.key);
        let cap = (nr.max(1) as usize) + 2 * nsingle + 2;
        let (bp, sp) = alloc_range_arrays(cx, cap)?;
        let mut n = 0usize;
        let mut bound_add = |val: i64, is_single: bool| {
            if n > 0 && val <= *bp.add(n - 1) {
                return;
            }
            *bp.add(n) = val;
            *sp.add(n) = is_single;
            n += 1;
        };
        let denom = (nr - 2 * (nsingle as i32)).max(1) as f64;
        let target = (tail as f64) / denom;
        let (mut h, mut taken, mut emitted) = (0usize, 0u64, 0usize);
        let nrun = runs.len();
        for idx in nsingle..=nrun {
            while h < nsingle && (idx == nrun || runs[h].key < runs[idx].key) {
                bound_add(runs[h].key - 1, false);
                bound_add(runs[h].key, true);
                h += 1;
            }
            if idx == nrun {
                break;
            }
            taken += u64::from(runs[idx].count);
            if (taken as f64) >= target * ((emitted + 1) as f64) {
                bound_add(runs[idx].key, false);
                emitted += 1;
            }
        }
        n += 1;
        *g = ColRangesC {
            n: n as i32,
            leaf,
            def,
            bound: bp,
            single: sp,
        };
        *out_nsingle = nsingle as i32;
        Ok(())
    }
}
pub unsafe fn sift_rs_colb_publish(
    index: *mut sift_abi::HostRel,
    segs: *mut SiftSegEntry,
    nsegs: c_int,
    stamped: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if nsegs <= 0 || segs.is_null() {
            return Ok(());
        }
        let slice = core::slice::from_raw_parts_mut(segs, nsegs as usize);
        sift_host::sort::sort_unstable_by(&mut slice[..], &mut |a, b| {
            a.sb_lo
                .cmp(&b.sb_lo)
                .then_with(|| a.seg_gen.cmp(&b.seg_gen))
        });
        sift_r3_bld_publish_dir(index, segs, nsegs, stamped)
    }
}
pub unsafe fn sift_rs_colb_init_meta(
    index: *mut sift_abi::HostRel,
    is_empty: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_bld_init_meta(index, is_empty) }
}
pub(crate) unsafe fn sift_rs_bld_count_text(n: u64, buf: *mut c_char, cap: usize) {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 3 + 1);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(b',');
        }
        out.push(b);
    }
    let copy_n = out.len().min(cap.saturating_sub(1));
    if !buf.is_null() && cap > 0 {
        unsafe {
            ptr::copy_nonoverlapping(out.as_ptr(), buf.cast::<u8>(), copy_n);
            *buf.add(copy_n) = 0;
        }
    }
}
pub(crate) unsafe fn sift_rs_col_volatile_name(name: *const c_char) -> bool {
    if name.is_null() {
        return false;
    }
    let lower = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .to_ascii_lowercase();
    const EXACT: &[&str] = &["version", "likes", "views", "hits", "counter", "count"];
    const SUFFIX: &[&str] = &[
        "updated_at",
        "updated_on",
        "modified_at",
        "modified_on",
        "touched_at",
        "synced_at",
        "checked_at",
        "_count",
        "_counter",
        "_version",
    ];
    EXACT.iter().any(|&e| lower == e) || SUFFIX.iter().any(|&s| lower.ends_with(s))
}
