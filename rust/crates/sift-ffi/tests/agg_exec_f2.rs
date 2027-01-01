#[path = "common/frame.rs"]
mod frame;
#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ffi::c_void;
use core::ptr;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf};
use sift_pg_agg_exec::f2::proj::{
    CSiftAggProjPred, CSiftAggProjQuery, CSiftCell, CSiftProjConst, CSiftProjKey, CSiftProjPred, CSiftProjSpec,
    SRV_END, SRV_SKIP, SRV_TAKE, sift_agg_sort_use,
};
use sift_pg_agg_exec::f2::proj_pred::{
    ProjectionRow, sift_agg_in_seek_order, sift_agg_in_seek_pred_index, sift_agg_in_seek_preds,
    sift_agg_in_seek_values, sift_f2_agg_lead_range,
};
use sift_pg_agg_exec::filter::pivot::{sift_fmasks_bits, sift_fmasks_create, sift_fmasks_free};
use sift_pg_agg_exec::filter::sip::{
    CSiftSipStats, SipBuilder, sift_sip_budget_for_kb, sift_sip_create, sift_sip_finalize, sift_sip_fpr, sift_sip_free,
    sift_sip_insert_i64, sift_sip_merge_atomic, sift_sip_probe_granule, sift_sip_probe_vec,
};
use sift_pg_agg_exec::group::lock::{CSiftAggSlot64, CSiftLockSet, sift_lock_compact, sift_lock_set_rows};
use sift_pg_agg_exec::hash::fused::{
    CSiftFusedIter, sift_fused_add, sift_fused_add_batch, sift_fused_bytes, sift_fused_create_ex, sift_fused_free,
    sift_fused_iter_init, sift_fused_iter_init_ex, sift_fused_iter_next, sift_fused_set_stats,
};
use sift_pg_agg_exec::vexpr::expr_str::{sift_vx_strview, sift_vx_utf8_len};
use sift_pg_agg_exec::vexpr::kern::{CVexprFail, vx_add_i32, vx_div_i64, vx_mul_f64, vx_neg_i32};
use sift_pg_agg_exec::win::tseries::{
    CSiftWinVarExact, CSiftWinVarF64, CSiftWinVarInt, sift_datebin_row, sift_winvar_f64_add, sift_winvar_f64_final,
    sift_winvar_int_add, sift_winvar_int_final,
};
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec, CSiftVecParts, SVEC_I64};
use sift_pg_agg_plan::plan::group::distinct_u64::SiftDuStats;

thread_local! {
    static FAIL_AT: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
    static LIVE: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

#[test]
fn partial_mask_allocations_are_released_on_error() {
    for step in 1..=2 {
        FAIL_AT.set(step);
        let result = unsafe { sift_fmasks_create(ptr::null_mut(), 2) };
        assert_eq!(result, Err(sift_host::SiftError::oom("mask allocation failed", "")));
        assert_eq!(LIVE.get(), 0);
    }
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
    err: *mut SiftErrBuf,
) -> *mut c_void {
    if FAIL_AT.get() > 0 {
        FAIL_AT.set(FAIL_AT.get() - 1);
        if FAIL_AT.get() == 0 {
            unsafe { (*err).set(sift_abi::SiftStatus::ErrOom, "mask allocation failed", "", "") };
            return ptr::null_mut();
        }
    }
    let a = align.max(16);
    let total = bytes.saturating_add(a);
    let layout = Layout::from_size_align(total, a).unwrap();
    // SAFETY: `total >= a >= 16`.
    let raw = unsafe { if zero { alloc_zeroed(layout) } else { alloc(layout) } };
    if raw.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: header fits inside leading `a >= 16` bytes.
    unsafe {
        let user = raw.add(a);
        ptr::write(user.sub(16).cast::<usize>(), total);
        ptr::write(user.sub(8).cast::<usize>(), a);
        LIVE.set(LIVE.get() + 1);
        user.cast()
    }
}

/// # Safety
/// Test-only C-ABI deallocator stub for pointers returned by `sift_host_alloc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr_arg: *mut c_void) {
    if ptr_arg.is_null() {
        return;
    }
    // SAFETY: `ptr_arg` was returned by `sift_host_alloc` above.
    unsafe {
        LIVE.set(LIVE.get() - 1);
        let user = ptr_arg.cast::<u8>();
        let total = ptr::read(user.sub(16).cast::<usize>());
        let a = ptr::read(user.sub(8).cast::<usize>());
        let raw = user.sub(a);
        let layout = Layout::from_size_align(total, a).unwrap();
        dealloc(raw, layout);
    }
}

