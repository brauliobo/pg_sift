//! Pure-Rust build range cutting, segment sorting, and string formatters
//! (`src/col/f1/build/{ranges,publish,scope,choices}.c` pure core).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::flip1_bm25::SiftSegEntry;
use crate::r3_f1_bm_ffi::alloc_huge_in;
use crate::r3_f1_bm_ffi::build::{ColRangesC, sift_r3_bld_init_meta, sift_r3_bld_publish_dir};

#[inline]
pub fn range_of_key(bounds: &[i64], key: i64) -> usize {
    let mut lo = 0usize;
    let mut hi = bounds.len();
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

/// # Safety
/// `g` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_range_of_key(g: *const ColRangesC, key: i64) -> c_int {
    // SAFETY: `g` is valid and `g.bound` has `(g.n - 1).max(0)` elements.
    let gr = unsafe { &*g };
    if gr.n <= 1 || gr.bound.is_null() {
        return 0;
    }
    // SAFETY: `gr.bound` has `gr.n - 1` initialized bounds.
    let bounds = unsafe { core::slice::from_raw_parts(gr.bound, (gr.n - 1) as usize) };
    range_of_key(bounds, key) as c_int
}

/// # Safety
/// `cx`, `g`, `def`, `sample`, `out_ok`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_ranges_cut(
    cx: *mut HostMemCtx,
    g: *mut ColRangesC,
    leaf: c_int,
    def: *const c_void,
    nr: c_int,
    sample: *const i64,
    nsample: u32,
    out_ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        let nr_u = nr.max(1) as usize;
        // SAFETY: allocates range bound and single-flag arrays in `cx`.
        let (bp, sp) = unsafe { alloc_range_arrays(cx, nr_u)? };
        // SAFETY: `sample` has `nsample` sorted entries.
        // SAFETY: caller guarantees `sample` holds `nsample as usize` readable elements when non-null.
        let s_slice = unsafe { crate::guard::opt_slice(sample, nsample as usize) };
        let mut n = 0usize;
        if !s_slice.is_empty() && nr_u > 1 {
            for i in 0..(nr_u - 1) {
                let idx =
                    ((i as u64 + 1) * (nsample as u64) / (nr_u as u64)).saturating_sub(1) as usize;
                let q = s_slice[idx.min(s_slice.len() - 1)];
                // SAFETY: `bp.add` is valid and within bounds per caller contract.
                if n == 0 || q > unsafe { *bp.add(n - 1) } {
                    // SAFETY: `n < nr_u`.
                    unsafe { *bp.add(n) = q };
                    n += 1;
                }
            }
        }
        n += 1;
        // SAFETY: `g` and `out_ok` are valid.
        unsafe {
            *g = ColRangesC {
                n: n as c_int,
                leaf,
                def,
                bound: bp,
                single: sp,
            };
            *out_ok = n >= 3;
        }
        Ok(())
    })
}

unsafe fn alloc_range_arrays(
    cx: *mut HostMemCtx,
    cap: usize,
) -> Result<(*mut i64, *mut bool), sift_host::SiftError> {
    // SAFETY: allocates bound and single-key arrays in `cx`.
    let bound_p = unsafe { alloc_huge_in(cx, cap * core::mem::size_of::<i64>(), false)? };
    // SAFETY: allocates zeroed single-key flags in `cx`.
    let single_p = unsafe { alloc_huge_in(cx, cap, true)? };
    Ok((bound_p.cast::<i64>(), single_p.cast::<bool>()))
}

#[derive(Copy, Clone)]
struct KeyRun {
    key: i64,
    count: u32,
}

