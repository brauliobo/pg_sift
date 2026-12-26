//! Pure-Rust helpers backing the `SIFT_TESTING` SQL inspection functions
//! (replaces logic in `src/col/f2/scope/test.c`).

#![cfg(feature = "testing")]

use super::pg_host::{
    sift_pg_manifest_read_range, sift_pg_plan_cache_get, sift_pg_rel_locator, sift_pg_w6a_md5_hex,
    sift_pg_w6a_plan_ensure_hydrated, sift_pg_w6a_si_append,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use std::fmt::Write as _;

use sift_abi::pg::USECS_PER_DAY;

use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeGranRefC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC,
    SiftScopeMonthCellC, SiftScopeNeedMaskC, SiftScopeNewestC, SiftScopePairMapC,
    SiftScopeQueryNeedsC, SiftScopeTopKDescC, StringInfoDataC,
};
use crate::f2::cube::cube::{sift_scube_free, sift_scube_free_tables};
use crate::f2::cube::dayblock::sift_scope_year_of;
use crate::f2::cube::route_api::object::{
    sift_scope_key_cube, sift_scope_key_refs, sift_scope_key_year_cube, sift_scope_l2_find,
    sift_scope_meta_close, sift_scope_slice_cube,
};
use crate::f2::cube::route_api::{
    sift_scope_latest_ring, sift_scope_monthmap_bucket_granules, sift_scope_monthmap_buckets,
    sift_scope_monthmap_ngranules, sift_scope_monthmap_nmonths, sift_scope_topk_get,
    sift_scope_topk_get_ring,
};
use crate::f2::cube::topk::{sift_scope_ring_partial, sift_scope_ring_present};
use crate::f2_storage::cube_fit::sift_scope_key_dayrange_cube;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::INVALID_BLOCK_NUMBER;
use super::absorb_rt::sift_pg_f2_store_open;
use super::build_rt::sift_scope_storage_build;
use super::cfg_api::sift_f2s_cfg_options;
use super::cfg_structs::CScopeCfgFull;
use super::dims_rt::sift_f2s_dims_of;
use super::ent_cb_rt::sift_f2s_entity;
use super::ent_rt::sift_f2s_parts_new;
use super::named_parts::sift_f2s_named_parts;
use super::ops_api::sift_f2s_parts_meta;
use super::over_rt::sift_f2s_overlay_open;
use super::pg_leaf::sift_pg_stringinfo_init;
use super::scope_open_rt::sift_f2s_cfg_rings_of;
use super::storage_api::{
    sift_scope_storage_open, sift_scope_storage_publish, sift_scope_storage_ref,
};
use super::store_structs::CManifestRead;
use super::structs::{CScopeHandle, CScopeParts};
use super::w5a_structs::{CPlanSnapshot, CScopeSlotFull};
use super::w6_externs::{
    scope_bytes_read as sift_scope_bytes_read,
    scope_l2_month_dir_off as sift_scope_l2_month_dir_off, scope_root_at as sift_scope_root_at,
};
use super::w6_structs::{CScopeOptions, CScopeStorageFull, with_refreshes};

#[allow(unused_imports)]
use crate::f2::consts::SIFT_L2_CELL_REL;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_L2_HAS_MONTHS;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_L2_PART_LOCAL;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_L2_SINGLE_L1;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SMETA_L0_OFF64;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SMETA_L1_OFF64;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SMETA_LIST_CUBE;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_SMETA_OFF64;
use crate::f2::scope::common::SIFT_L2_HAS_MONTHMAP;
use crate::f2::scope::common::SIFT_L2_REL_OFF;
use crate::f2::scope::common::SIFT_SCOPE_NO_MONTH;

