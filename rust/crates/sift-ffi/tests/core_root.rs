#[cfg(feature = "host-pg")]
#[path = "common/frame.rs"]
mod frame;
#[cfg(feature = "host-pg")]
#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf};
use sift_pg_runtime::root::extent::{ReleaseExtents, SiftExtVec, SiftExtent};
use sift_pg_runtime::root::filter::{
    FilterRows, sift_filter_add_page, sift_filter_block, sift_filter_create, sift_filter_sb,
};
use sift_pg_runtime::root::format_ux::sift_rs_span_fail_msg;
use sift_pg_runtime::root::format_ux::{
    SiftUxOp, sift_fmt_bytes, sift_fmt_count, sift_fmt_duration, sift_fmt_ratio, sift_fmt_size_summary,
    sift_ux_build_line, sift_ux_check_line, sift_ux_maintain_line, sift_ux_should_emit_build,
    sift_ux_should_emit_timing, sift_ux_upgrade_line, sift_ux_vacuum_line,
};
use sift_pg_runtime::root::range::{
    SIFT_BOUND_BYTES, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SiftBound, SiftComp, SiftRange, sift_bound_clear,
    sift_bound_cmp, sift_bound_depth, sift_bound_pack, sift_bound_prefix_next, sift_bound_push_key_i64,
    sift_bound_push_key_null, sift_bound_push_tid, sift_bound_unpack, sift_prefix_range, sift_range_apart,
    sift_range_contains, sift_range_overlap,
};
use sift_pg_runtime::root::tidbridge::{
    BridgeBuilder, SIFT_TBR_HAS_ROWLOC, SIFT_TBR_HAS_SCORES, SiftTidProbe, SiftTidRowLoc, sift_tidbridge_add_rowloc,
    sift_tidbridge_add_score, sift_tidbridge_add_tid, sift_tidbridge_bytes, sift_tidbridge_create,
    sift_tidbridge_reset,
};
use sift_pg_runtime::root::tidbridge_probe::{
    sift_tidbridge_block_mask, sift_tidbridge_finalize, sift_tidbridge_from_docids, sift_tidbridge_granule_may_match,
    sift_tidbridge_probe_sb, sift_tidbridge_probe_tid, sift_tidbridge_probe_vec, sift_tidbridge_rowloc,
};
use sift_pg_runtime::root::{SIFT_BLK_PAGES, SIFT_OFFMASK_WORDS};

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
static MyProcPid: i32 = 1;

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
extern "C" fn sift_host_interrupt_pending() -> bool {
    false
}

#[cfg(feature = "host-pg")]
#[unsafe(no_mangle)]
extern "C" fn sift_host_check_interrupts(_: *mut SiftErrBuf) -> sift_abi::SiftStatus {
    sift_abi::SiftStatus::Ok
}

/// # Safety
/// Test-only C-ABI allocator stub matching `sift_host_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_alloc(
    _cx: *mut HostMemCtx,
    _tracker: *mut HostMemTracker,
    bytes: usize,
    align: usize,
    zero: bool,
    _err: *mut SiftErrBuf,
) -> *mut c_void {
    let a = align.max(16);
    let total = bytes.saturating_add(a);
    let layout = Layout::from_size_align(total, a).unwrap();
    // SAFETY: valid layout.
    let raw = unsafe { if zero { alloc_zeroed(layout) } else { alloc(layout) } };
    if raw.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: store layout metadata in header.
    unsafe {
        *raw.cast::<usize>() = total;
        *raw.add(8).cast::<usize>() = a;
        raw.add(a).cast()
    }
}

