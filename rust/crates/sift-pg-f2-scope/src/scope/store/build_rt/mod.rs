//! Pure-Rust scope build, serial scan, and scope relocation runtime
//! (replaces 100% of `src/col/f2/scope/build.c`).

#![allow(private_interfaces)]

mod summary_build;
pub use self::summary_build::*;
use crate::scope::store::Phase;

pub(super) use core::ffi::{c_char, c_void};
pub(super) use core::mem::size_of;
pub(super) use core::ptr;

pub(super) use sift_abi::col::{
    SIFT_COLS_INT, SIFT_COLT_BOOL, SIFT_COLT_DATE, SIFT_COLT_TIMESTAMP, SIFT_COLT_TIMESTAMPTZ,
};
pub(super) use sift_abi::ffi::CSiftSecDirEntry;
pub(super) use sift_abi::format::{
    SIFT_F2_FMT_2_1, SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4, SIFT_GRANULE_ROWS,
};
pub(super) use sift_abi::pg::USECS_PER_DAY;
pub(super) use sift_abi::{SiftErrBuf, SiftStatus};
pub(super) use sift_f2_manifest::wire::SiftColMetaPageData;

pub(super) use crate::c::{sift_host_alloc, sift_host_free};
pub(super) use crate::f2::cube::abi::{
    SiftScopePairMapC, SiftScopeRingCandC, SiftScopeSectionC, SiftScopeShapeC, SiftScopeWriteC,
    StringInfoDataC,
};
pub(super) use crate::f2::cube::build_time::sift_scope_build_abort;
pub(super) use crate::f2::cube::pairmap::sift_spm_cluster_auto;
pub(super) use crate::f2::cube::topk::sift_scope_rings_pick;
pub(super) use crate::shared::SiftPartDesc;
pub(super) use sift_pg_base::pg::frame::pg_rs_call;