#[test]
fn vexpr_kern_add_div_neg_mul_parity() {
    let mut a = [10i32, i32::MAX, -5, 42];
    let b = [5i32, 1, 5, 0];
    let chk = [0b1111u64];
    let mut fail = CVexprFail { row: i32::MAX, kind: 0, at: 0, host: ptr::null_mut() };
    // Test in-place aliasing (d == a).
    // SAFETY: valid buffers for 4 elements.
    unsafe { vx_add_i32(a.as_mut_ptr(), a.as_ptr(), b.as_ptr(), 0, false, chk.as_ptr(), 4, &mut fail) };
    assert_eq!(a[0], 15);
    assert_eq!(fail.row, 1);
    assert_eq!(fail.kind, 1); // E_INT4

    let mut d64 = [0i64; 3];
    let a64 = [100i64, 50, i64::MIN];
    let b64 = [5i64, 0, -1];
    let chk3 = [0b111u64];
    fail.row = i32::MAX;
    // SAFETY: valid buffers for 3 elements.
    unsafe {
        vx_div_i64(d64.as_mut_ptr(), a64.as_ptr(), b64.as_ptr(), 0, false, chk3.as_ptr(), 3, &mut fail);
    }
    assert_eq!(d64[0], 20);
    assert_eq!(fail.row, 1);
    assert_eq!(fail.kind, 3); // E_DIV0

    let mut u = [i32::MIN, 7];
    fail.row = i32::MAX;
    // SAFETY: valid buffers for 2 elements.
    unsafe { vx_neg_i32(u.as_mut_ptr(), u.as_ptr(), [0b11u64].as_ptr(), 2, &mut fail) };
    assert_eq!(u[1], -7);
    assert_eq!(fail.row, 0);

    let mut f = [0.0f64; 2];
    fail.row = i32::MAX;
    // SAFETY: valid buffers for 2 elements.
    unsafe {
        vx_mul_f64(f.as_mut_ptr(), [1e300, 2.0].as_ptr(), ptr::null(), 1e20, true, [0b11u64].as_ptr(), 2, &mut fail);
    }
    assert_eq!(fail.row, 0);
    assert_eq!(fail.kind, 4); // E_FOVF
}

#[test]
fn expr_str_utf8_upper_url_host_and_strview() {
    let s = "héllo_world_é".as_bytes();
    // SAFETY: valid slice pointer and length.
    assert_eq!(sift_vx_utf8_len(&s,), 13);

    let mut buf = *b"abcXYZ123";
    sift_agg_vexpr::ext::fold_ascii_upper_in_place(&mut buf);
    assert_eq!(&buf, b"ABCXYZ123");

    let url = b"https://www.example.com/path/to/page";
    let (host_bytes, matched) = sift_agg_vexpr::url_host(url);
    assert!(matched);
    assert_eq!(host_bytes, b"example.com");

    // SAFETY: valid slice pointer.
    let sv = unsafe { sift_vx_strview(host_bytes.as_ptr(), host_bytes.len() as u32) };
    // SAFETY: `sv` holds inline bytes.
    assert_eq!(unsafe { sv.as_bytes() }, b"example.com");
}

#[test]
fn strview_round_trips_inline_and_external_bytes() {
    let bytes = *b"abcd\0fghijklmnopqrstuv";
    for len in 0..=bytes.len() {
        let input = &bytes[..len];
        let view = unsafe { sift_vx_strview(input.as_ptr(), len as u32) };
        assert_eq!(unsafe { view.as_bytes() }, input);
    }
}