/// # Safety
/// Test-only C-ABI realloc stub matching `sift_host_realloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_realloc(
    ptr_in: *mut c_void,
    tracker: *mut HostMemTracker,
    new_bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if ptr_in.is_null() {
        // SAFETY: forwards to test allocator stub.
        return unsafe { sift_host_alloc(ptr::null_mut(), tracker, new_bytes, 16, false, err) };
    }
    // SAFETY: header layout matches `sift_host_alloc`.
    let old_bytes = unsafe {
        let mut a = 16usize;
        let p = ptr_in.cast::<u8>();
        let mut base = p.sub(a);
        let stored_a = *base.add(8).cast::<usize>();
        if stored_a >= 16 && stored_a.is_power_of_two() && stored_a != a {
            a = stored_a;
            base = p.sub(a);
        }
        (*base.cast::<usize>()).saturating_sub(a)
    };
    // SAFETY: allocates replacement buffer, copies preserved bytes, and frees `ptr_in`.
    unsafe {
        let dst = sift_host_alloc(ptr::null_mut(), tracker, new_bytes, 16, false, err);
        if !dst.is_null() {
            ptr::copy_nonoverlapping(ptr_in.cast::<u8>(), dst.cast::<u8>(), old_bytes.min(new_bytes));
            sift_host_free(ptr_in);
        }
        dst
    }
}

/// # Safety
/// Test-only C-ABI free stub matching `sift_host_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr_in: *mut c_void) {
    if ptr_in.is_null() {
        return;
    }
    // SAFETY: header layout matches `sift_host_alloc`.
    unsafe {
        let mut a = 16usize;
        let p = ptr_in.cast::<u8>();
        let mut base = p.sub(a);
        let stored_a = *base.add(8).cast::<usize>();
        if stored_a >= 16 && stored_a.is_power_of_two() && stored_a != a {
            a = stored_a;
            base = p.sub(a);
        }
        let total = *base.cast::<usize>();
        let layout = Layout::from_size_align(total, a).unwrap();
        dealloc(base, layout);
    }
}

fn cbuf_str(buf: &[c_char]) -> &str {
    // SAFETY: formatter always NUL-terminates non-empty buffers.
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap()
}

#[test]
fn extent_vec_add_append_drain() {
    let mut v = SiftExtVec { ext: ptr::null_mut(), n: 0, cap: 0 };
    for i in 0..20u32 {
        let e = SiftExtent { start: i * 10, nblocks: 5 };
        // SAFETY: valid pointers.
        v.release_list().append(&[e]).unwrap();
    }
    assert_eq!(v.n, 20);
    assert!(v.cap >= 20);

    let mut dst: *mut SiftExtent = ptr::null_mut();
    let mut ndst = 0i32;
    // SAFETY: valid pointers.
    unsafe { ReleaseExtents::from_raw(&mut dst, &mut ndst).unwrap().drain(v.release_list()).unwrap() };
    assert_eq!(v.n, 0);
    assert_eq!(ndst, 20);

    let extra = [SiftExtent { start: 999, nblocks: 3 }];
    // SAFETY: valid pointers.
    unsafe { ReleaseExtents::from_raw(&mut dst, &mut ndst).unwrap().append(&extra).unwrap() };
    assert_eq!(ndst, 21);
    // SAFETY: `dst` holds 21 extents.
    let slice = unsafe { core::slice::from_raw_parts(dst, 21) };
    assert_eq!(slice[0].start, 0);
    assert_eq!(slice[19].start, 190);
    assert_eq!(slice[20].start, 999);
    // SAFETY: free test allocations.
    unsafe {
        sift_host_free(v.ext.cast());
        sift_host_free(dst.cast());
    }
}

