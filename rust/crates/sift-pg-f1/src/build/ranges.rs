use crate::bm25::SiftSegEntry;
use crate::build::{ColRangesC, sift_r3_bld_init_meta, sift_r3_bld_publish_dir};
use crate::common::alloc_huge_in;
use crate::guard::opt_slice;
use core::ffi::{CStr, c_char, c_int, c_void};
use sift_abi::HostMemCtx;
pub use sift_f1_col::key_ranges::range_of_key;
pub(crate) unsafe fn sift_rs_colb_range_of_key(gr: &ColRangesC, key: i64) -> c_int {
    unsafe {
        if gr.n <= 1 || gr.bound.is_null() {
            return 0;
        }
        let bounds = crate::guard::opt_slice(gr.bound, (gr.n - 1).max(0) as usize);
        range_of_key(bounds, key) as i32
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_colb_ranges_cut(
    cx: *mut HostMemCtx,
    g: *mut ColRangesC,
    leaf: c_int,
    def: *const c_void,
    nr: c_int,
    sample: *const i64,
    nsample: u32,
    out_ok: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nr_u = nr.max(1) as usize;
        let (bp, sp) = alloc_range_arrays(cx, nr_u)?;
        let s_slice = opt_slice(sample, nsample as usize);
        let bounds = sift_f1_col::key_ranges::cut_ranges(nr_u, s_slice);
        crate::guard::write_slice(bp, &bounds);
        let n = bounds.len() + 1;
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_colb_ranges_isolate(
    cx: *mut HostMemCtx,
    g: &mut ColRangesC,
    leaf: c_int,
    def: *const c_void,
    nr: c_int,
    entries: u64,
    ksample: &[i64],
    nksample: u32,
    heavy_rows: u64,
    max_single: c_int,
    out_nsingle: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let iso = sift_f1_col::key_ranges::isolate_ranges(
            nr, entries, ksample, nksample, heavy_rows, max_single,
        );
        let cap = (nr.max(1) as usize) + 2 * iso.nsingle + 2;
        let (bp, sp) = alloc_range_arrays(cx, cap)?;
        crate::guard::write_slice(bp, &iso.bounds);
        crate::guard::write_slice(sp, &iso.single);
        *g = ColRangesC {
            n: (iso.bounds.len() + 1) as i32,
            leaf,
            def,
            bound: bp,
            single: sp,
        };
        *out_nsingle = iso.nsingle as i32;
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
        let slice = crate::guard::opt_slice_mut(segs, nsegs.max(0) as usize);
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
            sift_pg_base::guard::copy_opt(out.as_ptr(), buf.cast::<u8>(), copy_n);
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
