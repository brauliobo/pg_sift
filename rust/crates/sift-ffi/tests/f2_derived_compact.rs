#![cfg(feature = "host-pg")]

#[path = "../../sift-pg-base/tests/common/no_server.rs"]
mod no_server;

use core::ffi::{CStr, c_void};
use core::ptr;
use sift_f2_scope_store::chunk_planes::{ScopePlaneSpan, spans_valid};
use sift_pg_base::zero::FromZeros;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::format::{SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1};
use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf};
use sift_f2_derived::proj::ProjLink;
use sift_pg_f2_storage::storage::abi::structs::{CSiftCompactCut, CSiftPartDesc, CSiftPartSpec};
use sift_pg_f2_storage::storage::abi::{
    INVALID_BLOCK_NUMBER, SIFT_BOUND_BYTES, SiftColDeltaAnchor, SiftPartBuf, SiftPartDesc, SiftPartitionEntry,
};
use sift_pg_f2_storage::storage::compact::core::{
    CompactGroupRef, SiftCompactCut, sift_compact_dead_l0, sift_compact_l0_due, sift_compact_l0_pressure,
    sift_compact_l1_due, sift_compact_l1_threshold, sift_compact_light_maybe, sift_drop_cutoff_units,
    sift_drop_partition_skippable, sift_drop_time_dirty,
};
use sift_pg_f2_storage::storage::compact::epoch::{cut_splits, epoch_of_part, sift_epoch_parse};
use sift_pg_f2_storage::storage::cube::scope::{
    SiftScopeReadMask, SiftScopeRoutePart, SiftScopeRouter, sift_scope_router_equal, sift_scope_router_intersect,
    sift_scope_router_part_granules, sift_scope_router_sparse, sift_scope_router_wants,
};
use sift_pg_f2_storage::storage::derived::core::{
    SiftPendDelHead, SiftProjServeIn, SiftProjVisIn, sift_proj_dv_unchanged, sift_proj_links,
    sift_proj_part_meets_pend, sift_proj_serve_part, sift_proj_vis_class,
};
use sift_pg_f2_storage::storage::preagg::rollup::{sift_preagg_rollup_elidable, sift_preagg_rollup_fill};
use sift_pg_f2_storage::storage::preagg::soa::{
    sift_preagg_cube_dims_subset, sift_preagg_cube_find_dim, sift_soa_decode_u64, sift_soa_encode_u64,
    sift_soa_put_bitmap,
};
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggCubeDesc;

#[unsafe(no_mangle)]
extern "C" fn sift_f2c_fanout() -> i64 {
    4
}
#[unsafe(no_mangle)]
extern "C" fn sift_f2c_l0_fanout() -> i64 {
    6
}
#[unsafe(no_mangle)]
extern "C" fn sift_f2c_l0_max() -> i64 {
    24
}
#[unsafe(no_mangle)]
extern "C" fn sift_f2c_l1_max() -> i64 {
    3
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
    // SAFETY: valid non-zero layout.
    let raw = unsafe { if zero { alloc_zeroed(layout) } else { alloc(layout) } };
    if raw.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: 16-byte header fits in leading `a >= 16` bytes.
    unsafe {
        let user = raw.add(a);
        ptr::write(user.sub(16).cast::<usize>(), total);
        ptr::write(user.sub(8).cast::<usize>(), a);
        user.cast()
    }
}

/// # Safety
/// Test-only C-ABI free stub matching `sift_host_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_host_free(ptr: *mut c_void) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: pointer originated from `sift_host_alloc`.
    unsafe {
        let user = ptr.cast::<u8>();
        let total = ptr::read(user.sub(16).cast::<usize>());
        let a = ptr::read(user.sub(8).cast::<usize>());
        let raw = user.sub(a);
        let layout = Layout::from_size_align(total, a).unwrap();
        dealloc(raw, layout);
    }
}

fn zero_part() -> SiftPartDesc {
    SiftPartDesc {
        part_gen: 0,
        level: 0,
        ext_flags: 0,
        flags: 0,
        header_blk: 1,
        dv_blk: INVALID_BLOCK_NUMBER,
        dv_nblocks: 0,
        dv_gen: 0,
        min_xid: 0,
        max_xid: 0,
        dv_max_xid: 0,
        nrows: 0,
        ndead: 0,
        nbytes: 0,
        key_lo: [0; SIFT_BOUND_BYTES],
        key_hi: [0; SIFT_BOUND_BYTES],
        time_min: [0; 2],
        time_max: [0; 2],
        tid_min: 0,
        tid_max: 0,
        col_delta_blk: INVALID_BLOCK_NUMBER,
        col_delta_nblocks: 0,
        col_delta_gen: 0,
        ngranules: 0,
        section_flags: 0,
        dv_nrows: 0,
        dv_time_min: 0,
        dv_time_max: 0,
        variant_exact_mask: 0,
        member_min: 0,
        member_max: 0,
        member_bloom: [0; 4],
    }
}

