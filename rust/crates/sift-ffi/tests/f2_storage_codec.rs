use core::ffi::{CStr, c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc, realloc};

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_f2_wire::key_marks::{SIFT_KEY_COLS_MAX, SiftKeyCol, SiftKeyKind, SiftKeySpec};
use sift_pg_f2_storage::storage::cube::core::{
    SiftScopeListMeasuresC, SiftScopeMapMeasureC, SiftScopeMapMeasuresC, sift_dset_filter_pick,
};
use sift_pg_f2_storage::storage::cube::fit::{SiftTimeStrideC, sift_tstride_build};
use sift_pg_f2_storage::storage::meta::aux_budget::{
    SiftAuxBudget, sift_aux_begin, sift_aux_bloom_ok, sift_aux_charge, sift_aux_col_stats,
    sift_aux_kll_k, sift_aux_marks, sift_aux_skip_budget, sift_aux_trigram_ok,
};
use sift_pg_f2_storage::storage::meta::daymask::{
    SiftDayColIn, SiftDaymaskC, sift_daymask_add_granule, sift_daymask_begin, sift_daymask_concat,
    sift_daymask_finish, sift_daymask_open, sift_daymask_overlaps, sift_daymask_verify,
};
use sift_pg_f2_storage::storage::meta::key_enc::{
    SiftKeyValC, sift_key_enc_tuple, sift_key_enc_val, sift_key_spec_valid, sift_key_tuple_cmp,
    sift_key_val_cmp, sift_key_val_encodable,
};
use sift_pg_f2_storage::storage::meta::key_marks::{
    SiftKeyMarksC, sift_key_marks_add, sift_key_marks_add_sub, sift_key_marks_aux_bytes,
    sift_key_marks_begin, sift_key_marks_enable_subgran, sift_key_marks_finish,
    sift_key_marks_open, sift_key_marks_verify,
};
use sift_pg_f2_storage::storage::meta::key_plan::{
    SiftKeyPlanC, SiftKeyPredC, sift_key_plan_build,
};
use sift_pg_f2_storage::storage::meta::key_plan_probe::{
    sift_key_marks_spans, sift_key_plan_overlaps,
};
use sift_pg_f2_storage::storage::meta::lazy::sift_lf_count;
use sift_pg_f2_storage::storage::meta::mstats::{
    SiftMStatsC, SiftMStatsMcv, SiftMStatsNdv, sift_mstats_col_get, sift_mstats_col_hist,
    sift_mstats_col_mcvs, sift_mstats_col_ndv, sift_mstats_hash_i64, sift_mstats_ndv_estimate,
    sift_mstats_open,
};
use sift_pg_f2_storage::storage::meta::mstats_build::{
    sift_mstats_add_int, sift_mstats_add_joint_hashes, sift_mstats_add_str, sift_mstats_begin,
    sift_mstats_finish, sift_mstats_merge,
};
use sift_pg_f2_storage::storage::meta::stats::{
    PredicateShape, SiftColStatsC, predicate_prior, sift_col_stats_begin,
    sift_col_stats_bytes_per_row, sift_col_stats_finish, sift_col_stats_get,
    sift_col_stats_granule, sift_col_stats_ndv, sift_col_stats_nulls, sift_col_stats_open,
    sift_col_stats_pass_prior, sift_ndv_add_i64,
};
use sift_pg_f2_storage::storage::meta::ttl::{
    SIFT_TTL_EXPIRED, SIFT_TTL_KEEP, SIFT_TTL_PARTIAL, SiftPartDescC, sift_ttl_classify,
    sift_ttl_plan, sift_ttl_plan_free,
};
use sift_pg_f2_storage::storage::meta::ux::{
    SiftF2Census, SiftF2Choices, SiftF2Codecs, SiftF2TableFacts, sift_f2_ux_build_extra,
    sift_f2_ux_choices, sift_f2_ux_chose, sift_f2_ux_log_due, sift_f2_ux_table_vacuum_line,
};
use sift_pg_f2_storage::storage::tier::core::{
    SiftTierErrC, SiftTierPlanRangeC, SiftTierRawRangeC, sift_tier_crc32c_extend,
    sift_tier_plan_ranges,
};
use sift_pg_f2_storage::storage::tier::obj::{
    SiftRemotePartHeaderC, SiftRemoteRangeC, SiftTierObjC, SiftTierPartSrcC, sift_tier_obj_build,
    sift_tier_obj_digest, sift_tier_obj_free, sift_tier_object_key_ver,
};
use sift_pg_f2_storage::storage::tier::obj_parse::{
    sift_tier_obj_parse_header, sift_tier_obj_parse_tail, sift_tier_ranges_cover,
};

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_budget_bytes(_budget_class: u8, _npart: i32, _nops: i32) -> usize {
    64 * 1024 * 1024
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_check_interrupts(_err: *mut SiftErrBuf) -> SiftStatus {
    SiftStatus::Ok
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
    // SAFETY: `total >= a >= 16`.
    let raw = unsafe {
        if zero {
            alloc_zeroed(layout)
        } else {
            alloc(layout)
        }
    };
    if raw.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: stores header in leading `a` bytes.
    unsafe {
        let user = raw.add(a);
        ptr::write(user.sub(16).cast::<usize>(), total);
        ptr::write(user.sub(8).cast::<usize>(), a);
        user.cast()
    }
}

/// # Safety
/// Test-only C-ABI realloc stub matching `sift_host_realloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_realloc(
    ptr_arg: *mut c_void,
    _tracker: *mut HostMemTracker,
    new_bytes: usize,
    _err: *mut SiftErrBuf,
) -> *mut c_void {
    if ptr_arg.is_null() {
        // SAFETY: delegates to `sift_host_alloc`.
        return unsafe {
            sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                new_bytes,
                16,
                false,
                ptr::null_mut(),
            )
        };
    }
    // SAFETY: `ptr_arg` was returned by `sift_host_alloc`.
    unsafe {
        let user = ptr_arg.cast::<u8>();
        let old_total = ptr::read(user.sub(16).cast::<usize>());
        let a = ptr::read(user.sub(8).cast::<usize>());
        let old_raw = user.sub(a);
        let old_layout = Layout::from_size_align(old_total, a).unwrap();
        let new_total = new_bytes.saturating_add(a);
        let new_raw = realloc(old_raw, old_layout, new_total);
        if new_raw.is_null() {
            return ptr::null_mut();
        }
        let new_user = new_raw.add(a);
        ptr::write(new_user.sub(16).cast::<usize>(), new_total);
        ptr::write(new_user.sub(8).cast::<usize>(), a);
        new_user.cast()
    }
}