#[test]
fn filter_pivot_transpose_and_union() {
    let mut bs =
        CSiftBatchSel { mask: [0u64; 32], sel: [0u16; 2056], n_raw: 8, n_active: 8, all_active: true, has_sel: false };
    bs.mask[0] = 0xFF;

    // SAFETY: the test allocator owns this context until the final free.
    unsafe {
        let raw = sift_fmasks_create(ptr::null_mut(), 2).unwrap();
        let fm = &mut *raw;
        let (active, bits) = fm.evaluate(&bs);
        assert_eq!(active[0], 0xff);
        assert_eq!(bits.len(), 2);
        bits[0][0] = 0b0101_0101;
        bits[1][0] = 0b0011_0011;
        assert_eq!(*sift_fmasks_bits(fm, 0), 0b0101_0101);
        assert_eq!(fm.rows(), &[3, 2, 1, 0, 3, 2, 1, 0]);
        let mut union_out = bs;
        fm.union_rows(0b11, &bs, &mut union_out);
        assert_eq!(union_out.mask[0], 0b0111_0111);
        assert_eq!(union_out.n_active, 6);

        let mut part = bs;
        part.all_active = false;
        part.n_active = 4;
        part.mask[0] = 0x0f;
        FAIL_AT.set(1);
        assert_eq!(fm.slice(&part), Err(sift_host::SiftError::oom("mask allocation failed", "")));
        assert_eq!(LIVE.get(), 2);
        fm.slice(&part).unwrap();
        assert_eq!(fm.rows(), &[3, 2, 1, 0, 0, 0, 0, 0]);
        part.mask[0] = 0xf0;
        fm.slice(&part).unwrap();
        assert_eq!(fm.rows(), &[0, 0, 0, 0, 3, 2, 1, 0]);
        let (_, bits) = fm.evaluate(&bs);
        bits[0][0] = 0xff;
        bits[1][0] = 0;
        fm.slice(&part).unwrap();
        assert_eq!(fm.rows(), &[0, 0, 0, 0, 1, 1, 1, 1]);
        sift_fmasks_free(raw);
    }
}

#[test]
fn tseries_datebin_and_winvar_parity() {
    let mut out = 0i64;
    let st = sift_datebin_row(125_000_000, 0, 60_000_000, &mut out);
    assert_eq!(st, 0);
    assert_eq!(out, 120_000_000);

    let mut vf = CSiftWinVarF64::default();
    let mut res = 0.0f64;
    assert!(sift_winvar_f64_add(&mut vf, 2.0));
    assert!(sift_winvar_f64_add(&mut vf, 4.0));
    assert!(sift_winvar_f64_add(&mut vf, 4.0));
    assert!(sift_winvar_f64_add(&mut vf, 4.0));
    assert!(sift_winvar_f64_add(&mut vf, 5.0));
    assert!(sift_winvar_f64_add(&mut vf, 5.0));
    assert!(sift_winvar_f64_add(&mut vf, 7.0));
    assert!(sift_winvar_f64_add(&mut vf, 9.0));
    assert!(sift_winvar_f64_final(&vf, 0, &mut res)); // VAR_POP = 4.0
    assert!((res - 4.0).abs() < 1e-12);

    let mut vi = CSiftWinVarInt::default();
    let mut exact = CSiftWinVarExact::default();
    assert!(sift_winvar_int_add(&mut vi, 10));
    assert!(sift_winvar_int_add(&mut vi, 20));
    assert!(sift_winvar_int_final(&vi, 1, &mut exact)); // VAR_SAMP: (2*500 - 900) / 2 = 50
    assert!(!exact.null);
    assert_eq!(exact.num.w, [100, 0, 0, 0]);
    assert_eq!(exact.den.lo, 2);
}

