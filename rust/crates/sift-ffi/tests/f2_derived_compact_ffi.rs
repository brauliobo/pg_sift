#![allow(clippy::unwrap_used, clippy::expect_used)]

use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use std::alloc::{Layout, alloc, alloc_zeroed, dealloc};

use sift_abi::{HostMemCtx, HostMemTracker, SiftErrBuf, SiftStatus};
use sift_f2_derived::proj::ProjLink;
use sift_pg_f2_storage::storage::abi::{
    INVALID_BLOCK_NUMBER, SIFT_BOUND_BYTES, SiftColDeltaAnchor, SiftPartBuf, SiftPartDesc,
    SiftPartitionEntry,
};
use sift_pg_f2_storage::storage::compact::core::{
    SiftCompactCut, SiftCompactGroup, SiftHybClassItem, sift_compact_dead_l0,
    sift_compact_drains_l0, sift_compact_group_l0, sift_compact_key_order, sift_compact_l0_due,
    sift_compact_l0_pressure, sift_compact_l1_due, sift_compact_l1_threshold,
    sift_compact_light_maybe, sift_compact_merge_begin, sift_compact_merge_next,
    sift_drop_cutoff_units, sift_drop_partition_skippable, sift_drop_time_dirty,
};
use sift_pg_f2_storage::storage::compact::epoch::{
    SiftEpochSink, SiftHybEpochs, SiftZone, sift_epoch_bounds_hold, sift_epoch_of,
    sift_epoch_of_granule, sift_epoch_of_part, sift_epoch_parse, sift_epoch_part_flag,
    sift_epoch_sink_ensure, sift_epoch_sink_init, sift_hyb_epochs_ensure, sift_hyb_epochs_find,
    sift_hyb_epochs_init,
};
use sift_pg_f2_storage::storage::cube::scope::{
    ScopePlaneSpan, SiftScopeReadMask, SiftScopeRoutePart, SiftScopeRouter,
    sift_scope_router_equal, sift_scope_router_intersect, sift_scope_router_part_granules,
    sift_scope_router_sparse, sift_scope_router_wants, sift_scope_spans_valid,
};
use sift_pg_f2_storage::storage::derived::core::{
    SiftDepsRefIter, SiftPendDelHead, SiftProjParts, SiftProjServeIn, SiftProjVisIn,
    sift_deps_pool_parse, sift_deps_ref_iter_init, sift_proj_dv_unchanged, sift_proj_link_of,
    sift_proj_part_meets_pend, sift_proj_serve_part, sift_proj_vis_class,
};
use sift_pg_f2_storage::storage::preagg::rollup::{
    sift_preagg_rollup_elidable, sift_preagg_rollup_fill,
};
use sift_pg_f2_storage::storage::preagg::soa::{
    sift_preagg_cube_dims_subset, sift_preagg_cube_find_dim, sift_soa_decode_u64,
    sift_soa_encode_u64, sift_soa_put_bitmap,
};
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggCubeDesc;

#[unsafe(no_mangle)]
pub extern "C" fn sift_host_mem_note_rust_delta(_delta_bytes: i64) {}

#[repr(C)]
struct CompactCall {
    pointers: [*mut c_void; 5],
    unsigned: [u64; 3],
    signed: [i64; 2],
    number: f64,
    selector: c_int,
}

