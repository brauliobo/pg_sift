//! Pure-Rust scope granule router, member-mask router, and route meta pin cache
//! (replaces 100% of `src/col/f2/scope/route.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::super::pg_host::{
    sift_pg_w4_table_close_nolock, sift_pg_w4_table_open_fact, sift_pg_w5b_colz_zstd_decomp,
    sift_pg_w5b_f2_rel_time_info, sift_pg_w5b_plan_get, sift_pg_w5b_scope_ops_readable,
    sift_pg_w5b_xs_mask,
};
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::col::SIFT_COLS_INT;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2a_cube_ffi::abi::{
    SiftScopeMetaC, SiftScopeOwnersC, SiftScopePairMapC, SiftScopePartMapEntryC,
    SiftScopeReadMaskC, SiftScopeSectionC,
};
use crate::f2a_cube_ffi::mask::sift_rmask_want_span;
use crate::f2a_cube_ffi::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners,
};
use crate::f2a_cube_ffi::route_api::object::{sift_scope_meta_close, sift_scope_meta_open_range};
use crate::flip7_core_root::cache_slot::{
    SiftCachePin, SiftCacheSlot, SiftPinCache, sift_pin_cache_bytes, sift_pin_cache_claim,
    sift_pin_cache_drop, sift_pin_cache_drop_all, sift_pin_cache_drop_if, sift_pin_cache_fill,
    sift_pin_cache_pin, sift_pin_cache_unpin, sift_pin_cache_victim,
};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::cfg_maps_ffi::{sift_f2s_nscopes, sift_f2s_supported};
use super::super::cfg_structs::{CF2Store, CScopeCfgFull, sift_pg_store_is_table};
use super::super::cur_rt::{
    sift_f2s_cfg_deltas_clear, sift_f2s_deltas_clear, sift_f2s_pair_edits, sift_f2s_readiness,
    sift_f2s_route_deltas_clear, sift_f2s_schema_matches,
};
use super::super::delta_rt::{sift_pg_cache_create_cx, sift_pg_cache_room};
use super::super::ent_rt::sift_f2s_parts_new;
use super::super::hot_cache_ffi::{
    register_pin_cache_kind, sift_cache_adopt, sift_cache_commit, sift_cache_delete_context,
};
use super::super::mem_replace::sift_f2s_mem_leaf;
use super::super::named_parts_ffi::sift_f2s_named_parts;
use super::super::over_rowset_ffi::{
    sift_rs_f2b_route_collect_members, sift_rs_f2b_route_probe_members,
};
use super::super::pack_open::CSiftManifestScopeRef;
use super::super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
    sift_pg_part_read_sec_bytes,
};
use super::super::route_members::{CSiftScopePck2Cursor, sift_scope_pck2_cursor_close};
use super::super::route_reader_ffi::{
    CSiftScopeRoutePart, sift_rs_f2b_i64_in_sorted, sift_rs_f2b_route_mask_worth,
    sift_rs_f2b_route_reader_bind, sift_rs_f2b_route_reader_free, sift_rs_f2b_route_reader_open,
    sift_rs_f2b_route_reader_read, sift_rs_f2b_route_sort_parts, sift_rs_f2b_route_time_safe,
};
use super::super::scan_storage_ffi::CSiftScopeStorage;
use super::super::scope_caches::{CSiftScopeSpan, sift_cache_cx_bytes};
use super::super::scope_cfg_api::sift_f2s_cfg;
use super::super::scope_cow_api::sift_f2_scope_open_part;
use super::super::scope_io_api::{
    sift_scope_member_mask_multi, sift_scope_pck2_cursor_lookup, sift_scope_pck2_cursor_open,
    sift_scope_route_members_keys,
};
use super::super::scope_open_rt::sift_f2s_storage_cfg;
use super::super::scope_storage_api::sift_scope_storage_ref;
use super::super::scope_structs::CScopeParts;
use super::super::slot_meta_rt::sift_f2s_slot_zone;
use super::super::slot_rt::sift_f2s_slot_of;
use super::super::store_structs::sift_pg_rel_locator_copy;
use super::super::twohop_rt::sift_f2s_probe_edited;
use super::super::w5a_structs::{
    CPlanSnapshot, CScopeGranHead, CScopeGranSourceFull, CScopeZone, scale_time_i64,
    sift_pg_w5a_corrupt, sift_pg_w5a_f2_rel_hash, sift_pg_w5a_part_section,
};
use super::super::w6_externs::scope_part_at as sift_scope_part_at;
use super::super::{INVALID_BLOCK_NUMBER, SEC_SCOPE_HDR};