#[test]
fn format_ux_quantities_and_lines() {
    let mut buf: [c_char; 256] = [0; 256];
    // SAFETY: valid writable buffer.
    unsafe {
        sift_fmt_duration(buf.as_mut_ptr(), buf.len(), 500);
        assert_eq!(cbuf_str(&buf), "1 ms");
        sift_fmt_duration(buf.as_mut_ptr(), buf.len(), 3_420_000);
        assert_eq!(cbuf_str(&buf), "3.42 s");
        sift_fmt_duration(buf.as_mut_ptr(), buf.len(), 134_500_000);
        assert_eq!(cbuf_str(&buf), "2m 14.5s");
        sift_fmt_bytes(buf.as_mut_ptr(), buf.len(), 512);
        assert_eq!(cbuf_str(&buf), "512 B");
        sift_fmt_bytes(buf.as_mut_ptr(), buf.len(), 64 * 1024);
        assert_eq!(cbuf_str(&buf), "64.0 KB");
        sift_fmt_bytes(buf.as_mut_ptr(), buf.len(), 0);
        assert_eq!(cbuf_str(&buf), "0 B");
        sift_fmt_bytes(buf.as_mut_ptr(), buf.len(), 1023);
        assert_eq!(cbuf_str(&buf), "1023 B");
        sift_fmt_bytes(buf.as_mut_ptr(), buf.len(), 1024);
        assert_eq!(cbuf_str(&buf), "1.0 KB");
        sift_fmt_bytes(buf.as_mut_ptr(), buf.len(), u64::MAX);
        assert_eq!(cbuf_str(&buf), "17179869184.00 GB");
        sift_fmt_count(buf.as_mut_ptr(), buf.len(), 1_000_000);
        assert_eq!(cbuf_str(&buf), "1,000,000");
        sift_fmt_count(buf.as_mut_ptr(), 8, 1_234_567_890);
        assert_eq!(cbuf_str(&buf[..8]), "1,234,5");
        sift_fmt_bytes(buf.as_mut_ptr(), 1, 5);
        assert_eq!(buf[0], 0);
        sift_fmt_ratio(buf.as_mut_ptr(), buf.len(), 128 * 1024, 32 * 1024);
        assert_eq!(cbuf_str(&buf), "4.0x vs heap");
        sift_fmt_ratio(buf.as_mut_ptr(), buf.len(), 4096, 100);
        assert_eq!(cbuf_str(&buf), "");
        sift_fmt_ratio(buf.as_mut_ptr(), buf.len(), 1 << 30, 0);
        assert_eq!(cbuf_str(&buf), "");
        sift_fmt_size_summary(buf.as_mut_ptr(), buf.len(), 1024, 100, 0);
        assert_eq!(cbuf_str(&buf), "1.0 KB, 10.2 B/row");
        sift_fmt_size_summary(buf.as_mut_ptr(), buf.len(), 8192, 0, 0);
        assert_eq!(cbuf_str(&buf), "8.0 KB");
    }
    assert!(sift_ux_should_emit_build(2_000_000, 1, false, false));
    assert!(sift_ux_should_emit_build(4_000, 10_000, false, false));
    assert!(sift_ux_should_emit_build(4_000, 10, true, false));
    assert!(sift_ux_should_emit_build(4_000, 10, false, true));
    assert!(!sift_ux_should_emit_build(100, 10, false, false));
    assert!(!sift_ux_should_emit_timing(99_999));
    assert!(sift_ux_should_emit_timing(1_000_000));

    let op = SiftUxOp {
        am: c"sift_col".as_ptr(),
        name: c"idx".as_ptr(),
        noun: ptr::null(),
        extra: c"Format 2.0".as_ptr(),
        format_before: ptr::null(),
        format_after: c"2.0".as_ptr(),
        elapsed_us: 412_000,
        rows: 1000,
        dead_rows: 50,
        parts_before: 4,
        parts_after: 2,
        granules: 10,
        bytes_before: 4096,
        bytes: 2048,
        heap_bytes: 0,
        pages_before: 8,
        pages_after: 4,
        shrink_deferred: ptr::null(),
        free_blocks: 0,
    };
    // SAFETY: valid buffer and `op`.
    unsafe {
        sift_ux_build_line(buf.as_mut_ptr(), buf.len(), &op);
        assert!(cbuf_str(&buf).contains("sift_col \"idx\": built 1,000 rows"));
        sift_ux_vacuum_line(buf.as_mut_ptr(), buf.len(), &op);
        assert!(cbuf_str(&buf).contains("removed 50 dead rows"));
        sift_ux_maintain_line(buf.as_mut_ptr(), buf.len(), &op);
        assert!(cbuf_str(&buf).contains("compacted 4->2 parts"));
        sift_ux_check_line(buf.as_mut_ptr(), buf.len(), &op);
        assert!(cbuf_str(&buf).contains("1,000 rows verified"));
    }
    let up = SiftUxOp { format_before: c"1.x".as_ptr(), ..op };
    // SAFETY: valid buffer and `up`.
    unsafe {
        sift_ux_upgrade_line(buf.as_mut_ptr(), buf.len(), &up);
        assert!(cbuf_str(&buf).contains("upgraded Format 1.x -> 2.0"));
    }
}