#[test]
fn sip_exact_and_bloom_probe() {
    assert_eq!(sift_sip_budget_for_kb(65_536), 2 * 1024 * 1024);
    // SAFETY: host stub allocator.
    let sip = unsafe { sift_sip_create(ptr::null_mut(), SVEC_I64, 16, 4096) };
    assert!(!sip.is_null());
    // SAFETY: `sip` is valid.
    unsafe {
        let mut before = CSiftSipStats::default();
        assert!(sift_sip_probe_granule(sip, 0, 1, &mut before));
        assert_eq!(before.granules_probed, 0);
        sift_sip_insert_i64(sip, 10);
        sift_sip_insert_i64(sip, 20);
        sift_sip_insert_i64(sip, 30);
        sift_sip_finalize(sip);
        assert_eq!(sift_sip_fpr(sip), 0.0);

        let mut st = CSiftSipStats::default();
        assert!(!sift_sip_probe_granule(sip, 11, 19, &mut st));
        assert!(sift_sip_probe_granule(sip, 15, 25, &mut st));
        assert_eq!(st.granules_probed, 2);
        assert_eq!(st.granules_pruned, 1);

        let mut data = [5i64, 10, 15, 20, 25, 30];
        let kv = CSiftVec::from_parts(CSiftVecParts {
            data: data.as_mut_ptr().cast(),
            valid: ptr::null_mut(),
            sel: ptr::null_mut(),
            len: 6,
            all_valid: true,
            dense: true,
            r#type: SVEC_I64,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: 0,
            typlen: 0,
            typbyval: true,
        })
        .unwrap();
        let mut mask = [0b11_1111u64];
        let kept = sift_sip_probe_vec(sip, &kv, mask.as_mut_ptr(), &mut st);
        assert_eq!(kept, 3);
        assert_eq!(mask[0], 0b10_1010);
        let merged = sift_sip_create(ptr::null_mut(), SVEC_I64, 16, 4096);
        let other = sift_sip_create(ptr::null_mut(), SVEC_I64, 16, 4096);
        let mut builder = SipBuilder::from_raw(other).unwrap();
        builder.insert_i64(5);
        builder.insert_i64(15);
        sift_sip_merge_atomic(merged, sip);
        sift_sip_merge_atomic(merged, other);
        sift_sip_finalize(merged);
        mask[0] = 0b11_1111;
        sift_sip_probe_vec(merged, &kv, mask.as_mut_ptr(), &mut st);
        assert_eq!(mask[0] & 0b10_1111, 0b10_1111);
        sift_sip_free(other);
        sift_sip_free(merged);
        sift_sip_free(sip);
    }
}

#[test]
#[cfg(feature = "host-pg")]
fn packed_group_columns_follow_selection_and_key_order() {
    use sift_pg_agg_exec::abi::vec::CSiftPackSpec;
    use sift_pg_agg_exec::group::fast::{CSiftInlineKey16, sift_pack_batch};
    use sift_pg_agg_exec::views::BatchColumns;
    let mut data = [[1i64, 2, 3, 4], [11, -12, 13, -14]];
    let mut valid = [0b1011u64, 0b0111];
    // SAFETY: both backing arrays and their validity words live through packing.
    unsafe {
        let mut vectors = [0usize, 1].map(|i| {
            CSiftVec::from_parts(CSiftVecParts {
                data: data[i].as_mut_ptr().cast(),
                valid: &mut valid[i],
                sel: ptr::null_mut(),
                len: 4,
                all_valid: false,
                dense: true,
                r#type: SVEC_I64,
                scale: 0,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: true,
            })
            .unwrap()
        });
        let columns = [&raw mut vectors[0], ptr::null_mut(), &raw mut vectors[1]];
        let batch = BatchColumns::new(&columns, 4);
        assert!(batch.keys(&[1]).is_err());
        assert!(batch.keys(&[3]).is_err());
        let keys = batch.keys(&[2, 0]).unwrap();
        let spec = CSiftPackSpec::plan(&[4, 4], &[true, true]).unwrap();
        let mut hashes = [0; 3];
        let mut packed = [CSiftInlineKey16::default(); 3];
        sift_pack_batch(&spec, keys.columns(), &[3, 1, 2], &mut hashes, &mut packed);
        for (i, (values, nulls)) in [([0i64, 4], 1), ([-12, 2], 0), ([13, 0], 2)].into_iter().enumerate() {
            let (key, hash) = spec.pack(&values, nulls);
            assert_eq!((packed[i].u64s, hashes[i]), (key.u64s, hash));
        }
    }
}