/// # Safety
/// Test-only C-ABI deallocator stub matching `sift_host_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr_arg: *mut c_void) {
    if ptr_arg.is_null() {
        return;
    }
    // SAFETY: `ptr_arg` was returned by `sift_host_alloc`/`sift_host_realloc`.
    unsafe {
        let user = ptr_arg.cast::<u8>();
        let total = ptr::read(user.sub(16).cast::<usize>());
        let a = ptr::read(user.sub(8).cast::<usize>());
        let raw = user.sub(a);
        let layout = Layout::from_size_align(total, a).unwrap();
        dealloc(raw, layout);
    }
}

#[test]
fn daymask_and_key_marks_and_plan_roundtrip() {
    // Daymask roundtrip + concat + overlap
    // SAFETY: exercises C-ABI daymask lifecycle on valid stack slices.
    unsafe {
        let b1 = sift_daymask_begin(2, false);
        let vals1 = [100i64, 102, 105];
        let col1 = SiftDayColIn {
            kind: 1,
            i: vals1.as_ptr(),
            f: ptr::null(),
            s: ptr::null(),
            slen: ptr::null(),
            isnull: ptr::null(),
            tag: ptr::null(),
        };
        sift_daymask_add_granule(b1, &col1, 3);
        let mut len1 = 0u64;
        let blob1 = sift_daymask_finish(b1, &mut len1);
        assert!(!blob1.is_null());
        assert!(sift_daymask_verify(blob1, len1, 1).is_null());

        let mut dm = MaybeUninit::<SiftDaymaskC>::uninit();
        assert!(sift_daymask_open(blob1, len1, 1, dm.as_mut_ptr()).is_null());
        let dm = dm.assume_init();
        assert!(sift_daymask_overlaps(&dm, 0, 102, 102));
        assert!(!sift_daymask_overlaps(&dm, 0, 103, 104));

        let blobs = [blob1 as *const c_void, blob1 as *const c_void];
        let lens = [len1, len1];
        let mut clen = 0u64;
        let cblob = sift_daymask_concat(blobs.as_ptr(), lens.as_ptr(), 2, &mut clen);
        assert!(!cblob.is_null());
        assert!(sift_daymask_verify(cblob, clen, 2).is_null());
        sift_host_free(cblob);
        sift_host_free(blob1);
    }

    // Key encoding + marks v2 + key plan spans
    let mut spec = SiftKeySpec {
        ncols: 1,
        key_bytes: 16,
        cols: [SiftKeyCol::default(); SIFT_KEY_COLS_MAX],
    };
    spec.cols[0] = SiftKeyCol::new(SiftKeyKind::Int8, false, false);
    // SAFETY: valid spec and values.
    unsafe {
        assert!(sift_key_spec_valid(&spec));
        let v10 = SiftKeyValC {
            isnull: false,
            i: 10,
            f: 0.0,
            p: ptr::null(),
            len: 0,
        };
        let v20 = SiftKeyValC {
            isnull: false,
            i: 20,
            f: 0.0,
            p: ptr::null(),
            len: 0,
        };
        let v30 = SiftKeyValC {
            isnull: false,
            i: 30,
            f: 0.0,
            p: ptr::null(),
            len: 0,
        };
        assert!(sift_key_val_encodable(&spec.cols[0], &v10));
        assert_eq!(sift_key_val_cmp(&spec.cols[0], &v10, &v20), -1);
        assert_eq!(sift_key_tuple_cmp(&spec, &v20, &v10), 1);

        let mut buf = [0u8; 16];
        let mut trunc = false;
        assert!(sift_key_enc_val(&spec.cols[0], &v10, buf.as_mut_ptr(), 16, &mut trunc) > 0);
        assert!(!trunc);
        let mut kbuf = [0u8; 16];
        let _ = sift_key_enc_tuple(&spec, &v10, 1, kbuf.as_mut_ptr(), &mut trunc);

        let mb = sift_key_marks_begin(&spec, true);
        sift_key_marks_enable_subgran(mb, 1);
        sift_key_marks_add_sub(mb, &v10, &v20, 100, 200);
        sift_key_marks_add(mb, &v10, &v20);
        sift_key_marks_add_sub(mb, &v20, &v30, 200, 300);
        sift_key_marks_add(mb, &v20, &v30);
        let mut mlen = 0u64;
        let mblob = sift_key_marks_finish(mb, &mut mlen);
        assert!(!mblob.is_null());
        assert!(sift_key_marks_verify(mblob, mlen, &spec, 2).is_null());
        assert!(sift_key_marks_aux_bytes(mblob, mlen) < mlen);

        let mut km = MaybeUninit::<SiftKeyMarksC>::uninit();
        assert!(sift_key_marks_open(mblob, mlen, &spec, 2, km.as_mut_ptr()).is_null());
        let km = km.assume_init();

        let pred = SiftKeyPredC {
            col: 0,
            op: 1, // EQ
            nan: false,
            nvals: 1,
            vals: &v30,
        };
        let mut plan = MaybeUninit::<SiftKeyPlanC>::uninit();
        sift_key_plan_build(&spec, &pred, 1, plan.as_mut_ptr());
        let plan = plan.assume_init();
        let mut spans = [[0u32; 2]; 4];
        let nspans = sift_key_marks_spans(&km, &plan, spans.as_mut_ptr());
        assert_eq!(nspans, 1);
        assert_eq!(spans[0], [1, 2]);
        assert!(!sift_key_plan_overlaps(
            &plan,
            km.base,
            km.base.add(16),
            km.key_bytes
        ));
        sift_host_free(mblob);
    }
}