#[unsafe(no_mangle)]
extern "C" fn sift_f2cv_pg_op(
    op: c_int,
    call: &mut CompactCall,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    assert_eq!(op, 2);
    call.signed[0] = [4, 6, 24, 3][(call.selector - 3) as usize];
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
    // SAFETY: valid non-zero layout.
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
    let mut pbuf = SiftPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
    // SAFETY: valid slices and buffer.
    unsafe {
        let codec = sift_soa_encode_u64(vals.as_ptr(), vals.len() as u32, false, true, &mut pbuf);
        let mut decoded = vec![0u64; vals.len()];
        assert!(sift_soa_decode_u64(
            codec,
            pbuf.data,
            pbuf.len as u32,
            vals.len() as u32,
            false,
            decoded.as_mut_ptr()
        ));
        assert_eq!(decoded, vals);
        sift_host_free(pbuf.data.cast());
    }

    // Bitmap encode
    let flags: Vec<u8> = (0..73u8).map(|i| u8::from(i % 3 == 0)).collect();
    let mut bbuf = SiftPartBuf {
        data: ptr::null_mut(),
        len: 0,
        cap: 0,
    };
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
    let filled = unsafe {
        sift_preagg_rollup_fill(
            &sub,
            full_cell.as_ptr(),
            1,
            ptr::null(),
            0,
            out_cells.as_mut_ptr(),
        )
    };
    assert_eq!(filled, 1);
    assert_eq!(
        i64::from_le_bytes(out_cells[16..24].try_into().unwrap()),
        11
    );
    assert_eq!(i64::from_le_bytes(out_cells[24..32].try_into().unwrap()), 0);
}

#[test]
fn derived_proj_overlay_and_lookup_deps_refs_ffi_roundtrip() {
    let mut links = [
        ProjLink {
            src_gen: 10,
            proj_gen: 100,
            src_dv_gen: 3,
            src_ndead: 0,
            flags: 0,
        },
        ProjLink {
            src_gen: 20,
            proj_gen: 200,
            src_dv_gen: 0,
            src_ndead: 0,
            flags: 0,
        },
    ];
    let parts = SiftProjParts {
        parts: ptr::null_mut(),
        nparts: 0,
        links: links.as_mut_ptr(),
        nlinks: links.len() as c_int,
    };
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
    let pend_hit = SiftPendDelHead {
        tid_min: 150,
        tid_max: 250,
    };
    let pend_miss = SiftPendDelHead {
        tid_min: 300,
        tid_max: 400,
    };
    // SAFETY: valid structs.
    unsafe {
        let found = sift_proj_link_of(&parts, 20);
        assert!(!found.is_null());
        assert_eq!((*found).proj_gen, 200);
        assert!(sift_proj_link_of(&parts, 15).is_null());
        assert!(sift_proj_dv_unchanged(&base, &links[0]));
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
        assert!(sift_proj_part_meets_pend(&base, &pend_hit));
        assert!(!sift_proj_part_meets_pend(&base, &pend_miss));
    }

    use sift_f2_derived::lookup::{
        DepsRefRec, GranuleDepsInput, LookupDepsHdr, LookupDepsReader, LookupDepsSlot,
        LookupDepsWriter, SIFT_LOOKUP_DEPS_VERSION_V2, make_lookup_spec,
    };
    let spec = make_lookup_spec(1, 2, 0);
    let mut writer = LookupDepsWriter::new(SIFT_LOOKUP_DEPS_VERSION_V2, spec, 1, true, false);
    let reference = DepsRefRec {
        fk: 5,
        keys: [Some(b"foo".to_vec()), None],
        outs: [Some(b"quux".to_vec()), None],
    };
    writer
        .set_granule(
            0,
            GranuleDepsInput {
                fks: vec![5],
                refs: vec![reference.clone()],
                ..Default::default()
            },
        )
        .unwrap();
    let sec = writer.finish().unwrap();
    let reader = LookupDepsReader::open(&sec, Some(spec)).unwrap();
    assert_eq!(reader.decode_granule_refs(0, 1).unwrap(), [reference]);
    let slot = reader.slot(0).unwrap();
    let dir_end = LookupDepsHdr::WIRE_SIZE + LookupDepsSlot::WIRE_SIZE;
    let refs = &sec[slot.refs_off as usize..][..slot.refs_len as usize];
    assert_eq!(refs, [10, 1, 0, 2, 0]);
    // SAFETY: the reader validated the directory, references and pool in this section.
    unsafe {
        let mut parsed_off = 0;
        let mut nstrings = 0;
        let mut offs_ptr = ptr::null();
        let mut bytes_ptr = ptr::null();
        let err = sift_deps_pool_parse(
            sec.as_ptr().cast(),
            dir_end as u64,
            reader.header().data_bytes,
            true,
            &mut parsed_off,
            &mut nstrings,
            &mut offs_ptr,
            &mut bytes_ptr,
        );
        assert!(err.is_null());
        assert_eq!(
            parsed_off,
            (slot.refs_off + slot.refs_len).next_multiple_of(4) as u64
        );
        assert_eq!(nstrings, 2);
        let mut it = core::mem::MaybeUninit::<SiftDepsRefIter>::uninit();
        sift_deps_ref_iter_init(
            it.as_mut_ptr(),
            refs.as_ptr().cast(),
            slot.refs_len,
            true,
            1,
            nstrings,
            offs_ptr,
            bytes_ptr,
        );
        let it = it.assume_init();
        assert_eq!(it.ptr, refs.as_ptr());
        assert_eq!(it.end, refs.as_ptr_range().end);
        assert_eq!(core::slice::from_raw_parts(it.pool_offs, 3), [0, 3, 7]);
        assert_eq!(
            core::slice::from_raw_parts(it.pool_bytes.cast::<u8>(), 7),
            b"fooquux"
        );
    }
}

