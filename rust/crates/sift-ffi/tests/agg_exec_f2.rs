#![allow(clippy::unwrap_used, clippy::expect_used)]

use core::ffi::c_void;
use core::ptr;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf};
use sift_pg_agg_exec::f2::proj::{
    CSiftAggProjPred, CSiftAggProjQuery, CSiftProjKey, CSiftProjSpec, sift_agg_sort_use,
};
use sift_pg_agg_exec::f2::proj::{CSiftCell, CSiftProjConst, CSiftProjPred};
use sift_pg_agg_exec::f2::proj_pred::{
    sift_agg_in_seek_order, sift_agg_in_seek_pred_index, sift_agg_in_seek_values,
    sift_f2_agg_lead_range, sift_proj_pred_pass,
};
use sift_pg_agg_exec::filter::pivot::{
    sift_batch_mask_copy, sift_fmasks_bits, sift_fmasks_create, sift_fmasks_eval_begin,
    sift_fmasks_eval_end, sift_fmasks_free, sift_fmasks_rows, sift_fmasks_union_rows,
};
use sift_pg_agg_exec::filter::sip::{
    CSiftSipStats, sift_sip_budget_for_kb, sift_sip_create, sift_sip_finalize, sift_sip_fpr,
    sift_sip_free, sift_sip_insert_i64, sift_sip_probe_granule, sift_sip_probe_vec,
};
use sift_pg_agg_exec::gpu::{
    CSiftGpuCostIn, sift_gpu_cost_cpu_ms, sift_gpu_cost_gpu_ms, sift_gpu_dead_count,
};
use sift_pg_agg_exec::group::lock::{
    CSiftAggSlot64, CSiftLockSet, sift_lock_compact, sift_lock_set_rows,
};
use sift_pg_agg_exec::hash::fused::{
    CSiftFusedIter, sift_fused_add, sift_fused_add_batch, sift_fused_bytes, sift_fused_create_ex,
    sift_fused_free, sift_fused_iter_init, sift_fused_iter_init_ex, sift_fused_iter_next,
    sift_fused_set_stats,
};
use sift_pg_agg_exec::two::bridge::{CTwoArmMeta, CTwoCohortAssign, sift_rs_two_partition_cohorts};
use sift_pg_agg_exec::vexpr::expr_str::{
    sift_vx_fold_ascii_upper, sift_vx_strview, sift_vx_url_host, sift_vx_utf8_len,
};
use sift_pg_agg_exec::vexpr::kern::{CVexprFail, vx_add_i32, vx_div_i64, vx_mul_f64, vx_neg_i32};
use sift_pg_agg_exec::win::tseries::{
    CSiftWinVarExact, CSiftWinVarF64, CSiftWinVarInt, sift_datebin_row, sift_winvar_f64_add,
    sift_winvar_f64_final, sift_winvar_int_add, sift_winvar_int_final,
};
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec, SVEC_I64};
use sift_pg_agg_plan::plan::group::distinct_u64::SiftDuStats;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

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
    // SAFETY: header fits inside leading `a >= 16` bytes.
    unsafe {
        let user = raw.add(a);
        ptr::write(user.sub(16).cast::<usize>(), total);
        ptr::write(user.sub(8).cast::<usize>(), a);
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
    let mut fail = CVexprFail {
        row: i32::MAX,
        kind: 0,
        at: 0,
        host: ptr::null_mut(),
    };
    // Test in-place aliasing (d == a).
    // SAFETY: valid buffers for 4 elements.
    unsafe {
        vx_add_i32(
            a.as_mut_ptr(),
            a.as_ptr(),
            b.as_ptr(),
            0,
            false,
            chk.as_ptr(),
            4,
            &mut fail,
        )
    };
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
        vx_div_i64(
            d64.as_mut_ptr(),
            a64.as_ptr(),
            b64.as_ptr(),
            0,
            false,
            chk3.as_ptr(),
            3,
            &mut fail,
        );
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
        vx_mul_f64(
            f.as_mut_ptr(),
            [1e300, 2.0].as_ptr(),
            ptr::null(),
            1e20,
            true,
            [0b11u64].as_ptr(),
            2,
            &mut fail,
        );
    }
    assert_eq!(fail.row, 0);
    assert_eq!(fail.kind, 4); // E_FOVF
}