pub(super) use super::absorb_rt::sift_pg_f2_store_open;
pub(super) use super::build_par_rt::{
    CF2ScopePar, sift_f2s_par_begin, sift_f2s_par_build, sift_f2s_par_end, sift_f2s_par_maps,
};
pub(super) use super::cur_rt::{
    sift_f2s_cfg_deltas_clear, sift_f2s_deltas_clear, sift_f2s_table_deltas_clear,
};
pub(super) use super::ent_cb_rt::{sift_f2s_source, src_runs};
pub(super) use super::ent_rt::sift_f2s_parts_exact;
pub(super) use super::io_api::sift_f2s_unnamed_written;
pub(super) use super::ops_api::{
    sift_f2s_list_cube_attach, sift_f2s_mem_open, sift_f2s_part_shape,
    sift_f2s_refresh_budget_attach,
};
pub(super) use super::pack_open::CSiftManifestScopeRef;
pub(super) use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_col_meta_read_tail,
    sift_pg_mcxt_create, sift_pg_mcxt_switch, sift_pg_part_read_sec_bytes,
};
pub(super) use super::scan_storage::{sift_f2s_cursor_source, sift_f2s_release_made_quiet};
pub(super) use super::scope_open_rt::sift_f2s_storage_cfg;
pub(super) use super::slot_abi::{CScopeSlotFull, sift_pg_w5a_corrupt, sift_pg_w5a_part_section};
pub(super) use super::slot_meta_rt::{sift_f2s_slot_gdesc, sift_f2s_slot_zone};
pub(super) use super::storage_api::{
    sift_f2s_build_pairs, sift_f2s_capture, sift_f2s_commit_scopes, sift_f2s_commit_scopes_cas,
    sift_f2s_cursor_begin_pass, sift_f2s_cursor_close, sift_f2s_cursor_find, sift_f2s_cursor_part,
    sift_f2s_key_map, sift_f2s_obj_append, sift_f2s_obj_close, sift_f2s_reserve_publication,
    sift_f2s_scan, sift_f2s_write_object, sift_f2s_write_summary,
};
pub(super) use super::structs::CScopeParts;
pub(super) use super::{INVALID_BLOCK_NUMBER, SEC_SCOPE_HDR};
pub(super) use crate::scope::store::abi::*;
pub(super) use crate::scope::store::build_cur::CDualExclCand;
pub(super) use crate::scope::store::build_cur::CPartRunSlot;
pub(super) use crate::scope::store::build_cur::sift_rs_f2b_apportion_pages;
pub(super) use crate::scope::store::build_cur::sift_rs_f2b_distinct_i64_count;
pub(super) use crate::scope::store::build_cur::sift_rs_f2b_select_dual_excl;
pub(super) use crate::scope::store::build_cur::sift_rs_f2b_sum_part_runs_rows;
pub(super) use crate::scope::store::cfg::api::sift_f2s_cfg;
pub(super) use crate::scope::store::cfg::api::sift_f2s_maps_infer;
pub(super) use crate::scope::store::cfg::maps::sift_f2s_kept;
pub(super) use crate::scope::store::cfg::maps::sift_f2s_maps_possible;
pub(super) use crate::scope::store::cfg::maps::sift_f2s_nscopes;
pub(super) use crate::scope::store::cfg::maps::sift_f2s_plain_leaf;
pub(super) use crate::scope::store::cfg::maps::sift_f2s_ring_kind;
pub(super) use crate::scope::store::cfg::maps::sift_f2s_supported;
pub(super) use crate::scope::store::cfg::structs::CF2Store;
pub(super) use crate::scope::store::cfg::structs::CScopeCfgFull;
pub(super) use crate::scope::store::cfg::structs::CScopeMapMeasures;
pub(super) use crate::scope::store::cfg::structs::sift_pg_store_is_table;
pub(super) use crate::scope::store::cow::api::sift_handoff_read;
pub(super) use crate::scope::store::dims::ent_slot::CLeafShapeAcc;
pub(super) use crate::scope::store::dims::ent_slot::sift_rs_f2b_leaf_shape_step;
pub(super) use crate::scope::store::dims::rt::sift_f2s_dim_leaf_exact_all;
pub(super) use crate::scope::store::dims::rt::sift_f2s_dim_zones;
pub(super) use crate::scope::store::dims::rt::sift_f2s_dims_infer;
pub(super) use crate::scope::store::dims::rt::sift_f2s_dims_seed;
pub(super) use crate::scope::store::lineage::api::sift_f2s_validate_one;
pub(super) use crate::scope::store::list::meas_exec::CSiftScopeListMeasures;
pub(super) use crate::scope::store::list::meas_rt::sift_f2s_lists_infer;
pub(super) use crate::scope::store::refresh::budget::sift_f2s_refresh_budget_init;
pub(super) use crate::scope::store::rt::*;
pub(super) use crate::scope::store::types::CManifestRead;
pub(super) use crate::scope::store::types::CScopeCursor;
pub(super) use crate::scope::store::unnamed::sift_f2s_unnamed_named;

pub(super) use crate::f2::scope::common::{SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_REQUIRED};

pub(super) use crate::f2::consts::{SEC_SCOPE_ROOT, SIFT_SEC_FLAG_NO_CRC};
pub(super) const CLUSTER_SAMPLE_GRANULES: u32 = 16;
pub(super) use crate::f2::scope::common::SIFT_CONN_OK;

pub(crate) type ScopeBuilderFn = unsafe extern "C" fn(
    *mut sift_abi::HostRel,
    *mut sift_abi::HostRel,
    *mut CF2Store,
    *const CScopeCfgFull,
    *const CManifestRead,
    *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef;

#[repr(C)]
pub(super) struct CScopeSecInput {
    tag: u16,
    flags: u16,
    _pad: u32,
    data: *const c_void,
    len: u64,
    fill: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_char)>,
    fill_arg: *mut c_void,
}