#[test]
fn scope_planes_and_router_ffi_roundtrip() {
    let spans = [ScopePlaneSpan {
        off: 0,
        nrec: 16,
        width: 8,
    }];
    // SAFETY: valid spans.
    unsafe {
        assert!(sift_scope_spans_valid(spans.as_ptr(), 1, 128));
        assert!(!sift_scope_spans_valid(spans.as_ptr(), 1, 127));
    }

    let mut w_a = [0b1010_0101u64];
    let mut w_b = [0b1100_0111u64];
    let mut p_a = [SiftScopeRoutePart {
        part_gen: 7,
        base: 0,
        phys_first: 0,
        ngranules: 8,
        wanted: true,
    }];
    let mut p_b = p_a;
    let ra = SiftScopeRouter {
        mask: SiftScopeReadMask {
            n: 8,
            want: w_a.as_mut_ptr(),
            kept: 4,
        },
        nparts: 1,
        parts_touched: 1,
        parts: p_a.as_mut_ptr(),
    };
    let rb = SiftScopeRouter {
        mask: SiftScopeReadMask {
            n: 8,
            want: w_b.as_mut_ptr(),
            kept: 5,
        },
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
    // SAFETY: valid structs.
    unsafe {
        assert!(sift_drop_time_dirty(&anchor, 0));
        assert!(!sift_drop_time_dirty(&anchor, 1));
        assert!(sift_drop_partition_skippable(&entry, false, 0, 50));
        assert!(sift_compact_light_maybe(&entry, &cut, false));
        let pres = sift_compact_l0_pressure(&entry, 1);
        assert!(pres.aggregate_crowded);
        assert_eq!(pres.target_part_id, 42);
    }

    // Epoch parse + granule/part classification + hash buckets
    let mut kind = 0u32;
    let mut mult = 0u32;
    // SAFETY: valid C string and output pointers.
    unsafe {
        assert!(sift_epoch_parse(c"3 days".as_ptr(), &mut kind, &mut mult).is_null());
        assert_eq!((kind, mult), (1, 3));
        let err = sift_epoch_parse(c"0 days".as_ptr(), ptr::null_mut(), ptr::null_mut());
        assert!(!err.is_null());
        assert!(CStr::from_ptr(err).to_str().unwrap().contains("at least 1"));
        assert_eq!(sift_epoch_of(&cut, 10), 10);
        assert!(sift_epoch_bounds_hold(&cut, 0));
        assert_ne!(sift_epoch_part_flag(&cut, 10), 0);

        let z = SiftZone {
            min_bits: 10,
            max_bits: 10,
            nnull: 0,
            flags: 0,
        };
        let mut ok = false;
        assert_eq!(sift_epoch_of_granule(&cut, &z, 5, &mut ok), 10);
        assert!(ok);

        let mut p = zero_part();
        p.part_gen = 99;
        p.flags = 1 << 7; // HAS_TIME0
        p.time_min[0] = 10;
        p.time_max[0] = 10;
        p.nrows = 100;
        p.ndead = 50;
        p.nbytes = 1024;
        let mut ep = 0i64;
        assert!(sift_epoch_of_part(&p, &cut, true, &mut ep));
        assert_eq!(ep, 10);
        assert!(sift_compact_dead_l0(&p, 0.25));
        let mut gens = [99u64];
        let grp = SiftCompactGroup {
            gens: gens.as_mut_ptr(),
            nbytes: 1024,
            n: 1,
            join: false,
            drain_l1: false,
        };
        assert!(sift_compact_group_l0(&p, 1, &grp, true, 0.25));
        assert!(sift_compact_drains_l0(&p, 1, &grp, 1, false, 0.25));

        let mut sink = core::mem::zeroed::<SiftEpochSink>();
        sift_epoch_sink_init(&mut sink, ptr::null_mut(), 65536);
        let s0 = sift_epoch_sink_ensure(&mut sink, 10);
        let s1 = sift_epoch_sink_ensure(&mut sink, 10);
        assert_eq!(s0, s1);
        sift_host_free(sink.items.cast());
        sift_host_free(sink.ht.cast());

        let mut he = core::mem::zeroed::<SiftHybEpochs>();
        sift_hyb_epochs_init(&mut he);
        let h0 = sift_hyb_epochs_ensure(&mut he, 77);
        assert_eq!(sift_hyb_epochs_find(&he, 77), h0);
        assert_eq!(sift_hyb_epochs_find(&he, 78), -1);
        sift_host_free(he.items.cast());
        sift_host_free(he.ht.cast());
    }

    // Merge order + hybrid_class closure
    let mut parts_arr = [zero_part(); 6];
    let key_los = [20u8, 10, 30, 40, 50, 60];
    for (p, &k) in parts_arr.iter_mut().zip(key_los.iter()) {
        p.key_lo[0] = k;
        p.nbytes = 4096;
    }
    let ptrs: [*const SiftPartDesc; 6] = core::array::from_fn(|i| &raw const parts_arr[i]);
    // SAFETY: valid descriptors and output buffers.
    unsafe {
        let ord = sift_compact_key_order(ptrs.as_ptr(), 3);
        assert_eq!([*ord, *ord.add(1), *ord.add(2)], [1, 0, 2]);
        sift_host_free(ord.cast());

        let m = sift_compact_merge_begin(ptrs.as_ptr(), 3, false);
        assert_eq!(sift_compact_merge_next(m), 1);
        sift_host_free((*m).bound.cast());
        sift_host_free((*m).done.cast());
        sift_host_free(m.cast());
    }

    // Hybrid class overlap closure across 2 parts
    let mut hitems = [
        SiftHybClassItem {
            p: 0,
            g: 0,
            rewrite: false,
            epoch_ok: true,
            small: false,
            has_lineage: false,
            src_part: 0,
            src_g: 0,
            epoch_id: 1,
            col_diff_bloom: 0,
            lo: [1; SIFT_BOUND_BYTES],
            hi: [5; SIFT_BOUND_BYTES],
        },
        SiftHybClassItem {
            p: 1,
            g: 0,
            rewrite: false,
            epoch_ok: true,
            small: false,
            has_lineage: false,
            src_part: 0,
            src_g: 0,
            epoch_id: 1,
            col_diff_bloom: 0,
            lo: [4; SIFT_BOUND_BYTES],
            hi: [9; SIFT_BOUND_BYTES],
        },
    ];
    // SAFETY: valid items slice.
    unsafe {
        sift_pg_f2_storage::storage::compact::core::sift_hyb_class_close(hitems.as_mut_ptr(), 2, 2);
    }
    assert!(hitems[0].rewrite && hitems[1].rewrite);
}