#[test]
fn expr_str_utf8_upper_url_host_and_strview() {
    let s = "héllo_world_é".as_bytes();
    // SAFETY: valid slice pointer and length.
    assert_eq!(unsafe { sift_vx_utf8_len(s.as_ptr(), s.len() as u32) }, 13);

    let mut buf = *b"abcXYZ123";
    // SAFETY: valid slice pointer and length.
    unsafe { sift_vx_fold_ascii_upper(buf.as_ptr(), buf.as_mut_ptr(), buf.len()) };
    assert_eq!(&buf, b"ABCXYZ123");

    let url = b"https://www.example.com/path/to/page";
    let mut host_ptr = ptr::null();
    let mut hlen = 0u32;
    // SAFETY: valid pointers.
    let matched =
        unsafe { sift_vx_url_host(url.as_ptr(), url.len() as u32, &mut host_ptr, &mut hlen) };
    assert!(matched);
    // SAFETY: `host_ptr` points inside `url` for `hlen` bytes.
    let host_bytes = unsafe { core::slice::from_raw_parts(host_ptr, hlen as usize) };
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
    let mut bs = CSiftBatchSel {
        mask: [0u64; 32],
        sel: [0u16; 2056],
        n_raw: 8,
        n_active: 8,
        all_active: true,
        has_sel: false,
    };
    bs.mask[0] = 0xFF;

    let mut copied = [0u64; 32];
    // SAFETY: valid pointers.
    assert_eq!(unsafe { sift_batch_mask_copy(copied.as_mut_ptr(), &bs) }, 1);
    assert_eq!(copied[0], 0xFF);

    // SAFETY: host stub allocator.
    let fm = unsafe { sift_fmasks_create(ptr::null_mut(), 2) };
    assert!(!fm.is_null());
    let mut nf = 0;
    let mut active = ptr::null();
    let mut bits = ptr::null_mut();
    // SAFETY: `fm` is valid.
    unsafe {
        sift_fmasks_eval_begin(fm, &bs, &mut nf, &mut active, &mut bits);
        assert_eq!(nf, 2);
        *bits = 0b0101_0101;
        *bits.add(32) = 0b0011_0011;
        sift_fmasks_eval_end(fm);
        assert_eq!(*sift_fmasks_bits(fm, 0), 0b0101_0101);
        let rows = sift_fmasks_rows(fm);
        assert_eq!(*rows.add(0), 0b11);
        assert_eq!(*rows.add(1), 0b10);
        assert_eq!(*rows.add(2), 0b01);
        assert_eq!(*rows.add(3), 0b00);

        let mut union_out = bs;
        sift_fmasks_union_rows(fm, 0b11, &bs, &mut union_out);
        assert_eq!(union_out.mask[0], 0b0111_0111);
        assert_eq!(union_out.n_active, 6);
        sift_fmasks_free(fm);
    }
}

#[test]
fn tseries_datebin_and_winvar_parity() {
    let mut out = 0i64;
    // SAFETY: `out` is valid writable storage.
    let st = unsafe { sift_datebin_row(125_000_000, 0, 60_000_000, &mut out) };
    assert_eq!(st, 0);
    assert_eq!(out, 120_000_000);

    let mut vf = CSiftWinVarF64::default();
    let mut res = 0.0f64;
    // SAFETY: valid pointers.
    unsafe {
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
    }

    let mut vi = CSiftWinVarInt::default();
    let mut exact = CSiftWinVarExact::default();
    // SAFETY: valid pointers.
    unsafe {
        assert!(sift_winvar_int_add(&mut vi, 10));
        assert!(sift_winvar_int_add(&mut vi, 20));
        assert!(sift_winvar_int_final(&vi, 1, &mut exact)); // VAR_SAMP: (2*500 - 900) / 2 = 50
        assert!(!exact.null);
        assert_eq!(exact.num.w[0], 100);
        assert_eq!(exact.den.lo, 2);
    }
}