#[repr(C)]
pub(super) struct CScopeCopy {
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const CSiftSecDirEntry,
    crc: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CEntHome {
    pub entity_id: i64,
    pub home: i64,
}

#[inline]
pub(crate) unsafe fn use_l1_meas_only(
    rel: *mut sift_abi::HostRel,
    shape: &SiftScopeShapeC,
) -> bool {
    (unsafe { sift_pg_w6b_meta_resolve_minor(rel) >= SIFT_F2_FMT_2_1 as i32 })
        && (shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0)
}

#[inline]
pub(crate) fn spec_copy_shape(spec: &mut CScopeBuildSpec, cfg: &CScopeCfgFull) {
    spec.shape = cfg.shape;
    spec.shape.dim_bins = (cfg.shape.bin_meas.w[0] | cfg.shape.bin_meas.w[1]) != 0
        && (cfg.shape.ndims > 0 || cfg.shape.nrollups > 0);
    spec.bin_cut = cfg.bin_cut;
}

/// Replaces `sift_f2s_build_mem` (`src/col/f2/scope/build.c`).
pub(crate) unsafe fn sift_f2s_build_mem(cfg_ptr: *const CScopeCfgFull) -> u64 {
    let cfg = unsafe { &*cfg_ptr };
    let shift = if !cfg.run.is_null() && unsafe { (*cfg.run.cast::<CF2ScopeRun>()).sort_resident } {
        1
    } else {
        0
    };
    sift_pg_w6b_budget_maint_mem() >> shift
}

/// Replaces `sift_f2s_spec_init` (`src/col/f2/scope/build.c`).
pub(crate) unsafe fn sift_f2s_spec_init(
    rel: *mut sift_abi::HostRel,
    store_ptr: *const CF2Store,
    sc_ptr: *const CScopeCfgFull,
    snap: *mut sift_abi::HostSnap,
    gen_val: u64,
    spec_ptr: *mut CScopeBuildSpec,
) {
    let (store, sc, spec) = unsafe { (&*store_ptr, &*sc_ptr, &mut *spec_ptr) };
    *spec = unsafe { core::mem::zeroed() };
    let minor = unsafe { sift_pg_w6b_meta_resolve_minor(rel) };
    spec.map_meas = sc.map_meas;
    spec.list_meas = sc.list_meas.cast();
    spec.dset_filter_meas = sc.dset_filter_meas as i16;
    spec.scope_ord = sc.ord as u8;
    spec.member_leaf = sc.member_leaf as i16;
    spec.time_leaf = sc.time_leaf as i16;
    spec.ntopk_rings = sc.nrings as u8;
    spec.schema_hash = u64::from(unsafe { (*store.schema).hash });
    spec.mem_budget = unsafe { sift_f2s_build_mem(sc_ptr) };
    spec.meta_epoch = gen_val;
    spec.topk = sc.topk as u8;
    spec.store_l0 = sc.store_l0;
    spec.row_filter = !sc.predicate.is_null();
    spec.legacy_f2 = minor < SIFT_F2_FMT_2_3 as i32;
    spec.opt_stream_v2 = minor >= SIFT_F2_FMT_2_4 as i32 && sift_pg_w6b_opt_stream_v2_allowed();
    spec_copy_shape(spec, sc);
    spec.extra_leaf = [-1; 3];
    for q in 1..sc.nrings.clamp(0, 4) as usize {
        spec.extra_leaf[q - 1] = sc.ring_leaf[q - 1] as i16;
    }
    for d in 0..usize::from(sc.shape.ndims).min(8) {
        spec.dim_desc[d] = unsafe { *(&raw const sc.dim_desc[d]) };
    }
    if !sc.spec.is_null() {
        let mut stamp = [[0u8; 16]; 3];
        let mut why = 0i32;
        let nj = unsafe { sift_pg_scope_njournals(sc.spec.cast()) }.clamp(0, 3) as usize;
        unsafe {
            pg_rs_call(rel, |eb| {
                sift_pg_w6a_scope_take(rel, sc.ord, snap, stamp.as_mut_ptr().cast(), &mut why, eb)
            })
        };
        if why != SIFT_CONN_OK {
            let xmin = unsafe { *(snap.byte_add(4).cast::<u32>()) };
            for s in &mut stamp[..nj] {
                let lineage = u64::from_ne_bytes(s[0..8].try_into().unwrap_or([0; 8]));
                if lineage == 0 {
                    *s = [0; 16];
                    s[8..12].copy_from_slice(&xmin.to_ne_bytes());
                }
            }
        }
        for j in 0..nj {
            spec.stamps[j].raw[..16].copy_from_slice(&stamp[j]);
        }
    }
    if sc.time_leaf >= 0 {
        spec.flags |= SIFT_SMETA_ENTITY_MONTH;
    }
    if sc.shape.ndsets > 0 {
        spec.flags |= SIFT_SMETA_DSETS;
    }
    if !sc.spec.is_null() && unsafe { sift_pg_pairs_multiset(rel.cast(), sc.spec.cast()) } {
        spec.flags |= SIFT_SMETA_MULTISET;
    }
}

pub(super) fn is_key_order_leaf(store: &CF2Store, leaf: i32) -> bool {
    for k in 0..store.nkey.clamp(0, 8) as usize {
        if i32::from(store.key_cols[k]) == leaf {
            return true;
        }
    }
    false
}

pub(super) fn detect_dual_excl_leaf(
    shapes: &CF2sShapes,
    store: &CF2Store,
    cfg: &CScopeCfgFull,
) -> i16 {
    let mut cands = Vec::<CDualExclCand>::with_capacity(store.ncols.max(1) as usize);
    let cols = unsafe { (*store.schema).cols };
    let direct_fn = shapes.direct.unwrap();
    let shape_fn = shapes.shape.unwrap();
    for i in 0..store.ncols.max(0) {
        let d = unsafe { &*cols.add(i as usize) };
        let is_ts = d.r#type == SIFT_COLT_TIMESTAMPTZ
            || d.r#type == SIFT_COLT_TIMESTAMP
            || d.r#type == SIFT_COLT_DATE;
        if i == cfg.member_leaf
            || i == cfg.time_leaf
            || is_key_order_leaf(store, i)
            || !unsafe { sift_f2s_kept(core::ptr::from_ref(store).cast(), cfg.spec.cast(), i) }
            || !unsafe { sift_f2s_plain_leaf(core::ptr::from_ref(d).cast()) }
            || d.store != SIFT_COLS_INT
            || (!is_ts && d.r#type != SIFT_COLT_BOOL)
            || !unsafe { direct_fn(shapes.arg, i) }
        {
            continue;
        }
        let mut sh = CScopeLeafShape::default();
        unsafe { shape_fn(shapes.arg, i, &mut sh) };
        cands.push(CDualExclCand {
            leaf: i as i16,
            is_ts,
            pad: [0; 5],
            nrows: sh.nrows,
            nnull: sh.nnull,
        });
    }
    unsafe { sift_rs_f2b_select_dual_excl(cands.as_ptr(), cands.len() as u32) }
}

pub(super) fn pick_rings(
    shapes: &CF2sShapes,
    cfg: &mut CScopeCfgFull,
    store: &CF2Store,
    spec: &mut CScopeBuildSpec,
) {
    if cfg.time_leaf < 0 || cfg.explicit_rings {
        return;
    }
    let mut cand = Vec::<SiftScopeRingCandC>::with_capacity(store.ncols.max(1) as usize);
    let cols = unsafe { (*store.schema).cols };
    let direct_fn = shapes.direct.unwrap();
    let shape_fn = shapes.shape.unwrap();
    for i in 0..store.ncols.max(0) {
        let d = unsafe { &*cols.add(i as usize) };
        let kind = unsafe { sift_f2s_ring_kind(core::ptr::from_ref(d).cast()) };
        if kind == 0
            || i == cfg.member_leaf
            || i == cfg.time_leaf
            || !unsafe { sift_f2s_kept(core::ptr::from_ref(store).cast(), cfg.spec.cast(), i) }
            || !unsafe { direct_fn(shapes.arg, i) }
        {
            continue;
        }
        let mut sh = CScopeLeafShape::default();
        unsafe { shape_fn(shapes.arg, i, &mut sh) };
        if kind == SIFT_RING_KIND_ORDINAL as i32
            && sh.nrise * 100 < sh.nzones * SIFT_SCOPE_RING_RISING_PCT
        {
            continue;
        }
        let mut c = SiftScopeRingCandC::default();
        c.leaf = i as i16;
        c.kind = kind as u8;
        c.nrows = sh.nrows;
        c.nnull = sh.nnull;
        cand.push(c);
    }
    cfg.nrings = unsafe {
        sift_scope_rings_pick(
            core::ptr::from_mut(spec).cast(),
            cand.as_ptr(),
            cand.len() as u32,
        )
    } as i32;
    for q in 1..cfg.nrings.clamp(0, 4) as usize {
        cfg.ring_leaf[q - 1] = i32::from(spec.extra_leaf[q - 1]);
        let col = unsafe { &*cols.add(cfg.ring_leaf[q - 1] as usize) };
        cfg.ring_unit[q - 1] = if col.r#type == SIFT_COLT_DATE {
            USECS_PER_DAY
        } else {
            1
        };
    }
}

/// Replaces `sift_f2s_decide` (`src/col/f2/scope/build.c`).
pub(crate) unsafe fn sift_f2s_decide(
    shapes_ptr: *const CF2sShapes,
    cfg_ptr: *mut CScopeCfgFull,
    store_ptr: *const CF2Store,
    cluster: u32,
    spec: &mut CScopeBuildSpec,
) -> i16 {
    let (shapes, cfg, store) = unsafe { (&*shapes_ptr, &mut *cfg_ptr, &*store_ptr) };
    pick_rings(shapes, cfg, store, spec);
    spec.flags |= cluster;
    let excl_leaf = if spec.store_l0 || spec.row_filter {
        -1
    } else {
        detect_dual_excl_leaf(shapes, store, cfg)
    };
    if excl_leaf >= 0 {
        spec.flags |= SIFT_SMETA_DUAL_EXCL;
        spec.null_filter_leaf = excl_leaf;
    }
    excl_leaf
}

unsafe extern "C" fn parts_direct(arg: *mut c_void, leaf: i32) -> bool {
    let scan = unsafe { &*arg.cast::<CScopeCursor>() };
    let stats = scan.stats.cast::<CScopeLeafStats>();
    !unsafe { sift_pg_store_is_table(scan.store) }
        || !unsafe { (*stats.add(leaf as usize)).inexact }
}

unsafe extern "C" fn parts_shape(arg: *mut c_void, leaf: i32, sh: *mut CScopeLeafShape) {
    let scan = unsafe { &*arg.cast::<CScopeCursor>() };
    let stats = scan.stats.cast::<CScopeLeafStats>();
    unsafe { *sh = (*stats.add(leaf as usize)).shape };
}

pub(super) fn infer_shapes(scan: &mut CScopeCursor, spec: &CScopeBuildSpec) {
    let store = unsafe { &*scan.store.cast::<CF2Store>() };
    let cfg = unsafe { &*scan.cfg.cast::<CScopeCfgFull>() };
    unsafe {
        Phase::InferShapes.visit();
        sift_f2s_cursor_begin_pass(core::ptr::from_mut(scan).cast());
        let mut eb = SiftErrBuf::zeroed();
        scan.stats = sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            store.ncols.max(1) as usize * size_of::<CScopeLeafStats>(),
            8,
            true,
            &mut eb,
        );
    }
    let stats = scan.stats.cast::<CScopeLeafStats>();
    let cols = unsafe { (*store.schema).cols };
    for l in 0..store.ncols.max(0) {
        let d = unsafe { &*cols.add(l as usize) };
        let ring = cfg.time_leaf >= 0
            && !cfg.explicit_rings
            && unsafe { sift_f2s_ring_kind(core::ptr::from_ref(d).cast()) } != 0;
        let excl = !spec.store_l0
            && !spec.row_filter
            && (d.r#type == SIFT_COLT_TIMESTAMPTZ
                || d.r#type == SIFT_COLT_TIMESTAMP
                || d.r#type == SIFT_COLT_DATE
                || d.r#type == SIFT_COLT_BOOL);
        let st = unsafe { &mut *stats.add(l as usize) };
        st.dimension = unsafe { sift_f2s_dim_zones(store, cfg, l) };
        st.shape_needed = st.dimension
            || ((ring || excl)
                && l != cfg.member_leaf
                && l != cfg.time_leaf
                && unsafe { sift_f2s_kept(core::ptr::from_ref(store).cast(), cfg.spec.cast(), l) });
    }
    let nparts = unsafe { (*scan.input).nparts };
    for i in 0..nparts {
        let p = unsafe { sift_f2s_cursor_part(core::ptr::from_mut(scan).cast(), i) };
        let s = unsafe { (*p).s.cast::<CScopeSlotFull>() };
        for l in 0..store.ncols.max(0) {
            unsafe { (*stats.add(l as usize)).inexact |= !sift_f2s_dim_leaf_exact_all(p, l) };
        }
        let ng = unsafe { (*s).ng };
        for g in 0..ng {
            let rows = u32::from(unsafe { (*sift_f2s_slot_gdesc(p, s.cast(), g)).nrows });
            for l in 0..store.ncols.max(0) {
                let st = unsafe { &mut *stats.add(l as usize) };
                if !st.shape_needed {
                    continue;
                }
                let z = unsafe { sift_f2s_slot_zone(p, s.cast(), l, g) };
                let mut acc = CLeafShapeAcc {
                    nrows: st.shape.nrows,
                    nnull: st.shape.nnull,
                    nzones: st.shape.nzones,
                    nrise: st.shape.nrise,
                    min: st.min,
                    max: st.max,
                    prev: st.prev,
                    has_range: st.range,
                    started: st.started,
                    present: st.present,
                    absent: st.absent,
                    pad: 0,
                };
                (sift_rs_f2b_leaf_shape_step(
                    &mut acc,
                    rows,
                    z.nnull,
                    z.flags,
                    z.lo_bits as i64,
                    z.hi_bits as i64,
                ));
                st.shape = CScopeLeafShape {
                    nrows: acc.nrows,
                    nnull: acc.nnull,
                    nzones: acc.nzones,
                    nrise: acc.nrise,
                };
                st.min = acc.min;
                st.max = acc.max;
                st.prev = acc.prev;
                st.range = acc.has_range;
                st.started = acc.started;
                st.present = acc.present;
                st.absent = acc.absent;
                #[cfg(feature = "testing")]
                {
                    scan.dim_zones += u64::from(st.dimension);
                }
            }
        }
    }
    unsafe { sift_f2s_cursor_close(core::ptr::from_mut(scan).cast()) };
}

pub(super) unsafe fn f2s_clustering(scan: &mut CScopeCursor, pm: *const SiftScopePairMapC) -> u32 {
    let want = unsafe { sift_spm_cluster_auto(pm) };
    let total = unsafe { (*scan.input).granules };
    Phase::Clustering.visit();
    if want == 0 || total == 0 {
        return 0;
    }
    let step = (total / CLUSTER_SAMPLE_GRANULES).max(1);
    let nsample = (total + step - 1) / step;
    let limit = u64::from(nsample) * u64::from(unsafe { (*pm).nkeys / 8 }.max(2));
    let mut runs = vec![
        CEntHome {
            entity_id: 0,
            home: 0
        };
        SIFT_GRANULE_ROWS
    ];
    let mut homes = 0u64;
    let mut g = 0u32;
    while g < total {
        let idx = unsafe { sift_f2s_cursor_find(core::ptr::from_mut(scan).cast(), g) };
        let p = unsafe { sift_f2s_cursor_part(core::ptr::from_mut(scan).cast(), idx) };
        let src = unsafe { sift_f2s_source(p) };
        let n = unsafe { src_runs(src.arg, g, runs.as_mut_ptr()) };
        let h: Vec<i64> = runs[..n as usize].iter().map(|r| r.home).collect();
        homes += u64::from(unsafe { sift_rs_f2b_distinct_i64_count(h.as_ptr(), n) });
        if homes > limit {
            break;
        }
        g = g.saturating_add(step);
    }
    if homes <= limit { want } else { 0 }
}

/// Replaces `sift_f2s_prepare_table_build` (`src/col/f2/scope/build.c`).
pub(crate) unsafe fn sift_f2s_prepare_table_build(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) {
    let mut store = ptr::null_mut();
    let storage = CScopeStorageFull {
        base: heap.cast(),
        summaries: index.cast(),
        summary_gen: 0,
        build: ptr::null_mut(),
        publication_cost: 0,
    };
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(heap, |eb| sift_pg_f2_store_open(heap, &mut store, eb));
        pg_rs_call(heap, |eb| sift_pg_w6b_tbl_flush_and_fold(heap, false, eb));
        sift_f2s_storage_cfg((&raw const storage).cast(), store.cast(), 0, &mut cfg);
        if !sift_f2s_table_deltas_clear(heap, store.cast(), &cfg) {
            pg_rs_call(heap, |eb| sift_pg_w6b_tbl_flush_and_fold(heap, true, eb));
        }
    }
}