use super::super::scope_caches::sift_cache_limit_bytes;
use crate::f2_derived_compact_ffi::scope::sift_scope_router_wants_part;
use sift_abi::col::SIFT_COLOP_IN;

#[allow(unused_imports)]
use super::*;

pub(super) unsafe fn router_of(
    rel: *mut c_void,
    m: &SiftScopeMetaC,
    mask: &SiftScopeReadMaskC,
    plan: &CPlanSnapshot,
) -> *mut CScopeRouter {
    let mut r_ptr: *mut CScopeRouter = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            r_ptr = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                size_of::<CScopeRouter>(),
                0,
                true,
                eb,
            )
            .cast();
            if r_ptr.is_null() {
                return SiftStatus::ErrOom;
            }
            (*r_ptr).mask = *mask;
            let pts = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                (m.hdr.nparts.max(1) as usize) * size_of::<CSiftScopeRoutePart>(),
                0,
                false,
                eb,
            );
            if pts.is_null() {
                return SiftStatus::ErrOom;
            }
            (*r_ptr).parts = pts.cast();
            SiftStatus::Ok
        });
        let r = &mut *r_ptr;
        for e in 0..m.hdr.nparts {
            let mut pe: SiftScopePartMapEntryC = core::mem::zeroed();
            let pp = sift_scope_part_at(m, e, &mut pe);
            if (*pp).part_gen != 0 {
                let idx = r.nparts as usize;
                r.nparts += 1;
                *r.parts.add(idx) = CSiftScopeRoutePart {
                    part_gen: (*pp).part_gen,
                    base_granule_idx: (*pp).base_granule_idx,
                    phys_first: sift_v3_part_phys_first_at(m, e),
                    ngranules: (*pp).ngranules,
                    wanted: sift_rmask_want_span(mask, (*pp).base_granule_idx, (*pp).ngranules),
                    pad: [0; 3],
                };
            }
        }
        sift_rs_f2b_route_sort_parts(r.parts, r.nparts);
        for i in 0..plan.npartitions.max(0) as usize {
            let list = &*plan.partlists.add(i);
            if sift_pg_w5b_part_l0_head(rel, plan.partitions.add(i).cast()) != INVALID_BLOCK_NUMBER
            {
                r.parts_touched += 1;
            }
            for p in 0..list.nparts.max(0) as usize {
                if sift_scope_router_wants_part(r_ptr.cast(), (*list.parts.add(p)).part_gen) {
                    r.parts_touched += 1;
                }
            }
        }
    }
    r_ptr
}

pub(super) unsafe fn build_router_with(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut c_void,
    mcxt: *mut c_void,
    mask_fn: impl FnOnce(
        *const CSiftScopeStorage,
        *mut CF2Store,
        *const CPlanSnapshot,
        *const SiftScopeMetaC,
        &mut SiftScopeReadMaskC,
    ) -> bool,
) -> *mut CScopeRouter {
    let mut out: *mut CScopeRouter = ptr::null_mut();
    unsafe {
        with_scope_meta(
            storage_ptr,
            ord,
            snap,
            mcxt,
            c"sift scope router",
            |st, store, plan, meta| {
                let mut mask: SiftScopeReadMaskC = core::mem::zeroed();
                if mask_fn(st, store, plan, meta, &mut mask) {
                    let bytes = (u64::from(mask.n).div_ceil(64).max(1) as usize) * 8;
                    let _ = sift_pg_mcxt_switch(mcxt);
                    let mut cp: *mut u64 = ptr::null_mut();
                    pg_rs_call((*st).base, |eb| {
                        cp = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), bytes, 0, false, eb)
                            .cast();
                        if cp.is_null() {
                            return SiftStatus::ErrOom;
                        }
                        if !mask.want.is_null() {
                            ptr::copy_nonoverlapping(mask.want.cast::<u8>(), cp.cast(), bytes);
                        }
                        SiftStatus::Ok
                    });
                    mask.want = cp;
                    out = router_of((*st).base, &*meta, &mask, &*plan);
                }
            },
        );
    }
    out
}