fn zero_cube() -> SiftPreaggCubeDesc {
    SiftPreaggCubeDesc {
        ndims: 0,
        nmeasures: 0,
        ndistinct: 0,
        flags: 0,
        gran_dir_off: 0,
        cells_off: 0,
        dim_leaf: [0; 16],
        dim_kind: [0; 16],
        meas_kind: [0; 16],
        meas_leaf: [0; 16],
        dist_leaf: [0; 8],
        max_groups_per_gran: 0,
        bin_meas: 0,
        nsketches: 0,
        enum_leaf: 0,
        bin_cut: [0.0; 2],
    }
}

#[test]
fn preagg_dims_soa_codec_float_and_rollup_ffi_roundtrip() {
    let mut sup = zero_cube();
    sup.ndims = 2;
    sup.flags = 1 << 3; // SIFT_PCUBE_PER_FACT
    sup.dim_leaf[0] = 5;
    sup.dim_kind[0] = 1;
    sup.dim_leaf[1] = 9;
    sup.dim_kind[1] = 2;

    let mut sub = sup;
    sub.ndims = 1;

    // SAFETY: valid descriptors.
    unsafe {
        assert_eq!(sift_preagg_cube_find_dim(&sup, 9, 2), 1);
        assert_eq!(sift_preagg_cube_find_dim(&sup, 9, 1), -1);
        assert!(sift_preagg_cube_dims_subset(&sub, &sup));
        assert!(!sift_preagg_cube_dims_subset(&sup, &sub));
        assert!(sift_preagg_rollup_elidable(&sup, &sub));
    }

    // SoA integer vector encode/decode + bitmap roundtrip
    let vals: Vec<u64> = (0..128u64).map(|i| 1000 + i * 3).collect();
    let mut pbuf = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
    // SAFETY: valid slices and buffer.
    unsafe {
        let codec = sift_soa_encode_u64(vals.as_ptr(), vals.len() as u32, false, true, &mut pbuf);
        let mut decoded = vec![0u64; vals.len()];
        assert!(sift_soa_decode_u64(codec, pbuf.data, pbuf.len as u32, vals.len() as u32, false, decoded.as_mut_ptr()));
        assert_eq!(decoded, vals);
        sift_host_free(pbuf.data.cast());
    }

    // Bitmap encode
    let flags: Vec<u8> = (0..73u8).map(|i| u8::from(i % 3 == 0)).collect();
    let mut bbuf = SiftPartBuf { data: ptr::null_mut(), len: 0, cap: 0 };
    // SAFETY: valid slice and buffer.
    unsafe {
        sift_soa_put_bitmap(flags.as_ptr(), flags.len() as u32, &mut bbuf);
        assert!(bbuf.len > 0);
        sift_host_free(bbuf.data.cast());
    }

    // Rollup fill on empty stored granule with single child
    let csize = sub.cell_size() as usize;
    let mut full_cell = vec![0u8; csize];
    full_cell[0..8].copy_from_slice(&7u64.to_le_bytes());
    full_cell[16..24].copy_from_slice(&11i64.to_le_bytes());
    full_cell[24..32].copy_from_slice(&22i64.to_le_bytes());
    let mut out_cells = vec![0u8; csize];
    // SAFETY: valid cell buffers.
    let filled =
        unsafe { sift_preagg_rollup_fill(&sub, full_cell.as_ptr(), 1, ptr::null(), 0, out_cells.as_mut_ptr()) };
    assert_eq!(filled, 1);
    assert_eq!(i64::from_le_bytes(out_cells[16..24].try_into().unwrap()), 11);
    assert_eq!(i64::from_le_bytes(out_cells[24..32].try_into().unwrap()), 0);
}