/// Replaces `sift_f2s_input_buildable` (`src/col/f2/scope/build.c`).
pub(crate) unsafe extern "C" fn sift_f2s_input_buildable(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    cfg_ptr: *const CScopeCfgFull,
    mr_ptr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
    input: *mut c_void,
) -> bool {
    let (cfg, mr) = unsafe { (&*cfg_ptr, &*mr_ptr) };
    Phase::InputBuildable.visit();
    if !unsafe { sift_pg_store_is_table(store) } {
        return true;
    }
    if cfg.owner.is_null() {
        if !input.is_null() && unsafe { (*input.cast::<CScopeInput>()).has_l0 } {
            return false;
        }
        for i in 0..mr.n.max(0) as usize {
            if unsafe { sift_pg_w5b_part_l0_head(rel, mr.entries.byte_add(i * 192).cast()) }
                != INVALID_BLOCK_NUMBER
            {
                return false;
            }
        }
    }
    let mut scan: CScopeCursor = unsafe { core::mem::zeroed() };
    scan.rel = rel;
    scan.store = store;
    scan.heap = heap;
    scan.cfg = cfg_ptr.cast();
    scan.snap = snap;
    scan.input = input.cast();
    unsafe {
        let cur = sift_host_current_mcxt();
        pg_rs_call(rel, |eb| {
            sift_pg_mcxt_create(
                cur,
                c"sift scope build check".as_ptr(),
                false,
                &mut scan.cx,
                eb,
            )
        });
        if input.is_null() {
            sift_f2s_capture((&raw mut scan).cast(), mr_ptr.cast(), 0);
        }
    }
    let nparts = unsafe { (*scan.input).nparts };
    let mut ok = true;
    for i in 0..nparts {
        if !ok {
            break;
        }
        ok = unsafe { sift_f2s_parts_exact(sift_f2s_cursor_part((&raw mut scan).cast(), i)) };
    }
    unsafe {
        sift_f2s_cursor_close((&raw mut scan).cast());
        pg_rs_call(rel, |eb| sift_host_pg_mcxt_delete(scan.cx, eb));
    }
    ok && if !cfg.owner.is_null() {
        unsafe { sift_f2s_cfg_deltas_clear(rel, store.cast(), cfg_ptr, ptr::null(), mr.version) }
    } else {
        unsafe { sift_f2s_deltas_clear(rel, store.cast(), cfg.ord, mr.version) }
    }
}