use sift_pg_plan_cache_get as sift_pg_w4_plan_cache_get;
#[allow(dead_code)]
#[inline]
unsafe fn sift_scope_am_owner(storage: *const CScopeStorageFull) -> *mut c_void {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::scope::common`.
    unsafe { crate::f2::scope::common::sift_scope_am_owner(storage.cast()) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_v3_part_owner_at(m: *const SiftScopeMetaC, i: u32) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_v3_part_owner_at(m.cast(), i) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_v3_resolve_local(
    m: *const SiftScopeMetaC,
    owner: u64,
    base_g: u64,
    pgen: *mut u64,
    pgran: *mut u32,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_v3_resolve_local(m.cast(), owner, base_g, pgen, pgran) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_v3_unreachable_bytes(m: *const SiftScopeMetaC) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_v3_unreachable_bytes(m.cast()) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_scope_cube_live(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: *const SiftScopeQueryNeedsC,
    ent: *const c_void,
    out: *mut SiftScopeCubeAccC,
    st: *mut c_void,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scope_cube_live(m, r, q, ent, out, st.cast()) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_scope_ring_excl_mask(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ring: u32,
) -> u64 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_build::sift_scope_ring_excl_mask(m.cast(), r.cast(), ring) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_v3_key_months(m: *const SiftScopeMetaC, k: u32, out: *mut *mut i32) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_v3_key_months(m.cast(), k, out) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_scube_write(d: *mut StringInfoDataC, c: *const SiftScopeCubeAccC) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_scube_write(d.cast(), c) }
}

fn si_append(d: &mut StringInfoDataC, bytes: &[u8]) {
    if !bytes.is_empty() {
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                sift_pg_w6a_si_append(d, bytes.as_ptr().cast(), bytes.len() as i32, eb)
            })
        };
    }
}

unsafe fn put_cube(d: &mut StringInfoDataC, m: &SiftScopeMetaC, r: &SiftScopeL2RootC, month: i32) {
    let mut c: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
    if !unsafe { sift_scope_key_cube(m, r, month, &mut c) } {
        return;
    }
    si_append(d, &month.to_ne_bytes());
    unsafe {
        sift_scube_write(d, &c);
        sift_scube_free(&mut c);
    }
}

unsafe fn put_month_granules(d: &mut StringInfoDataC, m: &SiftScopeMetaC, r: &SiftScopeL2RootC) {
    let nref = unsafe { sift_scope_key_refs(m, r, ptr::null_mut()) };
    let nb = if unsafe { sift_scope_monthmap_ngranules(m, r) } == 0 {
        0
    } else {
        unsafe { sift_scope_monthmap_nmonths(m, r) }
    };
    let mut refs: Vec<SiftScopeGranRefC> =
        vec![unsafe { core::mem::zeroed() }; nref.max(1) as usize];
    let mut bk: Vec<SiftScopeMonthBucketC> =
        vec![unsafe { core::mem::zeroed() }; nb.max(1) as usize];
    let mut ords = vec![0u32; nref.max(1) as usize];
    let mut g = Vec::<u64>::new();
    let _ = unsafe { sift_scope_key_refs(m, r, refs.as_mut_ptr()) };
    let got_nb = if nb == 0 {
        0
    } else {
        unsafe { sift_scope_monthmap_buckets(m, r, bk.as_mut_ptr(), nb) }
    };
    for i in 0..got_nb as usize {
        let ng =
            unsafe { sift_scope_monthmap_bucket_granules(m, r, &bk[i], ords.as_mut_ptr(), nref) };
        for j in 0..ng as usize {
            let ord = ords[j];
            if ord < nref {
                g.push(
                    ((bk[i].month_id as u32 as u64) << 32)
                        | u64::from(refs[ord as usize].global_granule_idx),
                );
            }
        }
    }
    g.sort_unstable();
    if g.len() > 1 {
        let bytes = unsafe {
            core::slice::from_raw_parts(g.as_ptr().cast::<u8>(), g.len() * size_of::<u64>())
        };
        si_append(d, bytes);
    }
}

unsafe fn put_key_digest(d: &mut StringInfoDataC, m: &SiftScopeMetaC, k: u32) {
    let mut rbuf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
    let r = unsafe { &*sift_scope_root_at(m, k, &mut rbuf) };
    let mut v3_months: *mut i32 = ptr::null_mut();
    let nm = if (r.flags & SIFT_L2_PART_LOCAL) != 0 {
        unsafe { sift_v3_key_months(m, k, &mut v3_months) }
    } else {
        u32::from(r.nmonths)
    };
    let mask_flags = r.flags
        & !(SIFT_L2_SINGLE_L1
            | SIFT_L2_HAS_MONTHMAP
            | SIFT_L2_PART_LOCAL
            | SIFT_L2_HAS_MONTHS
            | SIFT_L2_REL_OFF
            | SIFT_L2_CELL_REL);
    let hdr = format!(
        "{} {} {} {} {} {:x}|",
        r.scope_key, r.row_count, r.time_min, r.time_max, nm, mask_flags
    );
    si_append(d, hdr.as_bytes());
    unsafe { put_cube(d, m, r, SIFT_SCOPE_NO_MONTH) };
    for i in 0..nm as usize {
        let mid = if !v3_months.is_null() {
            unsafe { *v3_months.add(i) }
        } else {
            let mut cell: SiftScopeMonthCellC = unsafe { core::mem::zeroed() };
            let off = unsafe { sift_scope_l2_month_dir_off(r) }
                + (i * size_of::<SiftScopeMonthCellC>()) as u64;
            unsafe {
                sift_scope_bytes_read(
                    &m.l2,
                    off,
                    size_of::<SiftScopeMonthCellC>(),
                    (&raw mut cell).cast(),
                )
            };
            cell.month_id
        };
        unsafe { put_cube(d, m, r, mid) };
        let mut c: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        if unsafe { sift_scope_key_year_cube(m, k, sift_scope_year_of(mid), true, &mut c) } {
            unsafe {
                sift_scube_write(d, &c);
                sift_scube_free(&mut c);
            }
        }
    }
    if !v3_months.is_null() {
        unsafe { crate::c_host::sift_host_free(v3_months.cast()) };
    }
    if m.hdr.time_leaf >= 0 {
        let mut c: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        if unsafe {
            sift_scope_key_dayrange_cube(
                (m as *const SiftScopeMetaC).cast(),
                k,
                i32::MIN / 2,
                i32::MAX / 2,
                &mut c,
            )
        } {
            unsafe {
                sift_scube_write(d, &c);
                sift_scube_free(&mut c);
            }
        } else if (r.flags & SIFT_L2_PART_LOCAL) != 0
            && unsafe { sift_scope_key_cube(m, r, SIFT_SCOPE_NO_MONTH, &mut c) }
        {
            unsafe {
                sift_scube_free_tables(&mut c);
                c.shape.ndims = 0;
                c.shape.nrollups = 0;
                c.shape.ndsets = 0;
                c.shape.dim_bins = false;
                sift_scube_write(d, &c);
                sift_scube_free(&mut c);
            }
        }
    }
    for ring in 0..u32::from(m.ntopk_rings) {
        let mut e: [SiftScopeNewestC; 64] = unsafe { core::mem::zeroed() };
        let n = if unsafe { sift_scope_ring_present((m as *const SiftScopeMetaC).cast(), r, ring) }
        {
            unsafe { sift_scope_topk_get_ring(m, r, ring, e.as_mut_ptr()) }
        } else {
            0
        };
        let partial = i32::from(n > 0 && unsafe { sift_scope_ring_partial(r, ring) });
        let emask = unsafe { sift_scope_ring_excl_mask(m, r, ring) };
        let s = format!("r{ring}:{n}:{partial}:{emask:x}|");
        si_append(d, s.as_bytes());
        if n > 0 {
            let bytes = unsafe {
                core::slice::from_raw_parts(
                    e.as_ptr().cast::<u8>(),
                    n as usize * size_of::<SiftScopeNewestC>(),
                )
            };
            si_append(d, bytes);
        }
    }
    unsafe { put_month_granules(d, m, r) };
}

/// Rust core for `sift_test_f2_scope_digest`.
pub(crate) unsafe extern "C" fn sift_rs_f2b_test_digest(
    m_ptr: *const SiftScopeMetaC,
    hex_out: *mut c_char,
) {
    let m = unsafe { &*m_ptr };
    let mut d: StringInfoDataC = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_stringinfo_init((&raw mut d).cast(), eb)
        })
    };
    let flags = m.hdr.flags
        & !(SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64 | SIFT_SMETA_LIST_CUBE);
    let head = format!(
        "{} {:x} {} {} {}|",
        m.hdr.nkeys, flags, m.hdr.total_granules, m.hdr.nparts, m.ntopk_rings
    );
    si_append(&mut d, head.as_bytes());
    for k in 0..m.hdr.nkeys {
        unsafe { put_key_digest(&mut d, m, k) };
    }
    for sec in [
        &m.ent_route,
        &m.member_keys,
        &m.pair_ckpt_v2,
        &m.entity_month,
    ] {
        if sec.len > 0 {
            let mut buf = vec![0u8; sec.len as usize];
            unsafe { sift_scope_bytes_read(sec, 0, buf.len(), buf.as_mut_ptr().cast()) };
            si_append(&mut d, &buf);
        }
    }
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_w6a_md5_hex(d.data, d.len as usize, hex_out, eb)
        })
    };
}

/// Rust core for `sift_test_f2_scope_info` formatting.
pub(crate) unsafe extern "C" fn sift_rs_f2b_test_info_fmt(
    sc_ptr: *const CScopeHandle,
    out: *mut StringInfoDataC,
) {
    let m = unsafe { &(*sc_ptr).meta };
    let mut chunks_packed = 0u64;
    if !m.chunk_reader.is_null() {
        let cr = m
            .chunk_reader
            .cast::<super::chunk_tree_types::CScopeChunkReader>();
        let nchunks = unsafe { (*cr).hdr.nchunks };
        for c in 0..usize::from(nchunks) {
            let ch = unsafe { &*(*cr).chunks.add(c) };
            chunks_packed += u64::from(ch.hot_len) + u64::from(ch.cold_len);
        }
    }
    let r = with_refreshes(|r| *r);
    let mut s = String::with_capacity(512);
    let _ = write!(
        s,
        "keys={} parts={} granules={} flags={:x} rings={} bytes={} chunks_packed={} \
         refreshes={}/{}/{} combined={} prebuilt={}/{}/{} parallel={} workers={} fused={} declined={} \
         reread_granules={} fused_sources={} merge_peak_bytes={} \
         sections=l0:{} l1:{} topk:{} monthmap:{} l2:{} keydir:{} dict:{} route:{} pair_ckpt_v2:{} member_postings:{}",
        m.hdr.nkeys,
        m.hdr.nparts,
        m.hdr.total_granules,
        m.hdr.flags,
        m.ntopk_rings,
        m.len,
        chunks_packed,
        r.full,
        r.parts,
        r.dirty,
        r.combined,
        r.prebuilt_flipped,
        r.prebuilt_patched,
        r.prebuilt_rebuilt,
        r.par_built,
        r.par_workers,
        r.fused,
        r.fused_declined,
        r.reread_granules,
        r.fused_sources,
        r.merge_peak_bytes,
        m.l0.len,
        m.l1.len,
        m.topk.len,
        m.monthmap.len,
        m.l2.len,
        m.keydir.len,
        m.dict.len,
        m.ent_route.len,
        m.pair_ckpt_v2.len,
        m.member_postings.len,
    );
    unsafe { si_append(&mut *out, s.as_bytes()) };
}

/// Rust core for `sift_test_scope_storage` (returns false if an invariant fails with `err_out`).
pub(crate) unsafe extern "C" fn sift_rs_f2b_test_storage(
    storage_ptr: *const CScopeStorageFull,
    fact: *mut c_void,
    options_ptr: *const CScopeOptions,
    pairs: *mut SiftScopePairMapC,
    snap: *mut c_void,
    do_build: bool,
    out: *mut StringInfoDataC,
    err_msg_out: *mut *const c_char,
) -> bool {
    let storage = unsafe { &*storage_ptr };
    if do_build {
        let existing = unsafe { sift_scope_storage_ref(storage_ptr.cast(), ptr::null(), 0) };
        let expected = if !existing.is_null() {
            unsafe { *existing }
        } else {
            unsafe { core::mem::zeroed() }
        };
        let mut parts: CManifestRead = unsafe { core::mem::zeroed() };
        // SAFETY: opens manifest range, store, and fills scope config options.
        unsafe {
            pg_rs_call(storage.base, |eb| {
                sift_pg_manifest_read_range(storage.base, &mut parts, eb)
            });
        }
        let (store, mut cfg) = unsafe { open_store_and_cfg(&storage, options_ptr) };
        unsafe {
            cfg.owner = sift_scope_am_owner(storage_ptr);
            let mut built = sift_scope_storage_build(
                storage_ptr,
                fact,
                store.cast(),
                &cfg,
                &parts,
                pairs,
                snap,
                ptr::null_mut(),
            );
            if !sift_scope_storage_publish(storage_ptr.cast(), &mut built, &expected) {
                *err_msg_out = c"scope storage test could not publish the cube".as_ptr();
                return false;
            }
        }
    }
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let mut rbuf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
    let mut cube: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
    let root =
        if unsafe { sift_scope_storage_open(storage_ptr.cast(), 0, (&raw mut meta).cast(), 0) } {
            unsafe { sift_scope_l2_find(&meta, 1, &mut rbuf) }
        } else {
            ptr::null()
        };
    if root.is_null()
        || !unsafe { sift_scope_key_cube(&meta, root, SIFT_SCOPE_NO_MONTH, &mut cube) }
    {
        if !root.is_null() {
            unsafe { sift_scope_meta_close(&mut meta) };
        }
        unsafe { *err_msg_out = c"scope storage test could not read the published cube".as_ptr() };
        return false;
    }
    let nrefs = unsafe { sift_scope_key_refs(&meta, root, ptr::null_mut()) };
    let mut refs: Vec<SiftScopeGranRefC> =
        vec![unsafe { core::mem::zeroed() }; nrefs.max(1) as usize];
    let _ = unsafe { sift_scope_key_refs(&meta, root, refs.as_mut_ptr()) };
    let (mut slice_rows, mut slice_sum) = (0u64, 0i64);
    for i in 0..nrefs as usize {
        let mut slice: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        if refs[i].slice_id == u32::MAX
            || !unsafe { sift_scope_slice_cube(&meta, refs[i].slice_id, &mut slice) }
        {
            unsafe {
                sift_scube_free(&mut cube);
                sift_scope_meta_close(&mut meta);
                *err_msg_out = c"scope storage test could not read a level-0 cube".as_ptr();
            }
            return false;
        }
        slice_rows += slice.row_count;
        slice_sum += unsafe { (*slice.leaf).sum.lo as i64 };
        unsafe { sift_scube_free(&mut slice) };
    }
    let mut rings: SiftScopeTopKDescC = unsafe { core::mem::zeroed() };
    if meta.ntopk_rings > 1 {
        unsafe {
            ptr::copy_nonoverlapping(
                meta.hdr.reserved.as_ptr().cast::<u8>(),
                (&raw mut rings).cast::<u8>(),
                size_of::<SiftScopeTopKDescC>(),
            );
        }
    }
    let mut ring_buf: [SiftScopeNewestC; 64] = unsafe { core::mem::zeroed() };
    let topk_got = unsafe { sift_scope_topk_get(&meta, root, ring_buf.as_mut_ptr()) };
    let leaf0 = unsafe { &*cube.leaf };
    let mm =
        unsafe { &*(&raw const meta.map_meas).cast::<super::cfg_structs::CScopeMapMeasures>() };
    let map_n = mm.n;
    let map_bins = u8::from(mm.entry[0].has_bins);
    let ring_leaf = if meta.ntopk_rings > 1 {
        i32::from(rings.extra_leaf[0])
    } else {
        -1
    };
    let mut json = format!(
        "{{\"rows\":{},\"sum\":{},\"slice_rows\":{},\"slice_sum\":{},\"dims\":{},\"measures\":{},\
         \"map_measures\":{},\"map_bins\":{},\"ring_leaf\":{},\"topk\":{},\"stored_topk\":{},\
         \"bins\":[{},{},{},{},{}]",
        cube.row_count,
        leaf0.sum.lo as i64,
        slice_rows,
        slice_sum,
        cube.shape.ndims,
        cube.shape.nmeas,
        map_n,
        map_bins,
        ring_leaf,
        topk_got,
        meta.hdr.topk,
        leaf0.bin_n[0],
        leaf0.bin_n[1],
        leaf0.bin_n[2],
        leaf0.bin_n[3],
        leaf0.bin_n[4],
    );
    if !do_build {
        let _store: *mut c_void = ptr::null_mut();
        let mut plan: *const CPlanSnapshot = ptr::null();
        let (store, mut cfg) = unsafe { open_store_and_cfg(&storage, options_ptr) };
        // SAFETY: hydrates plan cache for `storage.base`.
        unsafe {
            pg_rs_call(storage.base, |eb| {
                sift_pg_w4_plan_cache_get(storage.base, &mut plan, eb)
            });
            pg_rs_call(storage.base, |eb| {
                sift_pg_w6a_plan_ensure_hydrated(storage.base, &mut plan, eb)
            });
        }
        unsafe {
            sift_f2s_cfg_rings_of(&mut cfg, store.cast(), &meta);
            sift_f2s_dims_of(&mut cfg, store.cast(), &meta);
            let p_raw = sift_f2s_parts_new(
                storage.base,
                store.cast(),
                fact,
                &cfg,
                snap,
                pairs.cast(),
                meta.hdr.nparts as i32,
            );
            let p = &mut *p_raw.cast::<CScopeParts>();
            p.pair_gen = meta.hdr.meta_epoch;
            sift_f2s_parts_meta(p_raw.cast(), (&raw const meta).cast());
            p.fkeys = &(*root).scope_key;
            p.nfkeys = 1;
            let low = if cfg.shape.nmeas >= 64 {
                u64::MAX
            } else {
                (1u64 << cfg.shape.nmeas) - 1
            };
            let high = if cfg.shape.nmeas > 64 {
                (1u64 << (cfg.shape.nmeas - 64)) - 1
            } else {
                0
            };
            let mut need: SiftScopeNeedMaskC = core::mem::zeroed();
            need.meas_mask.w = [low, high];
            need.dim_mask = (1u32 << cfg.shape.ndims) - 1;
            p.need = need;
            if sift_f2s_named_parts(p_raw.cast(), plan.cast(), (&raw const meta).cast()) != 0
                || !sift_f2s_overlay_open(p_raw.cast(), plan, &meta)
            {
                sift_scube_free(&mut cube);
                sift_scope_meta_close(&mut meta);
                *err_msg_out = c"scope storage test could not open the overlay".as_ptr();
                return false;
            }
            let slots = p.s.cast::<CScopeSlotFull>();
            for i in 0..p.n.max(0) as usize {
                let slot = &mut *slots.add(i);
                slot.dirty =
                    slot.part_gen != 0 && (slot.d.dv_blk != INVALID_BLOCK_NUMBER || slot.unseen);
                p.any_dirty |= slot.dirty;
            }
            let entity = sift_f2s_entity(p_raw);
            let mut q: SiftScopeQueryNeedsC = core::mem::zeroed();
            q.minmax = true;
            q.month = SIFT_SCOPE_NO_MONTH;
            let mut live: SiftScopeCubeAccC = core::mem::zeroed();
            if !sift_scope_cube_live(
                &meta,
                root,
                &q,
                (&raw const entity).cast(),
                &mut live,
                ptr::null_mut(),
            ) {
                sift_scube_free(&mut cube);
                sift_scope_meta_close(&mut meta);
                *err_msg_out = c"scope storage test could not read the live cube".as_ptr();
                return false;
            }
            let mut newest: [SiftScopeNewestC; 6] = core::mem::zeroed();
            let mut from_ring = 0u32;
            let mut time_sum = 0i64;
            let mut extra_sum = 0i64;
            let mut read_ring = |ring: u32, buf: &mut [SiftScopeNewestC; 6]| -> u32 {
                // SAFETY: reads up to 6 entries from `ring` for `entity`.
                {
                    sift_scope_latest_ring(
                        &meta,
                        root,
                        ring,
                        6,
                        true,
                        (&raw const entity).cast(),
                        buf.as_mut_ptr(),
                        &mut from_ring,
                        ptr::null_mut(),
                    )
                }
            };
            let n0 = read_ring(0, &mut newest);
            for item in newest.iter().take(n0 as usize) {
                time_sum += item.time / USECS_PER_DAY;
            }
            if cfg.nrings > 1 {
                let n1 = read_ring(1, &mut newest);
                for item in newest.iter().take(n1 as usize) {
                    extra_sum += item.time;
                }
            }
            let _ = write!(
                json,
                ",\"live_rows\":{},\"live_sum\":{},\"latest_days\":{},\"latest_extra\":{}",
                live.row_count,
                (*live.leaf).sum.lo as i64,
                time_sum,
                extra_sum,
            );
            sift_scube_free(&mut live);
        }
    }
    json.push('}');
    unsafe {
        si_append(&mut *out, json.as_bytes());
        sift_scube_free(&mut cube);
        sift_scope_meta_close(&mut meta);
    }
    true
}

use crate::f2::scope::common::SIFT_SMETA_NATIVE_V3;

pub(crate) unsafe fn sift_rs_f2b_test_v3_info(
    m_ptr: *const SiftScopeMetaC,
    out_i64: *mut i64,
    is_v3_out: *mut bool,
) {
    let meta = unsafe { &*m_ptr };
    let is_v3 = (meta.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
    if is_v3 && meta.hdr.nparts > 0 {
        let mut pe: crate::f2::cube::abi::SiftScopePartMapEntryC = unsafe { core::mem::zeroed() };
        let (mut pgen, mut pgran) = (0u64, 0u32);
        unsafe {
            let _ = super::w6_externs::scope_part_at(m_ptr, 0, &mut pe);
            let owner = sift_v3_part_owner_at(m_ptr, 0);
            let _ = sift_v3_resolve_local(
                m_ptr,
                owner,
                u64::from(pe.base_granule_idx),
                &mut pgen,
                &mut pgran,
            );
        }
    }
    let mut part_local = 0u64;
    for k in 0..meta.hdr.nkeys {
        let mut scratch: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
        let r = unsafe { sift_scope_root_at(m_ptr, k, &mut scratch) };
        if !r.is_null() && (unsafe { (*r).flags } & SIFT_L2_PART_LOCAL) != 0 {
            part_local += 1;
        }
    }
    unsafe {
        *is_v3_out = is_v3;
        let o = core::slice::from_raw_parts_mut(out_i64, 10);
        o[0] = i64::from(meta.hdr.version);
        o[1] = meta.root_v3.npartitions as i64;
        o[2] = meta.root_v3.live_granules as i64;
        o[3] = meta.part_dir.len as i64;
        o[4] = meta.part_cubes.len as i64;
        o[5] = meta.key_part_route.len as i64;
        o[6] = meta.l2.len as i64;
        o[7] = sift_v3_unreachable_bytes(m_ptr) as i64;
        o[8] = part_local as i64;
        o[9] = meta.len as i64;
    }
}

pub(crate) unsafe fn sift_rs_f2b_test_meta_linear(
    cx: *mut c_void,
    snap: *mut c_void,
    nparts: i32,
    ok_out: *mut bool,
) {
    let n = nparts.max(0) as usize;
    let mut plan: CPlanSnapshot = unsafe { core::mem::zeroed() };
    let mut parts: CScopeParts = unsafe { core::mem::zeroed() };
    let mut entries = vec![
        unsafe {
            core::mem::zeroed::<crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry>()
        };
        n.max(1)
    ];
    let mut tails = vec![
        unsafe {
            core::mem::zeroed::<crate::f2d_storage_ffi::abi_structs::CSiftPartTailView>()
        };
        n.max(1)
    ];
    let mut slots: Vec<CScopeSlotFull> = (0..n.max(1))
        .map(|_| unsafe { core::mem::zeroed() })
        .collect();
    let mut gens = vec![0u64; n.max(1)];
    plan.npartitions = nparts;
    plan.partitions = entries.as_ptr();
    plan.tails = tails.as_ptr();
    parts.s = slots.as_mut_ptr().cast();
    parts.n = nparts;
    parts.cap = nparts;
    parts.snap = snap;
    for i in 0..n {
        let pid = ((i + 1) * 7) as u64;
        entries[i].part_id = pid;
        tails[i].pd_head = if (i & 1) != 0 {
            (i + 10) as u32
        } else {
            INVALID_BLOCK_NUMBER
        };
        slots[i].part_id = pid;
        slots[i].part_gen = (i + 100) as u64;
        slots[i].d.part_gen = (i + 100) as u64;
        gens[i] = (i + 100) as u64;
    }
    unsafe {
        super::slot_meta_rt::sift_f2s_stored_visibility(&mut parts, &plan);
        super::io_api::sift_f2s_bridge_mark_replacements(
            (&raw mut parts).cast(),
            cx,
            gens.as_ptr(),
            n as u32,
        );
    }
    let mut ok = true;
    for i in 0..n {
        if !ok {
            break;
        }
        let mut d: crate::f2_derived_compact_ffi::SiftPartDesc = unsafe { core::mem::zeroed() };
        d.part_gen = gens[i] + 1_000_000;
        if slots[i].partition != i as i32 || slots[i].px_lazy != ((i & 1) != 0) {
            ok = false;
            break;
        }
        if !unsafe {
            super::bridge_skip::sift_f2s_bridge_is_replacement((&raw const parts).cast(), gens[i])
        } || unsafe {
            super::bridge_skip::sift_f2s_bridge_is_replacement(
                (&raw const parts).cast(),
                gens[i] + 2_000_000,
            )
        } {
            ok = false;
            break;
        }
        unsafe {
            super::io_api::sift_f2s_bridge_mark_unnamed(
                (&raw mut parts).cast(),
                cx,
                (&raw const d).cast(),
                entries[i].part_id,
                ptr::null(),
            );
        }
    }
    unsafe { *ok_out = ok };
}

unsafe fn open_store_and_cfg(
    storage: &CScopeStorageFull,
    options_ptr: *const CScopeOptions,
) -> (*mut c_void, CScopeCfgFull) {
    let mut store: *mut c_void = ptr::null_mut();
    // SAFETY: opens F2 store and populates `CScopeCfgFull` via `sift_f2s_cfg_options`.
    let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
    unsafe {
        pg_rs_call(storage.base, |eb| {
            sift_pg_f2_store_open(storage.base, &mut store, eb)
        });
        let _ = sift_f2s_cfg_options(
            storage.base,
            store,
            0,
            options_ptr.cast(),
            (&raw mut cfg).cast(),
            false,
        );
        cfg.summary = sift_pg_rel_locator(storage.summaries);
    }
    (store, cfg)
}
