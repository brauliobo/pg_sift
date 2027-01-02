#![cfg(feature = "testing")]
use super::INVALID_BLOCK_NUMBER;
use super::absorb_rt::sift_pg_f2_store_open;
use super::build_rt::ScopeBuild;
use super::ent_rt::parts_new;
use super::entity::ScopeEntity;
use super::open::sift_f2s_cfg_rings_of;
use super::open::{BridgeRead, UnnamedPart, add_named_parts};
use super::pg_leaf::sift_pg_stringinfo_init;
use super::rt::sift_scope_am_owner;
use super::slot_abi::CPlanSnapshot;
use super::storage_api::sift_scope_storage_open;
use super::structs::{CScopeParts, ScopeHandle};
use crate::f2::consts::{
    SIFT_L2_CELL_REL, SIFT_L2_HAS_MONTHS, SIFT_L2_PART_LOCAL, SIFT_L2_SINGLE_L1, SIFT_SMETA_L0_OFF64,
    SIFT_SMETA_L1_OFF64, SIFT_SMETA_LIST_CUBE, SIFT_SMETA_MEMBER_LIST_CUBE, SIFT_SMETA_OFF64,
};
use crate::f2::cube::abi::{
    SiftScopeCubeAccC, SiftScopeGranRefC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeMonthCellC,
    SiftScopeNeedMaskC, SiftScopeNewestC, SiftScopePairMapC, SiftScopeQueryNeedsC, SiftScopeTopKDescC, StringInfoDataC,
    sift_f2a_l2_month_dir_off,
};
use crate::f2::cube::api_io::{sift_v3_part_owner_at, sift_v3_resolve_local, sift_v3_unreachable_bytes};
use crate::f2::cube::cube::{sift_scube_free, sift_scube_free_tables};
use crate::f2::cube::dayblock::sift_scope_year_of;
use crate::f2::cube::route_api::object::sift_scope_key_dayrange_cube;
use crate::f2::cube::route_api::object::{
    sift_scope_key_cube, sift_scope_key_refs, sift_scope_key_year_cube, sift_scope_l2_find, sift_scope_meta_close,
    sift_scope_slice_cube,
};
use crate::f2::cube::route_api::{
    sift_scope_latest_ring, sift_scope_monthmap_bucket_granules, sift_scope_monthmap_buckets,
    sift_scope_monthmap_ngranules, sift_scope_monthmap_nmonths, sift_scope_topk_get, sift_scope_topk_get_ring,
};
use crate::f2::cube::topk::{sift_scope_ring_partial, sift_scope_ring_present};
use crate::f2::scope::common::{SIFT_L2_HAS_MONTHMAP, SIFT_L2_REL_OFF, SIFT_SCOPE_NO_MONTH};
use crate::scope::store::abi::{CScopeOptions, CScopeStorageFull, with_refreshes};
use crate::scope::store::cfg::api::sift_f2s_cfg_options_rs;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::dims::rt::sift_f2s_dims_of;
use crate::scope::store::over::rt::sift_f2s_overlay_open;
use crate::scope::store::pg::{
    sift_pg_manifest_read_range, sift_pg_plan_cache_get, sift_pg_w6a_md5_hex, sift_pg_w6a_plan_ensure_hydrated,
};
use crate::scope::store::rt::scope_bytes_read as sift_scope_bytes_read;
use crate::scope::store::rt::scope_root_at;
use crate::scope::store::structs::CScopeSlot;
use crate::scope::store::types::CManifestRead;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::USECS_PER_DAY;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_plan_cache_get as sift_pg_w4_plan_cache_get;
use std::fmt::Write as _;
#[inline]
unsafe fn sift_scope_cube_live(
    m: &SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    q: &SiftScopeQueryNeedsC,
    ent: ScopeEntity<'_>,
    out: &mut SiftScopeCubeAccC,
    st: *mut c_void,
) -> bool {
    unsafe { crate::f2::cube::api_build::sift_scope_cube_live(m, r, q, ent, out, st.cast()) }
}
#[inline]
unsafe fn sift_scope_ring_excl_mask(m: &SiftScopeMetaC, r: *const SiftScopeL2RootC, ring: u32) -> u64 {
    unsafe { crate::f2::cube::api_build::sift_scope_ring_excl_mask(m, r.cast(), ring) }
}
use crate::f2::cube::api_io::sift_v3_key_months;
#[inline]
unsafe fn sift_scube_write(d: *mut StringInfoDataC, c: &SiftScopeCubeAccC) {
    unsafe { crate::f2::cube::api_io::sift_scube_write(d.cast(), c) }
}
fn si_append(d: &mut StringInfoDataC, bytes: &[u8]) {
    if !bytes.is_empty() {
        unsafe {
            crate::pg_try_fn(core::ptr::null_mut(), || {
                sift_pg_base::string_info::append(core::ptr::from_mut(d).cast(), bytes)
            })
        };
    }
}
fn put_cube(d: &mut StringInfoDataC, m: &SiftScopeMetaC, r: &SiftScopeL2RootC, month: i32) {
    unsafe {
        let mut c = SiftScopeCubeAccC::default();
        if !(sift_scope_key_cube(m, r, month, &mut c)) {
            return;
        }
        si_append(d, &month.to_ne_bytes());
        sift_scube_write(d, &c);
        sift_scube_free(&mut c);
    }
}
fn put_month_granules(d: &mut StringInfoDataC, m: &SiftScopeMetaC, r: &SiftScopeL2RootC) {
    unsafe {
        let nref = sift_scope_key_refs(m, r, ptr::null_mut());
        let nb = if sift_scope_monthmap_ngranules(m, r) == 0 { 0 } else { sift_scope_monthmap_nmonths(m, r) };
        let mut refs: Vec<SiftScopeGranRefC> = vec![sift_pg_base::zero::FromZeros::new_zeroed(); nref.max(1) as usize];
        let mut bk: Vec<SiftScopeMonthBucketC> = vec![sift_pg_base::zero::FromZeros::new_zeroed(); nb.max(1) as usize];
        let mut ords = vec![0u32; nref.max(1) as usize];
        let mut g = Vec::<u64>::new();
        let _ = sift_scope_key_refs(m, r, refs.as_mut_ptr());
        let got_nb = if nb == 0 { 0 } else { sift_scope_monthmap_buckets(m, r, &mut bk, nb) };
        for i in 0..got_nb as usize {
            let ng = sift_scope_monthmap_bucket_granules(m, r, &bk[i], &mut ords, nref);
            for j in 0..ng as usize {
                let ord = ords[j];
                if ord < nref {
                    g.push(((bk[i].month_id as u32 as u64) << 32) | u64::from(refs[ord as usize].global_granule_idx));
                }
            }
        }
        g.sort_unstable();
        if g.len() > 1 {
            let bytes = sift_pg_base::guard::opt_slice(g.as_ptr().cast::<u8>(), g.len() * size_of::<u64>());
            si_append(d, bytes);
        }
    }
}
fn put_key_digest(d: &mut StringInfoDataC, m: &SiftScopeMetaC, k: u32) {
    unsafe {
        let r = &scope_root_at(m, k);
        let mut v3_months = ptr::null_mut();
        let nm = if (r.flags & SIFT_L2_PART_LOCAL) != 0 {
            sift_v3_key_months(m, k, &mut v3_months)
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
        let hdr = format!("{} {} {} {} {} {:x}|", r.scope_key, r.row_count, r.time_min, r.time_max, nm, mask_flags);
        si_append(d, hdr.as_bytes());
        put_cube(d, m, r, SIFT_SCOPE_NO_MONTH);
        for i in 0..nm as usize {
            let mid = if !v3_months.is_null() {
                *v3_months.add(i)
            } else {
                let mut cell = SiftScopeMonthCellC::default();
                let off = sift_f2a_l2_month_dir_off(r) + (i * size_of::<SiftScopeMonthCellC>()) as u64;
                sift_scope_bytes_read(
                    m.l2.get(),
                    off,
                    sift_pg_base::guard::opt_slice_mut((&raw mut cell).cast(), size_of::<SiftScopeMonthCellC>()),
                );
                cell.month_id
            };
            put_cube(d, m, r, mid);
            let mut c = SiftScopeCubeAccC::default();
            if sift_scope_key_year_cube(m, k, sift_scope_year_of(mid), true, &mut c) {
                sift_scube_write(d, &c);
                sift_scube_free(&mut c);
            }
        }
        if !v3_months.is_null() {
            crate::c::sift_host_free(v3_months);
        }
        if m.hdr.time_leaf >= 0 {
            let mut c = SiftScopeCubeAccC::default();
            if sift_scope_key_dayrange_cube(m, k, i32::MIN / 2, i32::MAX / 2, &mut c) {
                sift_scube_write(d, &c);
                sift_scube_free(&mut c);
            } else if (r.flags & SIFT_L2_PART_LOCAL) != 0 && sift_scope_key_cube(m, r, SIFT_SCOPE_NO_MONTH, &mut c) {
                sift_scube_free_tables(&mut c);
                c.shape.ndims = 0;
                c.shape.nrollups = 0;
                c.shape.ndsets = 0;
                c.shape.dim_bins = false;
                sift_scube_write(d, &c);
                sift_scube_free(&mut c);
            }
        }
        for ring in 0..u32::from(m.ntopk_rings) {
            let mut e: [SiftScopeNewestC; 64] = sift_pg_base::zero::FromZeros::new_zeroed();
            let n = if sift_scope_ring_present(&*core::ptr::from_ref(m), &*r, ring) {
                sift_scope_topk_get_ring(m, r, ring, &mut e)
            } else {
                0
            };
            let partial = i32::from(n > 0 && sift_scope_ring_partial(&*r, ring));
            let emask = sift_scope_ring_excl_mask(m, r, ring);
            let s = format!("r{ring}:{n}:{partial}:{emask:x}|");
            si_append(d, s.as_bytes());
            if n > 0 {
                let bytes =
                    sift_pg_base::guard::opt_slice(e.as_ptr().cast::<u8>(), n as usize * size_of::<SiftScopeNewestC>());
                si_append(d, bytes);
            }
        }
        put_month_granules(d, m, r);
    }
}
pub(crate) fn sift_rs_f2b_test_digest(m_ptr: &SiftScopeMetaC, hex_out: &mut [c_char; 33]) {
    unsafe {
        let m = &*m_ptr;
        let mut d: StringInfoDataC = sift_pg_base::zero::FromZeros::new_zeroed();
        pg_global::result(|| sift_pg_stringinfo_init((&raw mut d).cast()));
        let flags = m.hdr.flags
            & !(SIFT_SMETA_OFF64
                | SIFT_SMETA_L0_OFF64
                | SIFT_SMETA_L1_OFF64
                | SIFT_SMETA_LIST_CUBE
                | SIFT_SMETA_MEMBER_LIST_CUBE);
        let head = format!("{} {:x} {} {} {}|", m.hdr.nkeys, flags, m.hdr.total_granules, m.hdr.nparts, m.ntopk_rings);
        si_append(&mut d, head.as_bytes());
        for k in 0..m.hdr.nkeys {
            put_key_digest(&mut d, m, k);
        }
        for sec in [&m.ent_route, &m.member_keys, &m.pair_ckpt_v2, &m.entity_month] {
            if sec.len() > 0 {
                let mut buf = vec![0u8; sec.len() as usize];
                sift_scope_bytes_read((*sec).get(), 0, &mut buf);
                si_append(&mut d, &buf);
            }
        }
        let bytes = sift_pg_base::guard::opt_slice(d.data.cast::<u8>(), d.len as usize);
        crate::pg_try_fn(core::ptr::null_mut(), || sift_pg_w6a_md5_hex(bytes, hex_out));
    }
}
pub(crate) fn sift_rs_f2b_test_info_fmt(sc: &ScopeHandle, out: &mut StringInfoDataC) {
    unsafe {
        let m = &sc.meta;
        let mut chunks_packed = 0u64;
        if !m.chunk_reader.is_null() {
            let cr = m.chunk_reader.cast::<crate::scope::store::chunk::tree_types::CScopeChunkReader>();
            let nchunks = { (*cr).hdr.nchunks };
            for c in 0..usize::from(nchunks) {
                let ch = { &*(*cr).chunks.add(c) };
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
            m.l0.len(),
            m.l1.len(),
            m.topk.len(),
            m.monthmap.len(),
            m.l2.len(),
            m.keydir.len(),
            m.dict.len(),
            m.ent_route.len(),
            m.pair_ckpt_v2.len(),
            m.member_postings.len(),
        );
        si_append(&mut *out, s.as_bytes());
    }
}
pub(crate) fn sift_rs_f2b_test_storage(
    storage_ptr: &CScopeStorageFull,
    fact: &sift_abi::HostRel,
    options_ptr: &CScopeOptions,
    pairs: Option<&mut SiftScopePairMapC>,
    snap: &sift_abi::HostSnap,
    do_build: bool,
    out: &mut StringInfoDataC,
    err_msg_out: &mut *const c_char,
) -> bool {
    let pairs = pairs.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let storage = storage_ptr;
        if do_build {
            let existing = crate::pg_result_val(storage.summaries.cast::<sift_abi::HostRel>().as_ref(), || {
                super::storage_rt::storage_ref(&*core::ptr::from_ref(storage_ptr).cast(), None, 0)
            });
            let expected = existing.unwrap_or_default();
            let mut parts: CManifestRead = sift_pg_base::zero::FromZeros::new_zeroed();
            crate::pg_result(storage.base.cast(), || sift_pg_manifest_read_range(storage.base.cast(), &mut parts));
            let (store, mut cfg) = open_store_and_cfg(&storage, options_ptr);
            cfg.owner = sift_scope_am_owner(storage_ptr).cast();
            let mut built = ScopeBuild {
                heap: fact.as_ptr(),
                rel: storage.base.cast(),
                store: &*store.cast(),
                base: &cfg,
                mr: &parts,
                snap: snap.as_ptr(),
            }
            .build_separate(storage, pairs.as_mut(), None);
            if !crate::pg_result_val(storage.summaries.cast::<sift_abi::HostRel>().as_ref(), || {
                super::storage_rt::commit_scopes_cas(
                    &*storage.summaries.cast::<sift_abi::HostRel>(),
                    core::slice::from_mut(&mut built),
                    core::slice::from_ref(&expected),
                )
            }) {
                *err_msg_out = c"scope storage test could not publish the cube".as_ptr();
                return false;
            }
        }
        let mut meta: SiftScopeMetaC = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut rbuf = SiftScopeL2RootC::default();
        let mut cube = SiftScopeCubeAccC::default();
        let root = if sift_scope_storage_open(core::ptr::from_ref(storage_ptr).cast(), 0, (&raw mut meta).cast(), 0) {
            sift_scope_l2_find(&meta, 1, &mut rbuf)
        } else {
            ptr::null()
        };
        if root.is_null() || !sift_scope_key_cube(&meta, &*root, SIFT_SCOPE_NO_MONTH, &mut cube) {
            if !root.is_null() {
                sift_scope_meta_close(&mut meta);
            }
            *err_msg_out = c"scope storage test could not read the published cube".as_ptr();
            return false;
        }
        let nrefs = sift_scope_key_refs(&meta, &*root, ptr::null_mut());
        let mut refs: Vec<SiftScopeGranRefC> = vec![sift_pg_base::zero::FromZeros::new_zeroed(); nrefs.max(1) as usize];
        let _ = sift_scope_key_refs(&meta, &*root, refs.as_mut_ptr());
        let (mut slice_rows, mut slice_sum) = (0u64, 0i64);
        for i in 0..nrefs as usize {
            let mut slice = SiftScopeCubeAccC::default();
            if refs[i].slice_id == u32::MAX || !sift_scope_slice_cube(&meta, refs[i].slice_id, &mut slice) {
                sift_scube_free(&mut cube);
                sift_scope_meta_close(&mut meta);
                *err_msg_out = c"scope storage test could not read a level-0 cube".as_ptr();
                return false;
            }
            slice_rows += slice.row_count;
            slice_sum += (*slice.leaf).sum.lo as i64;
            sift_scube_free(&mut slice);
        }
        let mut rings = SiftScopeTopKDescC::default();
        if meta.ntopk_rings > 1 {
            sift_pg_base::guard::copy_opt(
                meta.hdr.reserved.as_ptr().cast::<u8>(),
                (&raw mut rings).cast::<u8>(),
                size_of::<SiftScopeTopKDescC>(),
            );
        }
        let mut ring_buf: [SiftScopeNewestC; 64] = sift_pg_base::zero::FromZeros::new_zeroed();
        let topk_got = sift_scope_topk_get(&meta, &*root, &mut ring_buf);
        let leaf0 = &*cube.leaf;
        let mm = &*(&raw const meta.map_meas).cast::<crate::scope::store::cfg::structs::CScopeMapMeasures>();
        let map_n = mm.n;
        let map_bins = u8::from(mm.entry[0].has_bins);
        let ring_leaf = if meta.ntopk_rings > 1 { i32::from(rings.extra_leaf[0]) } else { -1 };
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
            let mut plan = ptr::null();
            let (store, mut cfg) = open_store_and_cfg(&storage, options_ptr);
            crate::pg_result(storage.base.cast(), || {
                sift_pg_w4_plan_cache_get(storage.base.cast::<sift_abi::HostRel>().as_ref(), &mut plan)
            });
            crate::pg_result(storage.base.cast(), || {
                sift_pg_w6a_plan_ensure_hydrated(storage.base.cast::<sift_abi::HostRel>().as_ref(), &mut plan)
            });
            {
                sift_f2s_cfg_rings_of(&mut cfg, &*store.cast(), &meta);
                sift_f2s_dims_of(&mut cfg, &*store.cast(), &meta);
                let p_raw = parts_new(
                    &*storage.base.cast::<sift_abi::HostRel>(),
                    &mut *store,
                    fact,
                    &cfg,
                    snap,
                    pairs.cast(),
                    meta.hdr.nparts as i32,
                );
                (*p_raw).pair_gen = meta.hdr.meta_epoch;
                crate::pg_try_fn((*p_raw).relation().as_ptr(), || (*p_raw).bind_meta(&meta));
                crate::pg_result(storage.base.cast(), || (*p_raw).read_keys(&[(*root).scope_key]));
                let low = if cfg.shape.nmeas >= 64 { u64::MAX } else { (1u64 << cfg.shape.nmeas) - 1 };
                let high = if cfg.shape.nmeas > 64 { (1u64 << (cfg.shape.nmeas - 64)) - 1 } else { 0 };
                let mut need: SiftScopeNeedMaskC = sift_pg_base::zero::FromZeros::new_zeroed();
                need.meas_mask.w = [low, high];
                need.dim_mask = (1u32 << cfg.shape.ndims) - 1;
                (*p_raw).need = need;
                if crate::pg_result_val(storage.base.cast::<sift_abi::HostRel>().as_ref(), || {
                    add_named_parts(&mut *p_raw, &*plan, &meta)
                })
                .missing
                    != 0
                    || !sift_f2s_overlay_open(&mut *p_raw, &*plan, &meta)
                {
                    sift_scube_free(&mut cube);
                    sift_scope_meta_close(&mut meta);
                    *err_msg_out = c"scope storage test could not open the overlay".as_ptr();
                    return false;
                }
                let slots = (*p_raw).s;
                let slots_s = sift_pg_base::guard::opt_slice_mut(slots, (*p_raw).n.get().max(0) as usize);
                for i in 0..(*p_raw).n.get().max(0) as usize {
                    let slot = &mut slots_s[i];
                    slot.dirty = slot.part_gen != 0 && (slot.d.dv_blk != INVALID_BLOCK_NUMBER || slot.unseen.get());
                    (*p_raw).any_dirty |= slot.dirty;
                }
                let entity = ScopeEntity::new(&*p_raw);
                let mut q = SiftScopeQueryNeedsC::default();
                q.minmax = true;
                q.month = SIFT_SCOPE_NO_MONTH;
                let mut live: SiftScopeCubeAccC = sift_pg_base::zero::FromZeros::new_zeroed();
                if !sift_scope_cube_live(&meta, root, &q, entity, &mut live, ptr::null_mut()) {
                    sift_scube_free(&mut cube);
                    sift_scope_meta_close(&mut meta);
                    *err_msg_out = c"scope storage test could not read the live cube".as_ptr();
                    return false;
                }
                let mut newest: [SiftScopeNewestC; 6] = sift_pg_base::zero::FromZeros::new_zeroed();
                let mut from_ring = 0u32;
                let mut time_sum = 0i64;
                let mut extra_sum = 0i64;
                let mut read_ring = |ring: u32, buf: &mut [SiftScopeNewestC; 6]| -> u32 {
                    {
                        sift_scope_latest_ring(
                            &meta,
                            &*root,
                            ring,
                            6,
                            true,
                            entity,
                            &mut buf[..],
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
        si_append(&mut *out, json.as_bytes());
        sift_scube_free(&mut cube);
        sift_scope_meta_close(&mut meta);
        true
    }
}
use crate::f2::scope::common::SIFT_SMETA_NATIVE_V3;
pub(crate) fn sift_rs_f2b_test_v3_info(m_ptr: &SiftScopeMetaC, out_i64: &mut [i64], is_v3_out: &mut bool) {
    unsafe {
        let meta = &*m_ptr;
        let is_v3 = (meta.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0;
        if is_v3 && meta.hdr.nparts > 0 {
            let (mut pgen, mut pgran) = (0u64, 0u32);
            {
                let pe = crate::scope::store::rt::scope_part_at(m_ptr, 0);
                let owner = sift_v3_part_owner_at(m_ptr, 0);
                let _ = sift_v3_resolve_local(
                    m_ptr,
                    owner,
                    u64::from(pe.base_granule_idx),
                    Some(&mut pgen),
                    Some(&mut pgran),
                );
            }
        }
        let mut part_local = 0u64;
        for k in 0..meta.hdr.nkeys {
            if ({ scope_root_at(m_ptr, k) }.flags & SIFT_L2_PART_LOCAL) != 0 {
                part_local += 1;
            }
        }
        {
            *is_v3_out = is_v3;
            let o = &mut *out_i64;
            o[0] = i64::from(meta.hdr.version);
            o[1] = meta.root_v3.npartitions as i64;
            o[2] = meta.root_v3.live_granules as i64;
            o[3] = meta.part_dir.len() as i64;
            o[4] = meta.part_cubes.len() as i64;
            o[5] = meta.key_part_route.len() as i64;
            o[6] = meta.l2.len() as i64;
            o[7] = sift_v3_unreachable_bytes(m_ptr) as i64;
            o[8] = part_local as i64;
            o[9] = meta.len as i64;
        }
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_rs_f2b_test_meta_linear(cx: &sift_abi::HostMemCtx, snap: &sift_abi::HostSnap, nparts: i32, ok_out: &mut bool,) => { *ok_out = crate::pg_result_val(None, || meta_linear(cx, snap, nparts.max(0) as usize)); };
}
fn meta_linear(cx: &sift_abi::HostMemCtx, snap: &sift_abi::HostSnap, n: usize) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let _cx = sift_pg_base::pg::PgMcxtGuard::switch(cx.as_ptr());
        let chunk = super::common::host_palloc(size_of::<CScopeParts>(), true)?;
        let parts = chunk.cast::<CScopeParts>();
        (*parts).cx = cx.as_ptr();
        let bridge = BridgeRead::of(&*parts);
        let mut entries: Vec<crate::shared::CSiftPartitionEntry> = new_zeroed_vec(n);
        let mut tails: Vec<crate::shared::CSiftPartTailView> = new_zeroed_vec(n);
        let mut slots: Vec<CScopeSlot> = new_zeroed_vec(n);
        let part_gen = |i: usize| i as u64 + 100;
        for i in 0..n {
            entries[i].part_id = (i as u64 + 1) * 7;
            tails[i].pd_head = if i & 1 != 0 { i as u32 + 10 } else { INVALID_BLOCK_NUMBER };
            slots[i].part_id = entries[i].part_id;
            slots[i].part_gen = part_gen(i);
            slots[i].d.part_gen = part_gen(i);
        }
        let mut plan: CPlanSnapshot = sift_pg_base::zero::FromZeros::new_zeroed();
        plan.set_partitions(&entries);
        plan.set_tails(Some(&tails));
        (*parts).s = slots.as_mut_ptr();
        (*parts).n.set(n as i32);
        (*parts).cap = n as i32;
        (*parts).snap = snap.as_ptr();
        super::pg::pg_try_copy(|| {
            super::slot_meta_rt::sift_f2s_stored_visibility(&mut *parts, &plan);
        })?;
        bridge.mark_replacements((0..n).map(part_gen))?;
        for (i, slot) in slots.iter().enumerate() {
            let placed = slot.partition.get() == i as i32 && slot.px_lazy.get() == (i & 1 != 0);
            let marked = bridge.is_replacement(part_gen(i));
            if !placed || !marked || bridge.is_replacement(part_gen(i) + 2_000_000) {
                return Ok(false);
            }
            let mut desc: crate::shared::SiftPartDesc = sift_pg_base::zero::FromZeros::new_zeroed();
            desc.part_gen = part_gen(i) + 1_000_000;
            let part_id = entries[i].part_id;
            bridge.mark_unnamed(UnnamedPart { desc, part_id, dead: ptr::null() })?;
        }
        Ok(bridge.unnamed().count() == n)
    }
}
fn new_zeroed_vec<T: sift_pg_base::zero::FromZeros>(n: usize) -> Vec<T> {
    (0..n).map(|_| T::new_zeroed()).collect()
}
fn open_store_and_cfg(
    storage: &CScopeStorageFull,
    options_ptr: &CScopeOptions,
) -> (*mut sift_pg_table::types::CSiftF2Store, CScopeCfgFull) {
    let mut store = ptr::null_mut();
    let mut cfg: CScopeCfgFull = sift_pg_base::zero::FromZeros::new_zeroed();
    unsafe {
        crate::pg_result(storage.base.cast(), || {
            sift_pg_f2_store_open(storage.base.cast::<sift_abi::HostRel>().as_ref(), &mut store)
        });
        let _ = sift_f2s_cfg_options_rs(
            storage.base.cast::<sift_abi::HostRel>().as_ref(),
            &*store.cast(),
            0,
            options_ptr,
            &mut cfg,
            false,
        );
        cfg.summary = (*storage.summaries.cast::<sift_abi::HostRel>()).locator();
    }
    (store, cfg)
}