#[test]
fn stats_mstats_aux_budget_ux_and_lazy_count() {
    // SAFETY: valid C-ABI calls for stats, mstats, aux_budget, ux, and lf_count.
    unsafe {
        let sb = sift_col_stats_begin(2);
        sift_col_stats_granule(sb, 0, 100, 10, 400, 2, 1);
        sift_ndv_add_i64(sift_col_stats_ndv(sb, 0), 42);
        sift_col_stats_granule(sb, 1, 100, 0, 800, 5, 2);
        let mut slen = 0u64;
        let sblob = sift_col_stats_finish(sb, 1, &mut slen);
        let mut cs = MaybeUninit::<SiftColStatsC>::uninit();
        assert!(sift_col_stats_open(sblob, slen, 2, 1, cs.as_mut_ptr()).is_null());
        let cs = cs.assume_init();
        let st0 = sift_col_stats_get(&cs, 0);
        assert_eq!(st0.total_bytes, 400);
        assert_eq!(sift_col_stats_nulls(&cs, 0), 10);
        assert!(sift_col_stats_pass_prior(&st0, 100, 10, PredicateShape::Equality, 1) > 0.0);
        for (shape, expected) in [
            (PredicateShape::Range, 0.3),
            (PredicateShape::IsNull, 0.1),
            (PredicateShape::NotNull, 0.9),
            (PredicateShape::Substring, 0.09),
            (PredicateShape::Other, 0.5),
        ] {
            assert!((sift_col_stats_pass_prior(&st0, 100, 10, shape, 1) - expected).abs() < 1e-9);
        }
        assert!((sift_col_stats_bytes_per_row(&st0, 100) - 4.0).abs() < 1e-9);
        sift_host_free(sblob);

        let mb = sift_mstats_begin(2);
        for v in 1..=50i64 {
            sift_mstats_add_int(mb, 0, v, 2);
            sift_mstats_add_str(mb, 1, b"abc".as_ptr().cast(), 3, 1);
            sift_mstats_add_joint_hashes(mb, 0, 1, sift_mstats_hash_i64(v), 77);
        }
        let mut mlen = 0u64;
        let mblob = sift_mstats_finish(mb, 1, 100, &mut mlen);
        let mut ms = MaybeUninit::<SiftMStatsC>::uninit();
        assert!(sift_mstats_open(mblob, mlen, 2, 1, ms.as_mut_ptr()).is_null());
        let ms = ms.assume_init();
        let mc0 = sift_mstats_col_get(&ms, 0);
        assert_eq!(mc0.nonnull_rows, 100);
        let mut ndv = SiftMStatsNdv::default();
        assert!(sift_mstats_col_ndv(&ms, 0, &mut ndv));
        assert!(sift_mstats_ndv_estimate(&ndv) >= 20);
        let mut mcvs = [SiftMStatsMcv::default(); 16];
        assert!(sift_mstats_col_mcvs(&ms, 0, mcvs.as_mut_ptr(), 16) > 0);
        let mut fences = [0i64; 17];
        assert_eq!(sift_mstats_col_hist(&ms, 0, fences.as_mut_ptr()), 16);

        let mblobs = [mblob as *const c_void, mblob as *const c_void];
        let mlens = [mlen, mlen];
        let mut merged_len = 0u64;
        let merged = sift_mstats_merge(mblobs.as_ptr(), mlens.as_ptr(), 2, &mut merged_len);
        assert!(!merged.is_null());
        sift_host_free(merged);
        sift_host_free(mblob);

        let mut ab = SiftAuxBudget::default();
        sift_aux_begin(&mut ab, 10_000_000, 8_000_000, 500, 200_000, 32, 1);
        assert!(sift_aux_marks(&mut ab, 1024));
        assert!(sift_aux_col_stats(&mut ab, 512));
        assert!(sift_aux_skip_budget(&ab) > 0);
        assert_eq!(sift_aux_kll_k(&ab, 200), 200);
        assert!(sift_aux_bloom_ok(&ab, 100));
        assert!(sift_aux_trigram_ok(&ab, true, 24, false));
        assert!(sift_aux_charge(&mut ab, 256));

        let mut buf: [c_char; 256] = [0; 256];
        let census = SiftF2Census {
            parts: 4,
            granules: 120,
            codecs: SiftF2Codecs {
                constant: 2,
                delta: 5,
                packed: 0,
                inlined: 0,
                coded: 1,
            },
        };
        let extra = CStr::from_ptr(sift_f2_ux_build_extra(buf.as_mut_ptr(), buf.len(), &census))
            .to_str()
            .unwrap();
        assert_eq!(
            extra,
            "4 parts, 120 granules, codecs: 2 const, 5 delta, 1 coded"
        );
        let ch = SiftF2Choices {
            key_order: true,
            paths: false,
            scope: true,
        };
        assert!(sift_f2_ux_chose(&ch));
        assert_eq!(
            CStr::from_ptr(sift_f2_ux_choices(buf.as_mut_ptr(), buf.len(), &ch))
                .to_str()
                .unwrap(),
            "key_order, scope"
        );
        assert!(sift_f2_ux_log_due(5_000, 5));
        let tf = SiftF2TableFacts {
            name: c"t".as_ptr(),
            elapsed_us: 1_500_000,
            removed: 1000,
            batches: 1,
            live: 9000,
            dead_not_removable: 0,
            parts_before: 4,
            parts_after: 2,
            bytes_before: 4096,
            bytes_after: 2048,
        };
        let line = CStr::from_ptr(sift_f2_ux_table_vacuum_line(
            buf.as_mut_ptr(),
            buf.len(),
            &tf,
        ))
        .to_str()
        .unwrap();
        assert!(line.contains("sift_table \"t\": removed 1,000 rows (1 batch)"));

        let bits = [0b1011u64, 0b1100u64];
        assert_eq!(sift_lf_count(bits.as_ptr(), 128), 5);
    }
}