/// Replaces `sift_f2_scope_build_router_storage` (`src/col/f2/scope/route.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_build_router_storage(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    span_ptr: *const CSiftScopeSpan,
    mcxt: *mut c_void,
) -> *mut CScopeRouter {
    unsafe {
        build_router_with(storage_ptr, ord, snap, mcxt, |st, store, plan, m, mask| {
            let rel = (*st).base;
            let all = CSiftScopeSpan {
                lo: 0,
                hi: 0,
                all: true,
                hi_open: false,
                pad: [0; 6],
            };
            let mut span = span_ptr;
            let mut cfg: CScopeCfgFull = core::mem::zeroed();
            sift_f2s_storage_cfg(st, store, ord, &mut cfg);
            if !(*span).all {
                let (mut slot, mut unit) = (0i32, 1i64);
                let safe = if sift_pg_w5b_f2_rel_time_info(rel, &mut slot, &mut unit) {
                    if unit == 1 {
                        true
                    } else {
                        let flag = if slot == 0 {
                            SIFT_PARTENTRY_HAS_TIME0
                        } else {
                            SIFT_PARTENTRY_HAS_TIME1
                        };
                        let np = (*plan).npartitions.max(0) as usize;
                        let mut has = Vec::with_capacity(np.max(1));
                        let mut mins = Vec::with_capacity(np.max(1));
                        let mut maxs = Vec::with_capacity(np.max(1));
                        for j in 0..np {
                            let e = &*(*plan).partitions.add(j);
                            has.push((e.flags & flag) != 0);
                            mins.push(e.time_min[slot as usize]);
                            maxs.push(e.time_max[slot as usize]);
                        }
                        sift_rs_f2b_route_time_safe(
                            unit,
                            has.as_ptr(),
                            mins.as_ptr(),
                            maxs.as_ptr(),
                            np as u32,
                        )
                    }
                } else {
                    false
                };
                if !safe {
                    span = &all;
                }
            }
            let (mut changed, mut nchanged) = (ptr::null_mut::<i64>(), 0u32);
            if !sift_f2s_route_deltas_clear(
                rel,
                store,
                &cfg,
                !(*span).all,
                (*plan).manifest_version,
            ) || !sift_f2s_pair_edits(
                (*st).summaries,
                ord,
                m,
                snap,
                keys,
                nkeys,
                km,
                &mut changed,
                &mut nchanged,
            ) {
                return false;
            }
            if nchanged == 0 {
                sift_scope_rmask_build(m, keys, nkeys, ptr::null(), 0, ptr::null(), span, mask);
            } else {
                let mut heap = ptr::null_mut();
                if sift_f2s_mem_leaf((*(*store).schema).cols.add(cfg.member_leaf as usize).cast()) {
                    return false;
                }
                let p = named_parts_open(rel, store, plan, m, &cfg, snap, &mut heap);
                if p.is_null() {
                    return false;
                }
                sift_f2s_read_mask(p, m, keys, nkeys, changed, nchanged, span, mask);
                if heap != rel {
                    sift_pg_w4_table_close_nolock(heap);
                }
            }
            sift_rs_f2b_route_mask_worth(mask.kept, mask.n)
        })
    }
}

/// Replaces `sift_f2_scope_build_router` (`src/col/f2/scope/route.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_build_router(
    rel: *mut c_void,
    ord: i32,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    span: *const CSiftScopeSpan,
    mcxt: *mut c_void,
) -> *mut CScopeRouter {
    let st = CSiftScopeStorage {
        base: rel,
        summaries: rel,
        summary_gen: 0,
        rest: [0; 2],
    };
    unsafe { sift_f2_scope_build_router_storage(&st, ord, snap, keys, nkeys, km, span, mcxt) }
}

pub(super) struct RouteProbeCtx {
    edits: *mut SiftScopePairMapC,
    pcur: *mut CSiftScopePck2Cursor,
}

pub(super) unsafe extern "C" fn route_edited_owns_cb(
    ctx: *mut c_void,
    mem: i64,
    skeys: *const i64,
    nkeys: u32,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rc = unsafe { &*ctx.cast::<RouteProbeCtx>() };
    let mut it: SiftScopeOwnersC = unsafe { core::mem::zeroed() };
    let rs = unsafe { sift_rs_f2a_spm_owners(rc.edits, mem, &mut it, err) };
    if rs != SiftStatus::Ok {
        return rs;
    }
    unsafe { *hit_out = false };
    loop {
        let (mut kord, mut has) = (0u32, false);
        let rs = unsafe { sift_rs_f2a_spm_next(&mut it, &mut kord, &mut has, err) };
        if rs != SiftStatus::Ok {
            return rs;
        }
        if !has {
            break;
        }
        if unsafe {
            sift_rs_f2b_i64_in_sorted(skeys, nkeys, *(*rc.edits).scope_keys.add(kord as usize))
        } {
            unsafe { *hit_out = true };
            break;
        }
    }
    SiftStatus::Ok
}