/// Replaces `sift_f2s_buildable` (`src/col/f2/scope/build.c`).
pub(crate) unsafe fn sift_f2s_buildable(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    cfg: *const CScopeCfgFull,
    mr: *const CManifestRead,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    unsafe { sift_f2s_input_buildable(heap, rel, store, cfg, mr, snap, ptr::null_mut()) }
}

unsafe extern "C" fn part_run_shape_cb(
    arg: *mut c_void,
    slot_idx: u32,
    ng_out: *mut u32,
    rows_out: *mut u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*arg.cast::<CScopeParts>() };
    let first = unsafe { &*p.s.cast::<CScopeSlotFull>().add(slot_idx as usize) };
    unsafe {
        Phase::PartRunsRows.visit();
        sift_f2s_part_shape(
            p.rel,
            (&raw const first.d).cast(),
            first.part_id as u32,
            ng_out,
            rows_out,
        );
    }
    SiftStatus::Ok
}

unsafe extern "C" fn part_run_gran_cb(
    arg: *mut c_void,
    slot_idx: u32,
    g: u32,
    rows_out: *mut u64,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*arg.cast::<CScopeParts>() };
    let slot = unsafe { p.s.cast::<CScopeSlotFull>().add(slot_idx as usize) };
    unsafe { *rows_out = u64::from((*sift_f2s_slot_gdesc(arg.cast(), slot.cast(), g)).nrows) };
    SiftStatus::Ok
}