#[test]
fn range_bounds_and_weighted_interval_scheduling() {
    let mut a = SiftBound { len: 0, ncomp: 0, bytes: [0; 38] };
    let mut b = a;
    // SAFETY: valid pointers.
    unsafe {
        sift_bound_clear(&mut a);
        assert!(a.push_key_i64(-5, 0));
        assert!(sift_bound_push_key_null(&mut a, SIFT_KEY_NULLS_FIRST));
        assert!(sift_bound_push_tid(&mut a, 42));
        assert!(a.set_tid(77));

        let mut packed = [0u8; SIFT_BOUND_BYTES];
        sift_bound_pack(&a, packed.as_mut_ptr());
        assert!(sift_bound_unpack(packed.as_ptr(), &mut b));
        assert_eq!(sift_bound_cmp(&a, &b), 0);
        assert_eq!(sift_bound_depth(Some(&a), Some(&b)), 2);

        assert_eq!(b.comp(0), (SiftComp::Value, -5));
        assert_eq!(b.comp(1).0, SiftComp::Null);
        assert_eq!(b.tid(), Some(77));

        let mut pref = SiftBound { len: 0, ncomp: 0, bytes: [0; 38] };
        assert!(sift_bound_push_key_null(&mut pref, SIFT_KEY_NULLS_FIRST));
        let mut next = pref;
        assert!(sift_bound_prefix_next(&pref, &mut next));
        assert!(sift_bound_cmp(&pref, &next) < 0);

        let mut p2 = SiftBound { len: 0, ncomp: 0, bytes: [0; 38] };
        assert!(sift_bound_push_key_i64(&mut p2, 10, SIFT_KEY_DESC));
        let mut pr = SiftRange { lo: p2, hi: p2 };
        sift_prefix_range(&p2, 2, &mut pr);
        assert!(sift_range_contains(Some(&pr), Some(&pr.lo)));
        assert!(sift_range_overlap(Some(&pr), Some(&pr)));
    }

    let make_b = |v: i64| {
        let mut x = SiftBound { len: 0, ncomp: 0, bytes: [0; 38] };
        x.push_key_i64(v, 0);
        x
    };
    let ranges = [
        SiftRange { lo: make_b(1), hi: make_b(3) },
        SiftRange { lo: make_b(2), hi: make_b(5) },
        SiftRange { lo: make_b(4), hi: make_b(6) },
    ];
    let weights = [10u64, 15, 10];
    let mut out = [0u32; 3];
    // SAFETY: valid slices.
    let n = unsafe { sift_range_apart(ranges.as_ptr(), weights.as_ptr(), 3, out.as_mut_ptr()) };
    assert_eq!(n, 2);
    assert_eq!(&out[..2], &[0, 2]);
}