#[test]
fn group_lock_rows_and_compact() {
    let mut ls = CSiftLockSet { built: true, usable: true, n: 2, v: [0i64; 255] };
    ls.v[0] = 7;
    ls.v[1] = 42;
    let mut data = [1i64, 7, 9, 42];
    // SAFETY: `data` outlives `k0` and covers 4 `i64` lanes.
    let k0 = unsafe {
        CSiftVec::from_parts(CSiftVecParts {
            data: data.as_mut_ptr().cast(),
            valid: ptr::null_mut(),
            sel: ptr::null_mut(),
            len: 4,
            all_valid: true,
            dense: true,
            r#type: SVEC_I64,
            scale: 0,
            dict: ptr::null(),
            nan: ptr::null(),
            typid: 0,
            typlen: 0,
            typbyval: true,
        })
        .unwrap()
    };
    let mask = [0b1111u64];
    let mut out = [0u64];
    // SAFETY: valid pointers.
    let kept = unsafe { sift_lock_set_rows(&ls, &k0, mask.as_ptr(), 4, out.as_mut_ptr()) };
    assert_eq!(kept, 2);
    assert_eq!(out[0], 0b1010);

    let mut dummy = CSiftAggSlot64 { hash64: 0, key: [0; 2], flags: 0, ext_idx: 0, agg_raw: [0; 32] };
    let mut sel = [0u16, 1, 2, 3];
    let mut slots = [ptr::null_mut(), &mut dummy, ptr::null_mut(), &mut dummy];
    // SAFETY: valid slices of length 4.
    let m = unsafe { sift_lock_compact(sel.as_mut_ptr(), slots.as_mut_ptr(), 4) };
    assert_eq!(m, 2);
    assert_eq!(&sel[..2], &[1, 3]);
}

#[test]
fn ht_fused_radix_dedup_and_drain() {
    // SAFETY: host stub allocator.
    let fd = unsafe { sift_fused_create_ex(ptr::null_mut(), 1024 * 1024, 64) };
    assert!(!fd.is_null());
    // SAFETY: `fd` is valid.
    unsafe {
        assert!(sift_fused_bytes(fd) > 0);
        assert!(sift_fused_add(fd, 1, 100, 0b01).unwrap());
        assert!(sift_fused_add(fd, 1, 100, 0b10).unwrap());
        let gids = [1u32, 2, 2];
        let vals = [100u64, 200, 200];
        let masks = [0b100u64, 0b001, 0b010];
        assert_eq!(sift_fused_add_batch(fd, gids.as_ptr(), vals.as_ptr(), masks.as_ptr(), 3), 3);

        let mut it = CSiftFusedIter::default();
        sift_fused_iter_init(fd, &mut it, true);
        let mut pairs = Vec::new();
        let mut g = 0u32;
        let mut v = 0u64;
        let mut m = 0u64;
        while sift_fused_iter_next(fd, &mut it, &mut g, &mut v, &mut m) {
            pairs.push((g, v, m));
        }
        pairs.sort();
        assert_eq!(pairs, vec![(1, 100, 0b111), (2, 200, 0b011)]);
        sift_fused_free(fd);
    }

    // Radix conversion + scratch hash dedup + sort fallback + SiftDuStats parity.
    // SAFETY: host stub allocator and stack `SiftDuStats`.
    unsafe {
        let mut st = SiftDuStats::default();
        let fd = sift_fused_create_ex(ptr::null_mut(), 4 * 1024 * 1024, 64);
        assert!(!fd.is_null());
        sift_fused_set_stats(fd, &mut st);
        for i in 0..1024u64 {
            assert!(sift_fused_add(fd, 0, i % 512, 1u64 << (i & 7)).unwrap());
        }
        let mut it = CSiftFusedIter::default();
        sift_fused_iter_init_ex(fd, &mut it, false, 128);
        let mut n = 0usize;
        let mut g = 0u32;
        let mut v = 0u64;
        let mut m = 0u64;
        while sift_fused_iter_next(fd, &mut it, &mut g, &mut v, &mut m) {
            assert_eq!(g, 0);
            assert!(m != 0);
            n += 1;
        }
        assert_eq!(n, 512);
        assert_eq!(st.fused, 1);
        assert_eq!(st.converted, 1);
        assert_eq!(st.finished, 1);
        assert_eq!(st.accepted, 1024);
        assert_eq!(st.emitted, 512);
        assert!(st.buckets > 0);
        assert!(st.peak > 0);
        assert!(st.probes > 0);
        sift_fused_free(fd);
    }
}