/// Replaces `sift_f2s_parts_rows` (`src/col/f2/scope/build.c`).
pub(crate) unsafe extern "C" fn sift_f2s_parts_rows(p_ptr: *mut CScopeParts) -> u64 {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let p = &*p_ptr;
        Phase::PartsRows.visit();
        let n = p.n.max(0) as usize;
        let mut slots = Vec::<CPartRunSlot>::with_capacity(n.max(1));
        let raw = p.s.cast::<CScopeSlotFull>();
        for (i, s) in sift_pg_base::guard::opt_slice(raw, n).iter().enumerate() {
            slots.push(CPartRunSlot {
                part_gen: s.part_gen,
                slot_idx: i as u32,
                phys_first: s.phys_first,
                ng: s.ng,
                pad: 0,
            });
        }
        let mut rows = 0u64;

        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_sum_part_runs_rows(
                slots.as_ptr(),
                n as u32,
                part_run_shape_cb,
                part_run_gran_cb,
                p_ptr.cast(),
                &mut rows,
            )
        });

        p.lazy_extra_rows + rows
    }
}

/// Replaces `sift_f2s_granule_done` (`src/col/f2/scope/build.c`).
pub(crate) unsafe fn sift_f2s_granule_done(
    p_ptr: *mut CScopeParts,
    slot_ptr: *mut CScopeSlotFull,
    g: u32,
) {
    let (p, slot) = unsafe { (&*p_ptr, &*slot_ptr) };
    let rows = u32::from(unsafe { (*sift_f2s_slot_gdesc(p_ptr, slot_ptr.cast(), g)).nrows });
    let report = unsafe { (*p.sc.cast::<CScopeCfgFull>()).report_progress };
    let blocks = if report {
        let pages = u64::from(slot.d.nbytes).div_ceil(super::SIFT_PAGE_PAYLOAD as u64);
        sift_rs_f2b_apportion_pages(pages, g, slot.ng)
    } else {
        0
    };
    sift_pg_w6b_granule_progress(rows, blocks, report);
}