#[test]
fn sip_exact_and_bloom_probe() {
    assert_eq!(sift_sip_budget_for_kb(65_536), 2 * 1024 * 1024);
    // SAFETY: host stub allocator.
    let sip = unsafe { sift_sip_create(ptr::null_mut(), SVEC_I64, 16, 4096) };
    assert!(!sip.is_null());
    // SAFETY: `sip` is valid.
    unsafe {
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
        let kv = CSiftVec {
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
        };
        let mut mask = [0b11_1111u64];
        let kept = sift_sip_probe_vec(sip, &kv, mask.as_mut_ptr(), &mut st);
        assert_eq!(kept, 3);
        assert_eq!(mask[0], 0b10_1010);
        sift_sip_free(sip);
    }
}

#[test]
fn group_lock_rows_and_compact() {
    let mut ls = CSiftLockSet {
        built: true,
        usable: true,
        n: 2,
        v: [0i64; 255],
    };
    ls.v[0] = 7;
    ls.v[1] = 42;
    let mut data = [1i64, 7, 9, 42];
    let k0 = CSiftVec {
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
    };
    let mask = [0b1111u64];
    let mut out = [0u64];
    // SAFETY: valid pointers.
    let kept = unsafe { sift_lock_set_rows(&ls, &k0, mask.as_ptr(), 4, out.as_mut_ptr()) };
    assert_eq!(kept, 2);
    assert_eq!(out[0], 0b1010);

    let mut dummy = CSiftAggSlot64 {
        hash64: 0,
        key: [0; 2],
        flags: 0,
        ext_idx: 0,
        agg_raw: [0; 32],
    };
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
        assert!(sift_fused_add(fd, 1, 100, 0b01));
        assert!(sift_fused_add(fd, 1, 100, 0b10));
        let gids = [1u32, 2, 2];
        let vals = [100u64, 200, 200];
        let masks = [0b100u64, 0b001, 0b010];
        assert_eq!(
            sift_fused_add_batch(fd, gids.as_ptr(), vals.as_ptr(), masks.as_ptr(), 3),
            3
        );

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
            assert!(sift_fused_add(fd, 0, i % 512, 1u64 << (i & 7)));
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
fn f2_proj_gpu_and_two_bridge() {
    // f2_proj sort_use + in_seek + pred + lead_range
    let mut order = CSiftProjSpec {
        nkeys: 2,
        key: [CSiftProjKey::default(); 32],
        all_columns: true,
        ninclude: 0,
        include: [0; 32],
    };
    order.key[0] = CSiftProjKey {
        leaf: 0,
        desc: false,
        nulls_first: false,
        notnull: true,
    };
    order.key[1] = CSiftProjKey {
        leaf: 1,
        desc: false,
        nulls_first: false,
        notnull: true,
    };

    let mut q = CSiftAggProjQuery {
        npred: 1,
        pred: [CSiftAggProjPred::default(); 32],
        norder: 1,
        order: [CSiftProjKey::default(); 32],
        limit: 10,
        nread: 2,
        read: [0; 64],
    };
    q.pred[0] = CSiftAggProjPred {
        leaf: 0,
        op: 2,
        nvals: 3,
        sel: 0.1,
    }; // SAGG_P_IN
    q.order[0] = order.key[1];
    q.read[0] = 0;
    q.read[1] = 1;

    // SAFETY: valid pointers.
    let use_info = unsafe { sift_agg_sort_use(&order, &q) };
    assert_eq!(use_info.prefix, 1);
    assert!(use_info.order);
    assert!(use_info.in_merge);

    // SAFETY: valid pointer.
    let ord_spec = unsafe { sift_agg_in_seek_order(&q) };
    assert_eq!(ord_spec.nkeys, 1);

    let vals = [
        CSiftProjConst {
            i: 30,
            f: 0.0,
            s: ptr::null(),
            len: 0,
        },
        CSiftProjConst {
            i: 10,
            f: 0.0,
            s: ptr::null(),
            len: 0,
        },
        CSiftProjConst {
            i: 10,
            f: 0.0,
            s: ptr::null(),
            len: 0,
        },
    ];
    let pred = CSiftProjPred {
        leaf: 0,
        op: 6,
        kind: 1,
        nvals: 3,
        vals: vals.as_ptr(),
    };
    let mut uniq = vals;
    // SAFETY: valid buffers.
    let n_uniq = unsafe { sift_agg_in_seek_values(&pred, uniq.as_mut_ptr()) };
    assert_eq!(n_uniq, 2);
    assert_eq!((uniq[0].i, uniq[1].i), (10, 30));
    // SAFETY: valid pointers.
    let pred_idx = unsafe { sift_agg_in_seek_pred_index(&order, &use_info, &pred, 1) };
    assert_eq!(pred_idx, 0);

    let row = [CSiftCell {
        isnull: false,
        tag: 0,
        i: 10,
        f: 0.0,
        s: ptr::null(),
        slen: 0,
        xp: ptr::null(),
        xplen: 0,
    }];
    // SAFETY: valid pointers.
    assert!(unsafe { sift_proj_pred_pass(&pred, row.as_ptr()) });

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

    // GPU cost + dead count
    let cin = CSiftGpuCostIn {
        mode: 0,
        finish: 0,
        fast: true,
        rows: 10_000_000.0,
        scan_rows: 10_000_000.0,
        enc_bytes: 50_000_000.0,
        cold_share: 0.0,
        pcie_gbps: 12.3,
        groups: 1.0,
        table_words: 0.0,
        dist_pairs: 0.0,
        ncols: 2,
        nops: 2,
        nkeys: 0,
        naggs: 1,
        njobs: 1,
        parallel_workers: 0,
    };
    // SAFETY: valid pointer.
    let cpu_ms = unsafe { sift_gpu_cost_cpu_ms(&cin) };
    // SAFETY: valid pointer.
    let gpu_ms = unsafe { sift_gpu_cost_gpu_ms(&cin) };
    assert!(cpu_ms > gpu_ms && gpu_ms > 0.0);

    let mut dead = [0u64; 128];
    dead[0] = 0b10101;
    dead[127] = 0b11;
    // SAFETY: 128-word slice.
    assert_eq!(unsafe { sift_gpu_dead_count(dead.as_ptr()) }, 5);

    // Two-level cohort bridge
    let arms = [
        CTwoArmMeta {
            arm_idx: 0,
            source_rel_id: 99,
            eligible_preagg: true,
            stored_preagg: true,
            disjoint: false,
            has_id_col: false,
            has_inner_distinct: false,
            key_mask: 0b11,
        },
        CTwoArmMeta {
            arm_idx: 1,
            source_rel_id: 99,
            eligible_preagg: true,
            stored_preagg: true,
            disjoint: false,
            has_id_col: false,
            has_inner_distinct: false,
            key_mask: 0b01,
        },
    ];
    let mut assign = [CTwoCohortAssign::default(); 2];
    // SAFETY: valid slices of length 2.
    let ncoh =
        unsafe { sift_rs_two_partition_cohorts(arms.as_ptr(), 2, true, true, assign.as_mut_ptr()) };
    assert_eq!(ncoh, 1);
    assert_eq!(assign[0].paired_partner, 1);
    assert_eq!(assign[1].paired_partner, 0);
}