#[test]
fn span_fail_message_and_filter_and_tidbridge() {
    let msg = sift_rs_span_fail_msg(Some("u32"), 4, 2);
    assert_eq!(CStr::from_bytes_until_nul(&msg).unwrap(), c"corrupt data: a read of u32 needs 4 bytes, 2 are left");

    // SAFETY: valid test allocator.
    unsafe {
        let f = sift_filter_create(ptr::null_mut());
        let mut offmask = [0u64; SIFT_OFFMASK_WORDS];
        offmask[0] = (1u64 << 0) | (1u64 << 5);
        sift_filter_add_page(f, 3, offmask.as_ptr());
        let view = FilterRows::borrow(&*f);
        assert!(view.has((3u64 << 16) | 1));
        assert!(view.has((3u64 << 16) | 6));
        assert!(!view.has((3u64 << 16) | 2));
        let fs = sift_filter_sb(f, 0);
        assert!(!fs.is_null());
        let mut blk_out = [[0u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
        sift_filter_block(f, fs, 0, blk_out.as_mut_ptr());
        assert_eq!(blk_out[3][0], offmask[0]);
        sift_host_free((*f).sb.cast());
        sift_host_free((*f).row.cast());
        sift_host_free(f.cast());
    }

    // SAFETY: valid test allocator.
    unsafe {
        let br = sift_tidbridge_create(ptr::null_mut(), 1024 * 1024, SIFT_TBR_HAS_SCORES | SIFT_TBR_HAS_ROWLOC);
        let k1 = (5u64 << 16) | 3;
        let k2 = (5u64 << 16) | 19;
        let loc1 = SiftTidRowLoc { local_g: 7, part_slot: 2, row_ord: 11 };
        sift_tidbridge_add_score(br, k1, 1.5);
        sift_tidbridge_add_rowloc(br, k1, loc1);
        sift_tidbridge_add_score(br, k2, 2.25);
        assert!(sift_tidbridge_bytes(br) > 0);
        sift_tidbridge_finalize(br);

        let mut sc = 0.0f32;
        assert_eq!(sift_tidbridge_probe_tid(br, k1, &mut sc), SiftTidProbe::Exact);
        assert_eq!(sc, 1.5);
        let mut got_loc = SiftTidRowLoc::default();
        assert!(sift_tidbridge_rowloc(br, k1, &mut got_loc));
        assert_eq!(got_loc, loc1);
        assert_eq!(sift_tidbridge_probe_tid(br, (5u64 << 16) | 4, ptr::null_mut()), SiftTidProbe::No);

        let sb = sift_tidbridge_probe_sb(br, 0);
        assert!(!sb.is_null());
        let mut blk_out = [[0u64; SIFT_OFFMASK_WORDS]; SIFT_BLK_PAGES];
        let mut lossy = 0u64;
        let active = sift_tidbridge_block_mask(br, sb, 0, blk_out.as_mut_ptr(), &mut lossy);
        assert_eq!(active, 1u64 << 5);
        assert_eq!(lossy, 0);

        let tids = [k1, (5u64 << 16) | 4, k2];
        let mut live_out = [0u64; 1];
        let mut scores_out = [0.0f32; 3];
        let kept =
            sift_tidbridge_probe_vec(br, tids.as_ptr(), ptr::null(), 3, live_out.as_mut_ptr(), scores_out.as_mut_ptr());
        assert_eq!(kept, 2);
        assert_eq!(live_out[0], 0b101);
        assert_eq!(scores_out[0], 1.5);
        assert_eq!(scores_out[2], 2.25);
        assert!(sift_tidbridge_granule_may_match(br, k1, k2, u64::MAX));

        sift_tidbridge_reset(br);
        sift_tidbridge_add_tid(br, k1);
        let mut pm = [0u64; SIFT_OFFMASK_WORDS];
        pm[0] = 1u64 << 4;
        let br2 = sift_tidbridge_create(ptr::null_mut(), 1024 * 1024, 0);
        for block in 0..130u64 {
            sift_tidbridge_add_tid(br2, (block << 16) | 1);
        }
        for offset in 2..=20 {
            sift_tidbridge_add_tid(br2, (4u64 << 16) | offset);
        }
        let mut builder = BridgeBuilder::borrow(&mut *br2);
        builder.add_page_mask(5, &pm).unwrap();
        builder.add_page_mask(5, &pm).unwrap();
        builder.add_page_mask(130, &pm).unwrap();
        assert_eq!((*br2).ntids, 151);
        sift_tidbridge_finalize(br2);
        for block in 0..130u64 {
            assert_eq!(sift_tidbridge_probe_tid(br2, (block << 16) | 1, ptr::null_mut()), SiftTidProbe::Exact);
        }
        assert_eq!(sift_tidbridge_probe_tid(br2, (4u64 << 16) | 20, ptr::null_mut()), SiftTidProbe::Exact);
        assert_eq!(sift_tidbridge_probe_tid(br2, (5u64 << 16) | 5, ptr::null_mut()), SiftTidProbe::Exact);

        let docs = [0u64, 1, 100];
        let br3 = sift_tidbridge_from_docids(ptr::null_mut(), docs.as_ptr(), 3, 100);
        assert_eq!(sift_tidbridge_probe_tid(br3, (1u64 << 16) | 1, ptr::null_mut()), SiftTidProbe::Exact);
        for b in [br, br2, br3] {
            sift_host_free((*b).sbs.cast());
            sift_host_free((*b).pages.cast());
            sift_host_free((*b).array_pool.cast());
            sift_host_free((*b).bm_pool.cast());
            sift_host_free((*b).scores.cast());
            sift_host_free((*b).rowlocs.cast());
            sift_host_free((*b).pblk.cast());
            sift_host_free((*b).pending.cast());
            sift_host_free((*b).sb_map.key.cast());
            sift_host_free((*b).sb_map.val.cast());
            sift_host_free((*b).page_map.key.cast());
            sift_host_free((*b).page_map.val.cast());
            sift_host_free(b.cast());
        }
    }
}

#[cfg(feature = "host-pg")]
#[test]
fn pg_only_pure_algorithms() {
    use sift_pg_runtime::root::cache::limit::sift_cache_auto_cap_kb;
    use sift_pg_runtime::root::col::cluster::{SiftClusterZone, SiftLeafClust, sift_col_leaf_clustering};
    use sift_pg_runtime::root::col::dictcache_api::sift_cdict_parsed_bytes;
    use sift_pg_runtime::root::col::sift_rs_srcfold_and_gate;
    use sift_pg_runtime::root::col::suggest::{SUGGEST_MAX_SPEC_BYTES, SuggestTree};

    assert_eq!(sift_cache_auto_cap_kb(4096, 1024 * 1024 * 1024, 100), 2621);
    assert_eq!(sift_cache_auto_cap_kb(4096, 64 * 1024 * 1024, 200), 256);
    assert_eq!(sift_cdict_parsed_bytes(100, 10), 340);

    let mut za = [
        SiftClusterZone { order: 2, lo: 10.0, hi: 15.0 },
        SiftClusterZone { order: 1, lo: 0.0, hi: 5.0 },
        SiftClusterZone { order: 3, lo: 20.0, hi: 25.0 },
    ];
    let mut lc = SiftLeafClust {
        n: 0,
        useful_pct: 0.0,
        point: 0.0,
        range: 0.0,
        ideal: 0.0,
        depth: 0.0,
        corr: 0.0,
        has_range: false,
        has_corr: false,
        verdict: ptr::null(),
    };
    // SAFETY: valid pointers.
    unsafe { sift_col_leaf_clustering(za.as_mut_ptr(), 3, 0, 0.1, &mut lc) };
    assert_eq!(lc.n, 3);
    assert!(lc.has_range);
    assert!(lc.has_corr);
    assert!((lc.corr - 1.0).abs() < 1e-9);

    let mut tree = SuggestTree::new(0, 0);
    for _ in 0..10 {
        let r = tree.begin_doc(true);
        let k = tree.kid_find(r, "id", false);
        tree.record_hit(k, 3, 0, "42");
    }
    assert_eq!(tree.emit_spec("doc", SUGGEST_MAX_SPEC_BYTES), "doc.id int4");

    let mut mask = [u64::MAX, 0x3Fu64];
    let gate = [0b1011u64, 0u64];
    assert_eq!(sift_rs_srcfold_and_gate(&mut mask, &gate), 3);
    assert_eq!(mask, gate);
}