pub(super) unsafe extern "C" fn route_ckpt_lookup_cb(
    ctx: *mut c_void,
    mem: i64,
    buf: *mut i64,
    cap: u32,
    got_out: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let rc = unsafe { &*ctx.cast::<RouteProbeCtx>() };
    unsafe { *got_out = sift_scope_pck2_cursor_lookup(rc.pcur, mem, buf, cap) };
    SiftStatus::Ok
}

/// Replaces `sift_f2_scope_probe_members` (`src/col/f2/scope/route.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_probe_members(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut c_void,
    keys: *const i64,
    nkeys: u32,
    members: *const i64,
    nmembers: u32,
    keep: *mut bool,
) -> bool {
    if nkeys == 0 || nmembers == 0 {
        if nmembers > 0 {
            unsafe { ptr::write_bytes(keep, 0, nmembers as usize) };
        }
        return true;
    }
    let mut ok = false;
    let cur_cx = unsafe { sift_host_current_mcxt() };
    unsafe {
        with_scope_meta(
            storage_ptr,
            ord,
            snap,
            cur_cx.cast(),
            c"sift scope probe members",
            |st, store, plan, m| {
                if (*m).pair_ckpt_v2.len == 0 {
                    return;
                }
                let rel = (*st).base;
                let mut cfg: CScopeCfgFull = core::mem::zeroed();
                sift_f2s_storage_cfg(st, store, ord, &mut cfg);
                let (mut changed, mut nchanged) = (ptr::null_mut::<i64>(), 0u32);
                if !sift_f2s_pair_edits(
                    (*st).summaries,
                    ord,
                    m,
                    snap,
                    keys,
                    nkeys,
                    ptr::null_mut(),
                    &mut changed,
                    &mut nchanged,
                ) {
                    return;
                }
                let mut edits: *mut SiftScopePairMapC = ptr::null_mut();
                if nchanged > 0 {
                    let clr = if (*st).summaries == rel {
                        sift_f2s_deltas_clear(rel, store, ord, (*plan).manifest_version)
                    } else {
                        sift_f2s_cfg_deltas_clear(
                            rel,
                            store,
                            &cfg,
                            ptr::null(),
                            (*plan).manifest_version,
                        )
                    };
                    if !clr
                        || sift_f2s_mem_leaf(
                            (*(*store).schema).cols.add(cfg.member_leaf as usize).cast(),
                        )
                    {
                        return;
                    }
                    let mut heap = ptr::null_mut();
                    let p = named_parts_open(rel, store, plan, m, &cfg, snap, &mut heap);
                    if p.is_null() {
                        return;
                    }
                    (*p).pair_changed = changed;
                    (*p).npair_changed = nchanged;
                    (*p).fkeys = keys;
                    (*p).nfkeys = nkeys;
                    edits = sift_f2s_probe_edited(p);
                    if heap != rel {
                        sift_pg_w4_table_close_nolock(heap);
                    }
                    if edits.is_null() {
                        return;
                    }
                }
                let mut pcur: CSiftScopePck2Cursor = core::mem::zeroed();
                sift_scope_pck2_cursor_open(&mut pcur, (&raw const (*m).pair_ckpt_v2).cast());
                let mut rctx = RouteProbeCtx {
                    edits,
                    pcur: &mut pcur,
                };
                pg_rs_call(rel, |eb| {
                    sift_rs_f2b_route_probe_members(
                        keys,
                        nkeys,
                        changed,
                        nchanged,
                        members,
                        nmembers,
                        (&raw mut rctx).cast(),
                        route_edited_owns_cb,
                        route_ckpt_lookup_cb,
                        keep,
                        eb,
                    )
                });
                sift_scope_pck2_cursor_close(&mut pcur);
                if !edits.is_null() {
                    let mut eb = SiftErrBuf::zeroed();
                    let _ = sift_rs_f2a_spm_free(edits, &mut eb);
                }
                ok = true;
            },
        );
    }
    ok
}