#[test]
fn f2_proj_and_gpu() {
    // f2_proj sort_use + in_seek + pred + lead_range
    let mut order = CSiftProjSpec {
        nkeys: 2,
        key: [CSiftProjKey::default(); 32],
        all_columns: true,
        ninclude: 0,
        include: [0; 32],
    };
    order.key[0] = CSiftProjKey { leaf: 0, desc: false, nulls_first: false, notnull: true };
    order.key[1] = CSiftProjKey { leaf: 1, desc: false, nulls_first: false, notnull: true };

    let mut q = CSiftAggProjQuery {
        npred: 1,
        pred: [CSiftAggProjPred::default(); 32],
        norder: 1,
        order: [CSiftProjKey::default(); 32],
        limit: 10,
        nread: 2,
        read: [0; 64],
    };
    q.pred[0] = CSiftAggProjPred { leaf: 0, op: 2, nvals: 3, sel: 0.1 }; // SAGG_P_IN
    q.order[0] = order.key[1];
    q.read[0] = 0;
    q.read[1] = 1;

    // SAFETY: valid pointers.
    let use_info = unsafe { sift_agg_sort_use(&order, &q) };
    assert_eq!(use_info.prefix, 1);
    assert!(use_info.order);
    assert!(use_info.in_merge);

    // SAFETY: valid pointer.
    let ord_spec = sift_agg_in_seek_order(&q);
    assert_eq!(ord_spec.nkeys, 1);

    let vals = [
        CSiftProjConst { i: 30, f: 0.0, s: ptr::null(), len: 0 },
        CSiftProjConst { i: 10, f: 0.0, s: ptr::null(), len: 0 },
        CSiftProjConst { i: 10, f: 0.0, s: ptr::null(), len: 0 },
    ];
    let pred = CSiftProjPred { leaf: 0, op: 6, kind: 1, nvals: 3, vals: vals.as_ptr() };
    let mut scratch = [core::mem::MaybeUninit::uninit(); 3];
    // SAFETY: valid buffers.
    let uniq = unsafe { sift_agg_in_seek_values(&pred, &mut scratch) };
    assert_eq!(uniq.len(), 2);
    assert_eq!((uniq[0].i, uniq[1].i), (10, 30));
    let pred_idx = sift_agg_in_seek_pred_index(&order, &use_info, &[pred]);
    assert_eq!(pred_idx, Some(0));

    let row = [CSiftCell { isnull: false, tag: 0, i: 10, f: 0.0, s: ptr::null(), slen: 0, xp: ptr::null(), xplen: 0 }];
    // SAFETY: valid pointers.
    assert!(unsafe { ProjectionRow::new(&[pred], row.as_ptr()).accepts() });
    let mut copies = [core::mem::MaybeUninit::uninit(); 1];
    let seek = sift_agg_in_seek_preds(&[pred], 0, &uniq[0], &mut copies);
    for (value, tag, expected) in [(9, 0, SRV_SKIP), (10, 0, SRV_TAKE), (11, 0, SRV_END), (11, 1, SRV_TAKE)] {
        let cell = CSiftCell { i: value, tag, ..row[0] };
        // SAFETY: the predicate selects the only cell and its constant is live.
        let projected = unsafe { ProjectionRow::new(seek, &cell) };
        assert_eq!(projected.verdict(&order.key[0]), expected);
        assert_eq!(projected.decidable(), tag == 0);
    }
    for (preds, decidable) in [(seek, false), (&[][..], true)] {
        // SAFETY: absent rows have no cells to read.
        let absent = unsafe { ProjectionRow::new(preds, ptr::null()) };
        assert_eq!(absent.decidable(), decidable);
        assert_eq!(absent.verdict(&order.key[0]), SRV_TAKE);
    }

    // lead_range decode test (TAG_VALUE = 1, big-endian with sign bit flipped)
    let mut lo_b = [0u8; 40];
    let mut hi_b = [0u8; 40];
    lo_b[0] = 1;
    lo_b[1..9].copy_from_slice(&((100i64 as u64) ^ (1u64 << 63)).to_be_bytes());
    hi_b[0] = 1;
    hi_b[1..9].copy_from_slice(&((250i64 as u64) ^ (1u64 << 63)).to_be_bytes());
    let (mut mn, mut mx) = (0i64, 0i64);
    // SAFETY: 40-byte arrays and valid out pointers.
    assert!(unsafe { sift_f2_agg_lead_range(lo_b.as_ptr(), hi_b.as_ptr(), 0, &mut mn, &mut mx) });
    assert_eq!((mn, mx), (100, 250));
}