#[test]
fn derived_proj_overlay_and_lookup_deps_refs_ffi_roundtrip() {
    let links = [
        ProjLink { src_gen: 10, proj_gen: 100, src_dv_gen: 3, src_ndead: 0, flags: 0 },
        ProjLink { src_gen: 20, proj_gen: 200, src_dv_gen: 0, src_ndead: 0, flags: 0 },
    ];
    let mut base = zero_part();
    base.part_gen = 10;
    base.flags = (1 << 9) | (1 << 10); // ALL_VISIBLE | DV_SETTLED
    base.dv_blk = 7;
    base.dv_gen = 3;
    base.nrows = 1000;
    base.tid_min = 100;
    base.tid_max = 200;

    let vis_in = SiftProjVisIn {
        inserts_settled: true,
        has_dv: true,
        dv_settled: true,
        heap_host: false,
        sort_kind: true,
        has_envelope: true,
        dirty_vm: false,
    };
    let pend_hit = SiftPendDelHead { tid_min: 150, tid_max: 250 };
    let pend_miss = SiftPendDelHead { tid_min: 300, tid_max: 400 };
    // SAFETY: valid structs.
    unsafe {
        assert_eq!(sift_proj_links(&links, 20), &links[1..]);
        assert!(sift_proj_links(&links, 15).is_empty());
        assert!(sift_proj_dv_unchanged(&base, Some(&links[0])));
        assert!(!sift_proj_dv_unchanged(&base, None));
        let vis = sift_proj_vis_class(&vis_in);
        assert_eq!(vis, 2); // SPV_SETTLED_DV
        let serve = sift_proj_serve_part(&SiftProjServeIn {
            base: &base,
            link: &links[0],
            vis,
            part_has_pend: false,
            col_delta_bloom: 0,
            proj_att_bloom: 0,
            proj_key_bloom: 0,
        });
        assert_eq!(serve.serve, 1); // SPS_EXACT
        assert_eq!(serve.proj_gen, 100);
        assert!(sift_proj_part_meets_pend(&base, Some(&pend_hit)));
        assert!(!sift_proj_part_meets_pend(&base, Some(&pend_miss)));
        assert!(!sift_proj_part_meets_pend(&base, None));
    }
}

#[test]
fn scope_planes_and_router_ffi_roundtrip() {
    let spans = [ScopePlaneSpan { off: 0, nrec: 16, width: 8 }];
    assert!(spans_valid(&spans, 128));
    assert!(!spans_valid(&spans, 127));

    let mut w_a = [0b1010_0101u64];
    let mut w_b = [0b1100_0111u64];
    let mut p_a = [SiftScopeRoutePart { part_gen: 7, base: 0, phys_first: 0, ngranules: 8, wanted: true }];
    let mut p_b = p_a;
    let ra = SiftScopeRouter {
        mask: SiftScopeReadMask { n: 8, want: w_a.as_mut_ptr(), kept: 4 },
        nparts: 1,
        parts_touched: 1,
        parts: p_a.as_mut_ptr(),
    };
    let rb = SiftScopeRouter {
        mask: SiftScopeReadMask { n: 8, want: w_b.as_mut_ptr(), kept: 5 },
        nparts: 1,
        parts_touched: 1,
        parts: p_b.as_mut_ptr(),
    };
    // SAFETY: valid routers.
    unsafe {
        assert!(sift_scope_router_equal(&ra, &ra));
        assert!(!sift_scope_router_equal(&ra, &rb));
        assert!(sift_scope_router_wants(&ra, 7, 0));
        assert!(!sift_scope_router_wants(&ra, 7, 1));
        assert!(sift_scope_router_sparse(&ra, 7, 8));
        let ri = sift_scope_router_intersect(&ra, &rb, ptr::null_mut());
        assert!(!ri.is_null());
        let mut grans = [0u32; 8];
        let ng = sift_scope_router_part_granules(ri, 7, 8, grans.as_mut_ptr(), 8);
        assert_eq!(ng, 3);
        assert_eq!(&grans[..3], &[0, 2, 7]);
        sift_host_free((*ri).mask.want.cast());
        sift_host_free((*ri).parts.cast());
        sift_host_free(ri.cast_mut().cast());
    }
}