/// # Safety
/// `cx`, `g`, `def`, `ksample`, `out_nsingle`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_ranges_isolate(
    cx: *mut HostMemCtx,
    g: *mut ColRangesC,
    leaf: c_int,
    def: *const c_void,
    nr: c_int,
    entries: u64,
    ksample: *const i64,
    nksample: u32,
    heavy_rows: u64,
    max_single: c_int,
    out_nsingle: *mut c_int,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: caller guarantees `ksample` holds `nksample as usize` readable elements when non-null.
        let samples = unsafe { crate::guard::opt_slice(ksample, nksample as usize) };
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

        runs.sort_unstable_by(|a, b| b.count.cmp(&a.count).then_with(|| a.key.cmp(&b.key)));
        let max_s = max_single.max(0) as usize;
        let mut nsingle = 0usize;
        while nsingle < runs.len()
            && nsingle < max_s
            && runs[nsingle].count >= min_count
            && runs[nsingle].key > i64::MIN
        {
            nsingle += 1;
        }
        let mut tail: u64 = 0;
        for r in &runs[nsingle..] {
            tail += u64::from(r.count);
        }
        runs[..nsingle].sort_unstable_by_key(|r| r.key);
        runs[nsingle..].sort_unstable_by_key(|r| r.key);

        let cap = (nr.max(1) as usize) + 2 * nsingle + 2;
        // SAFETY: allocates range bound and single-flag arrays in `cx`.
        let (bp, sp) = unsafe { alloc_range_arrays(cx, cap)? };
        let mut n = 0usize;

        let mut bound_add = |val: i64, is_single: bool| {
            // SAFETY: `n < cap`.
            if n > 0 && val <= unsafe { *bp.add(n - 1) } {
                return;
            }
            // SAFETY: `n < cap`.
            unsafe {
                *bp.add(n) = val;
                *sp.add(n) = is_single;
            }
            n += 1;
        };

        let denom = (nr - 2 * (nsingle as c_int)).max(1) as f64;
        let target = (tail as f64) / denom;
        let mut h = 0usize;
        let mut taken = 0u64;
        let mut emitted = 0usize;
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

        // SAFETY: `g` and `out_nsingle` are valid.
        unsafe {
            *g = ColRangesC {
                n: n as c_int,
                leaf,
                def,
                bound: bp,
                single: sp,
            };
            *out_nsingle = nsingle as c_int;
        }
        Ok(())
    })
}

/// Sorts segments by `(sb_lo, seg_gen)` and publishes them to the directory.
///
/// # Safety
/// `index`, `segs`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_publish(
    index: *mut c_void,
    segs: *mut SiftSegEntry,
    nsegs: c_int,
    stamped: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        if nsegs <= 0 || segs.is_null() {
            return Ok(());
        }
        // SAFETY: `segs` has `nsegs` valid `SiftSegEntry` elements.
        let slice = unsafe { core::slice::from_raw_parts_mut(segs, nsegs as usize) };
        slice.sort_unstable_by(|a, b| {
            a.sb_lo
                .cmp(&b.sb_lo)
                .then_with(|| a.seg_gen.cmp(&b.seg_gen))
        });
        // SAFETY: sets `SIFT_SEG_ROOTS_NOW`, optional xstamp, and updates directory.
        crate::guard::host_try(|heb| unsafe {
            sift_r3_bld_publish_dir(index, segs, nsegs, stamped, heb)
        })
    })
}

/// # Safety
/// `index`, `eb` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_colb_init_meta(
    index: *mut c_void,
    is_empty: bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(eb, {
        // SAFETY: initializes metapage on `index`.
        crate::guard::host_try(|heb| unsafe { sift_r3_bld_init_meta(index, is_empty, heb) })
    })
}

/// Pure helper: formats `2291000` as `"2,291,000"` into caller buffer.
///
/// # Safety
/// `buf` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bld_count_text(n: u64, buf: *mut c_char, cap: usize) {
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
        // SAFETY: `buf` has capacity `cap`.
        unsafe {
            ptr::copy_nonoverlapping(out.as_ptr(), buf.cast::<u8>(), copy_n);
            *buf.add(copy_n) = 0;
        }
    }
}

/// Pure helper: whether a column name looks frequently updated (inhibits HOT updates).
///
/// # Safety
/// `name` must be valid per the C-ABI contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_volatile_name(name: *const c_char) -> bool {
    if name.is_null() {
        return false;
    }
    // SAFETY: `name` is a NUL-terminated C string.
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