unsafe extern "C" fn mem_read_stream(arg: *mut c_void, off: u64, n: u64, dst: *mut c_void) {
    // SAFETY: `arg` points to a `&[u8]` slice backing the stream.
    let src = unsafe { &*arg.cast::<&[u8]>() };
    // SAFETY: `dst` has `n` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(src.as_ptr().add(off as usize), dst.cast::<u8>(), n as usize);
    }
}

#[test]
fn tier_obj_ttl_and_cube_helpers() {
    // SAFETY: exercises C-ABI tiering `.siftpart` v1 build/parse, TTL, and cube helpers.
    unsafe {
        let crc_whole = sift_tier_crc32c_extend(0, b"123456789".as_ptr().cast(), 9);
        assert_eq!(crc_whole, 0xE306_9283);

        let mut err = SiftTierErrC::default();
        let raw_ranges = [
            SiftTierRawRangeC {
                off: 1000,
                len: 500,
            },
            SiftTierRawRangeC {
                off: 1600,
                len: 500,
            },
        ];
        let mut planned: *mut SiftTierPlanRangeC = ptr::null_mut();
        let nplan = sift_tier_plan_ranges(opt_slice(raw_ranges.as_ptr(), 2), 2, &mut planned);
        assert_eq!(nplan, 1);
        assert_eq!((*planned).off, 1000);
        assert_eq!((*planned).len, 1100);
        sift_host_free(planned.cast());

        let mut key_buf: [c_char; 128] = [0; 128];
        assert!(sift_tier_object_key_ver(key_buf.as_mut_ptr(), 128, 1, 2, 3, 4, true) > 0);
        assert_eq!(
            CStr::from_ptr(key_buf.as_ptr()).to_str().unwrap(),
            "r0000000000000001/n2-p3-g4-v2.siftpart"
        );

        let image = [0xAAu8; 128];
        let stream: &[u8] = &[0x55u8; 256];
        let ranges = [
            SiftRemoteRangeC {
                col: 0,
                granule: 0,
                off: 0,
                len: 128,
                crc32c: 0,
            },
            SiftRemoteRangeC {
                col: 1,
                granule: 0,
                off: 128,
                len: 128,
                crc32c: 0,
            },
        ];
        let part_src = SiftTierPartSrcC {
            part_gen: 7,
            part_id: 1,
            image: image.as_ptr().cast(),
            image_len: image.len() as u32,
            stream_len: stream.len() as u64,
            read_stream: Some(mem_read_stream),
            arg: (&raw const stream).cast_mut().cast(),
            ranges: ranges.as_ptr(),
            nranges: 2,
        };
        let mut obj = MaybeUninit::<SiftTierObjC>::uninit();
        assert_eq!(
            sift_tier_obj_build(obj.as_mut_ptr(), &part_src, &mut err),
            0
        );
        let mut ocrc = 0u32;
        let mut osha = [0u8; 32];
        sift_tier_obj_digest(&mut obj, &mut ocrc, osha.as_mut_ptr());
        let mut parsed_hdr = SiftRemotePartHeaderC::default();
        let mut hdr_bytes = [0u8; 64];
        obj.src.read.unwrap()(obj.src.arg, 0, 64, hdr_bytes.as_mut_ptr().cast());
        assert_eq!(
            sift_tier_obj_parse_header(hdr_bytes.as_ptr().cast(), &mut parsed_hdr, &mut err),
            0
        );
        let mut parsed_ranges: *mut SiftRemoteRangeC = ptr::null_mut();
        assert_eq!(
            sift_tier_obj_parse_tail(&parsed_hdr, obj.tail.cast(), &mut parsed_ranges, &mut err),
            0
        );
        let mut first_r = 0u32;
        assert_eq!(
            sift_tier_ranges_cover(opt_slice(parsed_ranges, 2), 2, 100, 40, &mut first_r),
            2
        );
        assert_eq!(first_r, 0);
        sift_host_free(parsed_ranges.cast());
        sift_tier_obj_free(&mut obj);

        let mut d_exp =
            core::mem::MaybeUninit::new(<SiftPartDescC as FromZeros>::new_zeroed()).assume_init();
        d_exp.part_gen = 1;
        d_exp.flags = (1 << 9) | (1 << 7); // ALL_VISIBLE | HAS_TIME0
        d_exp.time_min[0] = 10;
        d_exp.time_max[0] = 20;
        let mut d_part = d_exp;
        d_part.part_gen = 2;
        d_part.time_max[0] = 60;
        let mut d_keep = d_exp;
        d_keep.part_gen = 3;
        d_keep.time_min[0] = 60;
        d_keep.time_max[0] = 90;
        assert_eq!(sift_ttl_classify(&d_exp, 0, 50), SIFT_TTL_EXPIRED);
        assert_eq!(sift_ttl_classify(&d_part, 0, 50), SIFT_TTL_PARTIAL);
        assert_eq!(sift_ttl_classify(&d_keep, 0, 50), SIFT_TTL_KEEP);
        let parts = [d_exp, d_part, d_keep];
        let plan = sift_ttl_plan(parts.as_ptr(), 3, 0, 50, 100);
        assert_eq!((*plan).ndrop, 1);
        assert_eq!((*plan).npartial, 1);
        assert_eq!((*plan).nkeep, 1);
        sift_ttl_plan_free(plan);

        let mut maps =
            core::mem::MaybeUninit::new(<SiftScopeMapMeasuresC as FromZeros>::new_zeroed())
                .assume_init();
        maps.n = 1;
        maps.entry[0] = SiftScopeMapMeasureC {
            slot: 7,
            val_leaf: 1,
            key_leaf: 2,
            key: [0; 64],
            has_bins: 1,
            complete: 1,
            bin_cut: [1.0, 2.0],
        };
        assert_eq!(
            sift_dset_filter_pick(&maps, ptr::null::<SiftScopeListMeasuresC>()),
            7
        );

        let times = [10i64, 5, 20];
        let mut st = [SiftTimeStrideC::default(); 2];
        assert_eq!(
            sift_tstride_build(
                opt_slice(times.as_ptr(), 3),
                ptr::null(),
                3,
                st.as_mut_ptr()
            ),
            1
        );
        assert_eq!((st[0].time_min, st[0].time_max), (5, 20));
    }
}