#[test]
#[cfg(feature = "host-pg")]
fn filter_reach_preserves_active_rows_and_short_circuits_or() {
    use sift_pg_agg_exec::filter_eval::{CSiftClause, FilterBatch};
    use sift_pg_base::abi::consts::{SPK_INT, SPO_GT};
    use sift_pg_base::zero::FromZeros;

    let mut data = [1i64, 2, 3, 4, 5];
    let mut batch = CSiftBatchSel::new_zeroed();
    batch.n_raw = 5;
    batch.mask[0] = 0b11011;
    let mut cl = CSiftClause::new_zeroed();
    cl.npred = 3;
    for (pred, (group, threshold)) in cl.pred.iter_mut().zip([(0, 1), (1, 4), (1, 3)]) {
        pred.kind = SPK_INT;
        pred.op = SPO_GT;
        pred.group = group;
        pred.i = threshold;
    }
    // SAFETY: the integer vector covers the selected batch and all predicate values are inline.
    unsafe {
        let mut v = CSiftVec::from_parts(CSiftVecParts {
            data: data.as_mut_ptr().cast(),
            len: 5,
            all_valid: true,
            dense: true,
            r#type: SVEC_I64,
            ..CSiftVecParts::default()
        })
        .unwrap();
        let columns = [&raw mut v, ptr::null_mut()];
        let filters = FilterBatch::new(core::slice::from_ref(&cl), &columns, &batch);
        assert_eq!(filters.union_rows(1, 0).unwrap()[0], 0b11000);
        assert_eq!(filters.union_rows(1, 1).unwrap(), batch.mask);
        let filter = filters.clauses().next().unwrap();
        for (i, expected) in [0b11011, 0b11010, 0b01010].into_iter().enumerate() {
            assert_eq!(filter.reach(i).unwrap()[0], expected);
        }
        assert_eq!(filter.matches().unwrap()[0], 0b11000);
        cl.pred[0].i = 5;
        cl.pred[1].vec = 1;
        assert_eq!(FilterBatch::new(core::slice::from_ref(&cl), &columns, &batch).union_rows(1, 0).unwrap()[0], 0);
    }
}

#[path = "common/try_call.rs"]
mod try_call;

type NumericFn = unsafe extern "C" fn(*mut sift_abi::HostCallInfo) -> u64;

#[unsafe(no_mangle)]
extern "C" fn numeric_cmp(_: *mut sift_abi::HostCallInfo) -> u64 {
    std::process::abort()
}

#[unsafe(no_mangle)]
extern "C" fn hash_numeric(_: *mut sift_abi::HostCallInfo) -> u64 {
    std::process::abort()
}

#[unsafe(no_mangle)]
extern "C" fn hash_bytes(_: *const u8, _: i32) -> u32 {
    std::process::abort()
}

#[unsafe(no_mangle)]
extern "C" fn DirectFunctionCall1Coll(_: NumericFn, _: u32, _: u64) -> u64 {
    std::process::abort()
}

#[unsafe(no_mangle)]
extern "C" fn DirectFunctionCall2Coll(_: NumericFn, _: u32, _: u64, _: u64) -> u64 {
    std::process::abort()
}