#[test]
fn compact_drop_epoch_tiered_merge_and_hybrid_class_ffi() {
    assert_eq!(sift_drop_cutoff_units(86_400_000_001, 86_400_000_000), 2);
    assert_eq!(sift_compact_l1_threshold(), 3);
    assert!(sift_compact_l1_due(3));
    assert!(!sift_compact_l1_due(2));
    assert!(sift_compact_l0_due(24, 0, 0, false, 0));

    let anchor = SiftColDeltaAnchor {
        magic: 0,
        version: 1,
        npages: 1,
        delta_head_blkno: 1,
        flags: 1, // DIRTY_TIME0
        pad: 0,
        min_xid: 0,
        max_xid: 0,
    };
    let entry = SiftPartitionEntry {
        part_id: 42,
        key_lo: [0; SIFT_BOUND_BYTES],
        key_hi: [0; SIFT_BOUND_BYTES],
        manifest_blk: 1,
        nparts: 10,
        manifest_gen: 1,
        l0_slab_blk: INVALID_BLOCK_NUMBER,
        pend_del_blk: INVALID_BLOCK_NUMBER,
        flags: 0,
        l1_count_low: 0,
        l0_count: 25,
        total_rows: 1000,
        total_dead: 0,
        total_bytes: 4096,
        min_xid: 0,
        max_xid: 0,
        time_min: [100, 0],
        time_max: [200, 0],
    };
    let cut = SiftCompactCut {
        slot: 0,
        at: 150,
        tier: true,
        epoch_kind: 1, // Day
        epoch_mult: 1,
        time_unit: 86_400_000_000,
    };
    assert!(sift_drop_time_dirty(anchor.flags, 0));
    assert!(!sift_drop_time_dirty(anchor.flags, 1));
    assert!(sift_drop_partition_skippable(&entry, false, 0, 50));
    assert!(sift_compact_light_maybe(&entry, &cut, false));
    let pres = sift_compact_l0_pressure(&[entry]);
    assert!(pres.aggregate_crowded);
    assert_eq!(pres.target_part_id, 42);

    // Epoch parse + level 0 groups
    let mut kind = 0u32;
    let mut mult = 0u32;
    // SAFETY: valid C string and output pointers.
    unsafe {
        assert!(sift_epoch_parse(c"3 days".as_ptr(), &mut kind, &mut mult).is_null());
        assert_eq!((kind, mult), (1, 3));
        let err = sift_epoch_parse(c"0 days".as_ptr(), ptr::null_mut(), ptr::null_mut());
        assert!(!err.is_null());
        assert!(CStr::from_ptr(err).to_str().unwrap().contains("at least 1"));
    }
    let mut p = zero_part();
    p.part_gen = 99;
    p.flags = 1 << 7; // HAS_TIME0
    p.time_min[0] = 10;
    p.time_max[0] = 10;
    p.nrows = 100;
    p.ndead = 50;
    p.nbytes = 1024;
    assert!(sift_compact_dead_l0(&p, 0.25));
    let group = CompactGroupRef { gens: &[99], join: false };
    assert!(group.is_l0(&[p], true, 0.25));
    assert!(group.drains_l0(&[p], 1, false, 0.25));
    assert!(!group.drains_l0(&[p], 1, true, 0.25));
    assert!(!CompactGroupRef { join: true, ..group }.is_l0(&[p], false, 0.0));
    p.level = 1;
    assert!(!group.is_l0(&[p], false, 0.0));
}

#[test]
fn a_cut_on_the_second_time_column_splits_and_reads_its_bounds() {
    let mut spec: CSiftPartSpec = FromZeros::new_zeroed();
    let mut part: CSiftPartDesc = FromZeros::new_zeroed();
    part.flags = (SIFT_PART_FLAG_HAS_TIME0 | SIFT_PART_FLAG_HAS_TIME1) as u16;
    (part.time_min, part.time_max) = ([10, 40], [20, 60]);
    let mut cut: CSiftCompactCut = FromZeros::new_zeroed();
    cut.at = 50;
    for (slot, time_cols, splits, epoch) in
        [(0, [1, 2], true, Some(1)), (1, [1, 2], true, None), (1, [1, 0], false, None), (0, [0, 0], false, Some(1))]
    {
        (cut.slot, spec.time_cols) = (slot, time_cols);
        assert_eq!(cut_splits(&cut, &spec), splits, "slot {slot} of {time_cols:?}");
        assert_eq!(epoch_of_part(&part, &cut, true), epoch, "slot {slot}");
    }
}

#[test]
fn compact_tracker_keeps_its_context_after_the_closure_returns() {
    let mut storage = 0usize;
    let cx = (&raw mut storage).cast::<HostMemCtx>();
    let init = move || unsafe { sift_pg_runtime::crt::memtrack::maintenance_tracker(c"f2_compact", &*cx, 4096) };
    let tracker = init();
    assert_eq!(tracker.root_cx, cx);
    assert_eq!(tracker.budget, 4096);
    assert!(tracker.owns_cx);
}