#[test]
fn scan_predicate_priors() {
    use PredicateShape::*;
    use sift_abi::col::*;
    for (op, shape, pass) in [
        (SIFT_COL_CMP_EQ, Equality, 0.1),
        (SIFT_COL_CMP_IN, Equality, 0.2),
        (SIFT_COL_CMP_LT, Range, 0.5),
        (SIFT_COL_CMP_LE, Range, 0.5),
        (SIFT_COL_CMP_GT, Range, 0.5),
        (SIFT_COL_CMP_GE, Range, 0.5),
        (SIFT_COL_CMP_PREFIX, Range, 0.2),
        (SIFT_COL_CMP_ISNULL, IsNull, 0.5),
        (SIFT_COL_CMP_NOTNULL, NotNull, 0.5),
        (SIFT_COL_CMP_CONTAINS, Substring, 0.2),
        (SIFT_COL_CMP_ICONTAINS, Substring, 0.2),
        (SIFT_COL_CMP_SUFFIX, Substring, 0.2),
        (SIFT_COL_CMP_NE, Other, 0.9),
        (SIFT_COL_CMP_NOTIN, Other, 0.9),
        (SIFT_COL_CMP_KEY_EXISTS, Other, 0.5),
    ] {
        assert_eq!(predicate_prior(op as i32), (shape, pass));
    }
}