pub(super) fn build_serial(
    scan: &mut CScopeCursor,
    excl_leaf: i32,
    spec: &CScopeBuildSpec,
    dim_plan: &CScopeDimPlan,
) {
    let mut mem: CMemTracker = unsafe { core::mem::zeroed() };
    unsafe {
        Phase::BuildSerial.visit();
        sift_pg_w6b_mem_init_sub(
            &mut mem,
            c"scope_serial_scan".as_ptr(),
            scan.cx,
            spec.mem_budget,
        );
    }
    let b = unsafe { sift_scope_build_begin(spec, scan.pm.cast()) };
    let granules = unsafe { (*scan.input).granules };
    unsafe {
        sift_f2s_dims_seed(b, core::ptr::from_ref(dim_plan).cast());
        sift_f2s_scan(
            core::ptr::from_mut(scan).cast(),
            b,
            excl_leaf,
            core::ptr::from_ref(dim_plan).cast(),
            0,
            granules,
            (&raw mut mem).cast(),
        );
        #[cfg(feature = "testing")]
        sift_pg_w6b_note_granule_visits(scan.granule_visits);
        if sift_pg_w6a_maint_step_lock_waiter() {
            sift_scope_build_abort(b);
        } else {
            let mut lc_buf: StringInfoDataC = core::mem::zeroed();
            sift_f2s_list_cube_attach(
                core::ptr::from_mut(scan).cast(),
                b,
                spec.legacy_f2,
                excl_leaf,
                0,
                granules,
                0,
                0,
                (&raw mut lc_buf).cast(),
            );
            if (*scan.cfg.cast::<CScopeCfgFull>()).report_progress {
                sift_pg_w6b_progress_phase(SIFT_F2_PHASE_SCOPE);
            }
            sift_scope_build_end(b, ptr::null_mut(), sift_pg_w6b_build_stats_ptr());
            if !lc_buf.data.is_null() {
                sift_host_free(lc_buf.data);
            }
        }
        sift_pg_w6b_mem_end(&mut mem);
    }
}

unsafe extern "C" fn copy_handoff(
    arg: *mut c_void,
    sec_ptr: *const SiftScopeSectionC,
    off: u64,
    len: u64,
) -> bool {
    let sec = unsafe { &*sec_ptr };
    if sec.read as *const () as usize != sift_handoff_read as *const () as usize {
        return false;
    }
    let lz4 = unsafe { sec.arg.byte_add(16) };
    unsafe { sift_scpool_copy_blocks(arg, lz4, sec.off + off, len) }
}