/// Replaces `sift_f2_scope_build_member_router_storage` (`src/col/f2/scope/route.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_build_member_router_storage(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut c_void,
    members: *const i64,
    nmembers: u32,
    mcxt: *mut c_void,
) -> *mut CScopeRouter {
    unsafe {
        build_router_with(storage_ptr, ord, snap, mcxt, |st, store, plan, m, mask| {
            let rel = (*st).base;
            let mut cfg: CScopeCfgFull = core::mem::zeroed();
            sift_f2s_storage_cfg(st, store, ord, &mut cfg);
            if ((*m).pair_ckpt_v2.len == 0 && (*m).member_keys.len == 0)
                || ((*m).hdr.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_CODED_MEM)) != 0
                || (*(*(*store).schema).cols.add(cfg.member_leaf as usize)).store != SIFT_COLS_INT
                || !sift_f2s_route_deltas_clear(rel, store, &cfg, false, (*plan).manifest_version)
            {
                return false;
            }
            let (mut keys, mut keyless) = (ptr::null_mut::<i64>(), ptr::null_mut::<i64>());
            let (mut nkeys, mut nkeyless) = (0u32, 0u32);
            let mut multi = [0u64; 5];
            sift_scope_route_members_keys(
                m.cast(),
                members,
                nmembers,
                &mut keys,
                &mut nkeys,
                multi.as_mut_ptr().cast(),
                &mut keyless,
                &mut nkeyless,
            );
            if nkeyless == 0 {
                sift_scope_rmask_members(m, keys, nkeys, ptr::null(), 0, ptr::null(), mask);
            } else {
                let mut heap = ptr::null_mut();
                let p = named_parts_open(rel, store, plan, m, &cfg, snap, &mut heap);
                if p.is_null() {
                    return false;
                }
                let src = CScopeGranSourceFull {
                    arg: p.cast(),
                    head: member_head as *const c_void,
                    cube: ptr::null(),
                    tail_ring: ptr::null(),
                    rows: ptr::null(),
                    runs: ptr::null(),
                    member_mask: ptr::null(),
                    part_preagg: ptr::null(),
                };
                sift_scope_rmask_members(m, keys, nkeys, keyless, nkeyless, &src, mask);
                if heap != rel {
                    sift_pg_w4_table_close_nolock(heap);
                }
            }
            if !sift_rs_f2b_route_mask_worth(mask.kept, mask.n) {
                return false;
            }
            let nmulti = *(multi.as_ptr().cast::<u8>().add(24).cast::<u32>());
            if nmulti > 0 {
                sift_scope_member_mask_multi(
                    m.cast(),
                    keys,
                    nkeys,
                    multi.as_ptr().cast(),
                    (mask as *mut SiftScopeReadMaskC).cast(),
                );
            }
            sift_rs_f2b_route_mask_worth(mask.kept, mask.n)
        })
    }
}

/// Replaces `sift_f2_scope_member_router` (`src/col/f2/scope/route.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_member_router(
    rel: *mut c_void,
    snap: *mut c_void,
    preds: *const CColPred,
    npreds: i32,
    mcxt: *mut c_void,
) -> *mut CScopeRouter {
    if !unsafe { sift_pg_w5b_scope_ops_readable(rel) } {
        return ptr::null_mut();
    }
    let mut store_raw: *mut c_void = ptr::null_mut();
    unsafe { pg_rs_call(rel, |eb| sift_pg_f2_store_open(rel, &mut store_raw, eb)) };
    let nscopes = unsafe { sift_f2s_nscopes(store_raw) };
    let st = CSiftScopeStorage {
        base: rel,
        summaries: rel,
        summary_gen: 0,
        rest: [0; 2],
    };
    for i in 0..npreds.max(0) as usize {
        let pred = unsafe { &*preds.add(i) };
        if pred.op != SIFT_COLOP_IN as i32 {
            continue;
        }
        for ord in 0..nscopes {
            if !unsafe { sift_f2s_supported(rel, store_raw, ord) } {
                continue;
            }
            let mut cfg: CScopeCfgFull = unsafe { core::mem::zeroed() };
            unsafe { sift_f2s_cfg(rel, store_raw, ord, (&raw mut cfg).cast()) };
            if cfg.member_leaf != pred.col {
                continue;
            }
            let nv = pred.nvals.max(0) as usize;
            let vals: Vec<i64> = (0..nv)
                .map(|v| unsafe { (*pred.vals.add(v)).v_i })
                .collect();
            let nulls: Vec<bool> = (0..nv)
                .map(|v| unsafe { (*pred.vals.add(v)).isnull })
                .collect();
            let (mut members, mut nm) = (ptr::null_mut::<i64>(), 0u32);
            unsafe {
                pg_rs_call(rel, |eb| {
                    sift_rs_f2b_route_collect_members(
                        vals.as_ptr(),
                        nulls.as_ptr(),
                        nv as u32,
                        &mut members,
                        &mut nm,
                        eb,
                    )
                });
            }
            let r = unsafe {
                sift_f2_scope_build_member_router_storage(&st, ord, snap, members, nm, mcxt)
            };
            if !members.is_null() {
                unsafe { sift_host_free(members.cast()) };
            }
            if !r.is_null() {
                return r;
            }
        }
    }
    ptr::null_mut()
}
