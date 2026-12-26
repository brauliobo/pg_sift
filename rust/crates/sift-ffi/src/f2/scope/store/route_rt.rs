//! Pure-Rust scope granule router, member-mask router, and route meta pin cache
//! (replaces 100% of `src/col/f2/scope/route.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::pg_host::{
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
use crate::f2::cube::abi::{
    SiftScopeMetaC, SiftScopeOwnersC, SiftScopePairMapC, SiftScopePartMapEntryC,
    SiftScopeReadMaskC, SiftScopeSectionC,
};
use crate::f2::cube::mask::sift_rmask_want_span;
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_next, sift_rs_f2a_spm_owners,
};
use crate::f2::cube::route_api::object::{sift_scope_meta_close, sift_scope_meta_open_range};
use crate::flip7_core_root::cache_slot::{
    SiftCachePin, SiftCacheSlot, SiftPinCache, sift_pin_cache_bytes, sift_pin_cache_claim,
    sift_pin_cache_drop, sift_pin_cache_drop_all, sift_pin_cache_drop_if, sift_pin_cache_fill,
    sift_pin_cache_pin, sift_pin_cache_unpin, sift_pin_cache_victim,
};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::absorb_rt::sift_pg_f2_store_open;
use super::caches::{CSiftScopeSpan, sift_cache_cx_bytes};
use super::cfg_api::sift_f2s_cfg;
use super::cfg_maps::{sift_f2s_nscopes, sift_f2s_supported};
use super::cfg_structs::{CF2Store, CScopeCfgFull, sift_pg_store_is_table};
use super::cow_api::sift_f2_scope_open_part;
use super::cur_rt::{
    sift_f2s_cfg_deltas_clear, sift_f2s_deltas_clear, sift_f2s_pair_edits, sift_f2s_readiness,
    sift_f2s_route_deltas_clear, sift_f2s_schema_matches,
};
use super::delta_rt::{sift_pg_cache_create_cx, sift_pg_cache_room};
use super::ent_rt::sift_f2s_parts_new;
use super::hot_cache::{
    register_pin_cache_kind, sift_cache_adopt, sift_cache_commit, sift_cache_delete_context,
};
use super::io_api::{
    sift_scope_member_mask_multi, sift_scope_pck2_cursor_lookup, sift_scope_pck2_cursor_open,
    sift_scope_route_members_keys,
};
use super::mem_replace::sift_f2s_mem_leaf;
use super::named_parts::sift_f2s_named_parts;
use super::over_rowset::{sift_rs_f2b_route_collect_members, sift_rs_f2b_route_probe_members};
use super::pack_open::CSiftManifestScopeRef;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
    sift_pg_part_read_sec_bytes,
};
use super::route_members::{CSiftScopePck2Cursor, sift_scope_pck2_cursor_close};
use super::route_reader::{
    CSiftScopeRoutePart, sift_rs_f2b_i64_in_sorted, sift_rs_f2b_route_mask_worth,
    sift_rs_f2b_route_reader_bind, sift_rs_f2b_route_reader_free, sift_rs_f2b_route_reader_open,
    sift_rs_f2b_route_reader_read, sift_rs_f2b_route_sort_parts, sift_rs_f2b_route_time_safe,
};
use super::scan_storage::CSiftScopeStorage;
use super::scope_open_rt::sift_f2s_storage_cfg;
use super::slot_meta_rt::sift_f2s_slot_zone;
use super::slot_rt::sift_f2s_slot_of;
use super::storage_api::sift_scope_storage_ref;
use super::store_structs::sift_pg_rel_locator_copy;
use super::structs::CScopeParts;
use super::twohop_rt::sift_f2s_probe_edited;
use super::w5a_structs::{
    CPlanSnapshot, CScopeGranHead, CScopeGranSourceFull, CScopeZone, scale_time_i64,
    sift_pg_w5a_corrupt, sift_pg_w5a_f2_rel_hash, sift_pg_w5a_part_section,
};
use super::w6_externs::scope_part_at as sift_scope_part_at;
use super::{INVALID_BLOCK_NUMBER, SEC_SCOPE_HDR};

use super::caches::sift_cache_limit_bytes;
use crate::f2_derived_compact_ffi::scope::sift_scope_router_wants_part;
use sift_abi::col::SIFT_COLOP_IN;

#[allow(unused_imports)]
#[path = "route_rt_b.rs"]
mod b;
#[allow(unused_imports)]
pub use self::b::*;

pub(super) const ROUTE_META_CACHE_SLOTS: usize = 8;
pub(super) use crate::f2::scope::common::SIFT_SMETA_OPEN_LAZY_TOPK;
pub(super) const SIFT_SMETA_CODED_MEM: u32 = 1 << 1;
pub(super) const SIFT_SMETA_NULL_FILTERED: u32 = 64;
pub(super) use crate::f2::scope::common::SIFT_PARTENTRY_HAS_TIME0;
pub(super) use crate::f2::scope::common::SIFT_PARTENTRY_HAS_TIME1;

#[repr(C)]
pub(super) struct RouteMetaSlot {
    slot: SiftCacheSlot,
    locator: CRelFileLocator,
    relhash: u32,
    scope_ord: u16,
    _pad0: u16,
    meta_gen: u64,
    header_blk: u32,
    _pad1: u32,
    meta: SiftScopeMetaC,
    reader: *mut c_void,
}

#[repr(C)]
pub(crate) struct CScopeRouter {
    pub mask: SiftScopeReadMaskC,
    pub nparts: u32,
    pub parts_touched: u32,
    pub parts: *mut CSiftScopeRoutePart,
}

#[repr(C)]
pub(super) struct CColVal {
    v_i: i64,
    _pad0: [u8; 16],
    isnull: bool,
    _pad1: [u8; 23],
}

#[repr(C)]
pub(crate) struct CColPred {
    pub col: i32,
    pub op: i32,
    pub nvals: i32,
    pub _pad0: u32,
    pub vals: *const CColVal,
    pub _tail: [u8; 8],
}

const _: () = {
    assert!(size_of::<CScopeRouter>() == 40);
    assert!(offset_of!(CScopeRouter, parts) == 32);
    assert!(size_of::<CColVal>() == 48);
    assert!(size_of::<CColPred>() == 32);
};

use super::w6_externs::{
    sift_pg_horizon_vac_begin as sift_pg_w4_horizon_begin,
    sift_pg_horizon_vac_end as sift_pg_w4_horizon_end, sift_pg_w5b_part_l0_head,
    sift_pg_w5b_part_open,
};

#[allow(dead_code)]
#[inline]
unsafe fn sift_v3_part_phys_first_at(m: *const SiftScopeMetaC, idx: u32) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_v3_part_phys_first_at(m.cast(), idx) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_scope_rmask_build(
    m: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    src: *const c_void,
    span: *const CSiftScopeSpan,
    mask: *mut SiftScopeReadMaskC,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scope_rmask_build(
            m.cast(),
            keys,
            nkeys,
            changed,
            nchanged,
            src,
            span.cast(),
            mask,
        )
    }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_scope_rmask_members(
    m: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    keyless: *const i64,
    nkeyless: u32,
    src: *const CScopeGranSourceFull,
    mask: *mut SiftScopeReadMaskC,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scope_rmask_members(
            m.cast(),
            keys,
            nkeys,
            keyless,
            nkeyless,
            src.cast(),
            mask,
        )
    }
}

pub(super) struct RouteCacheState {
    slots: Box<[RouteMetaSlot; ROUTE_META_CACHE_SLOTS]>,
    pool: Box<SiftPinCache>,
    registered: bool,
}

thread_local! {
    static ROUTE_CACHE: RefCell<Option<RouteCacheState>> = const { RefCell::new(None) };
}

pub(super) unsafe extern "C" fn route_slot_release(s: *mut SiftCacheSlot) {
    let slot = unsafe { &mut *s.cast::<RouteMetaSlot>() };
    unsafe {
        sift_scope_meta_close(&mut slot.meta);
        sift_rs_f2b_route_reader_free(slot.reader);
        if !slot.slot.cx.is_null() {
            sift_cache_delete_context(slot.slot.cx);
        }
        ptr::write_bytes(slot, 0, 1);
    }
}

pub(super) unsafe extern "C" fn route_inval_hit(
    s: *const SiftCacheSlot,
    arg: *const c_void,
) -> bool {
    let hash = unsafe { *arg.cast::<u32>() };
    hash == 0 || unsafe { (*s.cast::<RouteMetaSlot>()).relhash } == hash
}

pub(super) unsafe extern "C" fn route_inval_cb(hash: u32) {
    let _ = ROUTE_CACHE.try_with(|cell| {
        if let Ok(mut opt) = cell.try_borrow_mut() {
            if let Some(st) = opt.as_mut() {
                unsafe {
                    sift_pin_cache_drop_if(
                        &raw mut *st.pool,
                        route_inval_hit,
                        (&raw const hash).cast(),
                    )
                };
            }
        }
    });
}

pub(super) unsafe extern "C" fn route_oldest_cb(ctx: *mut c_void) -> u64 {
    let v = unsafe { sift_pin_cache_victim(ctx.cast()) };
    if v.is_null() { 0 } else { unsafe { (*v).used } }
}

pub(super) unsafe extern "C" fn route_evict_one_cb(ctx: *mut c_void) -> bool {
    let v = unsafe { sift_pin_cache_victim(ctx.cast()) };
    if v.is_null() {
        return false;
    }
    unsafe { sift_pin_cache_drop(ctx.cast(), v) };
    true
}

pub(super) unsafe extern "C" fn route_evict_all_cb(ctx: *mut c_void) {
    unsafe { sift_pin_cache_drop_all(ctx.cast()) };
}

pub(super) unsafe extern "C" fn route_bytes_cb(ctx: *mut c_void) -> usize {
    unsafe { sift_pin_cache_bytes(ctx.cast()) }
}

pub(super) fn with_route_cache<R>(f: impl FnOnce(&mut RouteCacheState) -> R) -> R {
    ROUTE_CACHE.with(|cell| {
        let mut opt = cell.borrow_mut();
        let st = opt.get_or_insert_with(|| {
            let mut slots: Box<[RouteMetaSlot; ROUTE_META_CACHE_SLOTS]> =
                Box::new(unsafe { core::mem::zeroed() });
            let mut pool: Box<SiftPinCache> = Box::new(unsafe { core::mem::zeroed() });
            pool.slots = slots.as_mut_ptr().cast();
            pool.stride = size_of::<RouteMetaSlot>();
            pool.n = ROUTE_META_CACHE_SLOTS as i32;
            pool.release = Some(route_slot_release);
            RouteCacheState {
                slots,
                pool,
                registered: false,
            }
        });
        if !st.registered {
            st.registered = true;
            register_pin_cache_kind(
                c"scope_reader",
                Some(route_oldest_cb),
                Some(route_evict_one_cb),
                Some(route_evict_all_cb),
                Some(route_bytes_cb),
                ptr::null_mut(),
                (&raw mut *st.pool).cast(),
                Some(route_inval_cb),
            );
        }
        f(st)
    })
}

pub(super) unsafe extern "C" fn route_read_sec_cb(
    rel: *mut c_void,
    part: *const c_void,
    sec: *const c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_part_read_sec_bytes(rel, part.cast_mut(), sec.cast(), off, len, dst.cast(), err)
    }
}

pub(super) unsafe extern "C" fn route_crc_cb(data: *const u8, len: usize) -> u32 {
    if len == 0 || data.is_null() {
        0
    } else {
        crc32c(unsafe { core::slice::from_raw_parts(data, len) })
    }
}

pub(super) unsafe extern "C" fn route_scope_read(
    arg: *mut c_void,
    off: u64,
    len: u64,
    out: *mut c_void,
) {
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_route_reader_read(arg, off, len, out.cast(), eb)
        })
    };
}

pub(super) unsafe fn route_bind(slot: &mut RouteMetaSlot, rel: *mut c_void) {
    if !slot.reader.is_null() {
        unsafe { sift_rs_f2b_route_reader_bind(slot.reader, rel) };
    }
    if !slot.meta.chunk_rebind.is_null() && !slot.meta.chunk_reader.is_null() {
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) =
            unsafe { *(&raw const slot.meta.chunk_rebind).cast() };
        unsafe { f(slot.meta.chunk_reader, rel) };
    }
}

pub(super) unsafe fn route_meta_acquire(
    rel: *mut c_void,
    sref: &CSiftManifestScopeRef,
    local: *mut RouteMetaSlot,
    pin_out: *mut *mut SiftCachePin,
) -> *mut RouteMetaSlot {
    let mut loc = CRelFileLocator::default();
    unsafe {
        sift_pg_rel_locator_copy(rel, &mut loc);
        *pin_out = ptr::null_mut();
    }
    let cur_cx = unsafe { sift_host_current_mcxt() };
    let cached = with_route_cache(|st| {
        for s in st.slots.iter_mut() {
            if s.slot.in_use
                && !s.slot.stale
                && s.locator == loc
                && s.scope_ord == sref.scope_ord
                && s.meta_gen == sref.meta_gen
                && s.header_blk == sref.header_blk
            {
                let pin = unsafe {
                    sift_pin_cache_pin(&raw mut *st.pool, &raw mut s.slot, cur_cx.cast())
                };
                unsafe {
                    route_bind(s, rel);
                    *pin_out = pin;
                }
                return s as *mut RouteMetaSlot;
            }
        }
        ptr::null_mut()
    });
    if !cached.is_null() {
        return cached;
    }
    let mut cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_cache_create_cx(c"sift cache scope reader".as_ptr(), &mut cx, eb)
        })
    };
    let old = unsafe { sift_pg_mcxt_switch(cx.cast()) };
    let mut part: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w5b_part_open(rel, sref.header_blk, sref.meta_gen, &mut part, eb)
        })
    };
    let mut meta: SiftScopeMetaC = unsafe { core::mem::zeroed() };
    let mut reader: *mut c_void = ptr::null_mut();
    let mut ok = false;
    let sec = unsafe { sift_pg_w5a_part_section(part, SEC_SCOPE_HDR) };
    if !sec.is_null() {
        let (mut ro_ok, mut rawlen, mut handle) = (false, 0u64, ptr::null_mut::<c_void>());
        unsafe {
            pg_rs_call(rel, |eb| {
                sift_rs_f2b_route_reader_open(
                    rel,
                    part,
                    sec.cast(),
                    (*sec).len,
                    route_read_sec_cb,
                    sift_pg_w5b_colz_zstd_decomp,
                    route_crc_cb,
                    &mut ro_ok,
                    &mut rawlen,
                    &mut handle,
                    eb,
                )
            });
        }
        if ro_ok {
            let obj = SiftScopeSectionC {
                p: ptr::null(),
                len: rawlen,
                off: 0,
                read: route_scope_read as *const c_void,
                arg: handle,
            };
            if unsafe { sift_scope_meta_open_range(&mut meta, &obj, SIFT_SMETA_OPEN_LAZY_TOPK) } {
                reader = handle;
                ok = true;
            } else {
                unsafe { sift_rs_f2b_route_reader_free(handle) };
            }
        }
    }
    if !ok {
        ok = unsafe {
            sift_f2_scope_open_part(rel, part, (&raw mut meta).cast(), SIFT_SMETA_OPEN_LAZY_TOPK)
        };
    }
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    if !ok {
        unsafe {
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_host_pg_mcxt_delete(cx, &mut eb);
            pg_rs_call(rel, |eb2| {
                sift_pg_w5a_corrupt(rel, c"The summary of scope is damaged.".as_ptr(), eb2)
            });
        }
    }
    unsafe {
        ptr::write_bytes(local, 0, 1);
        (*local).slot.cx = cx;
        (*local).slot.in_use = true;
        (*local).meta = meta;
        (*local).reader = reader;
    }
    let used = unsafe { sift_cache_cx_bytes(cx) };
    if unsafe { sift_cache_limit_bytes() == 0 || !sift_pg_cache_room(used) } {
        return local;
    }
    let relhash = unsafe { sift_pg_w5a_f2_rel_hash(rel) };
    with_route_cache(|st| unsafe {
        let sl = sift_pin_cache_claim(&raw mut *st.pool).cast::<RouteMetaSlot>();
        if sl.is_null() {
            return local;
        }
        sift_cache_adopt(cx);
        sift_pin_cache_fill(&raw mut *st.pool, &raw mut (*sl).slot, cx);
        (*sl).locator = loc;
        (*sl).relhash = relhash;
        (*sl).scope_ord = sref.scope_ord;
        (*sl).meta_gen = sref.meta_gen;
        (*sl).header_blk = sref.header_blk;
        (*sl).meta = meta;
        (*sl).reader = reader;
        route_bind(&mut *sl, ptr::null_mut());
        *pin_out = sift_pin_cache_pin(&raw mut *st.pool, &raw mut (*sl).slot, cur_cx.cast());
        route_bind(&mut *sl, rel);
        if !sift_cache_commit() {
            sift_pin_cache_drop(&raw mut *st.pool, &raw mut (*sl).slot);
        }
        sl
    })
}

pub(super) unsafe fn route_meta_release(slot: *mut RouteMetaSlot, pin: *mut SiftCachePin) {
    if slot.is_null() {
        return;
    }
    if unsafe { (*slot).slot.pins <= 1 } {
        unsafe { route_bind(&mut *slot, ptr::null_mut()) };
    }
    if !pin.is_null() {
        unsafe { sift_pin_cache_unpin(pin) };
    } else {
        unsafe { route_slot_release(&raw mut (*slot).slot) };
    }
}

pub(super) unsafe extern "C" fn member_head(arg: *mut c_void, gidx: u32, h: *mut CScopeGranHead) {
    let p_ptr = arg.cast::<CScopeParts>();
    let sc = unsafe { &*(*p_ptr).sc.cast::<CScopeCfgFull>() };
    let mut g = 0u32;
    let s = unsafe { sift_f2s_slot_of(p_ptr, gidx, &mut g) };
    let z = unsafe { sift_f2s_slot_zone(p_ptr, s, sc.member_leaf, g) };
    unsafe {
        (*h).member = CScopeZone {
            min: z.min,
            max: z.max,
            nnull: 0,
            has_min_max: (z.flags & SIFT_ZONE_NONE) == 0,
            _pad: [0; 3],
        };
    }
}

pub(super) unsafe extern "C" fn timed_head(arg: *mut c_void, gidx: u32, h: *mut CScopeGranHead) {
    let p_ptr = arg.cast::<CScopeParts>();
    let sc = unsafe { &*(*p_ptr).sc.cast::<CScopeCfgFull>() };
    let mut g = 0u32;
    let s = unsafe { sift_f2s_slot_of(p_ptr, gidx, &mut g) };
    let z = unsafe { sift_f2s_slot_zone(p_ptr, s, sc.time_leaf, g) };
    unsafe {
        (*h).time = CScopeZone {
            min: scale_time_i64(z.min, sc.time_unit),
            max: scale_time_i64(z.max, sc.time_unit),
            nnull: 0,
            has_min_max: (z.flags & SIFT_ZONE_NONE) == 0,
            _pad: [0; 3],
        };
        member_head(arg, gidx, h);
    }
}

/// Replaces `sift_f2s_read_mask` (`src/col/f2/scope/route.c`).
pub(crate) unsafe fn sift_f2s_read_mask(
    p: *mut CScopeParts,
    m: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    span: *const CSiftScopeSpan,
    mask: *mut SiftScopeReadMaskC,
) {
    let src = CScopeGranSourceFull {
        arg: p.cast(),
        head: if unsafe { (*span).all } {
            member_head as *const c_void
        } else {
            timed_head as *const c_void
        },
        cube: ptr::null(),
        tail_ring: ptr::null(),
        rows: ptr::null(),
        runs: ptr::null(),
        member_mask: ptr::null(),
        part_preagg: ptr::null(),
    };
    unsafe {
        sift_scope_rmask_build(
            m,
            keys,
            nkeys,
            changed,
            nchanged,
            (&raw const src).cast(),
            span,
            mask,
        );
        sift_pg_w5b_xs_mask((*mask).kept);
    }
}

pub(super) unsafe fn named_parts_open(
    rel: *mut c_void,
    store: *mut CF2Store,
    plan: *const CPlanSnapshot,
    m: *const SiftScopeMetaC,
    cfg: *const CScopeCfgFull,
    snap: *mut c_void,
    heap_out: &mut *mut c_void,
) -> *mut CScopeParts {
    let mut heap = rel;
    if !unsafe { sift_pg_store_is_table(store.cast()) } {
        unsafe { pg_rs_call(rel, |eb| sift_pg_w4_table_open_fact(rel, &mut heap, eb)) };
    }
    *heap_out = heap;
    let p = unsafe {
        sift_f2s_parts_new(
            rel,
            store.cast(),
            heap,
            cfg,
            snap,
            ptr::null_mut(),
            (*m).hdr.nparts as i32,
        )
    };
    if unsafe { sift_f2s_named_parts(p.cast(), plan.cast(), m.cast()) } == 0 {
        return p;
    }
    if heap != rel {
        unsafe { sift_pg_w4_table_close_nolock(heap) };
    }
    ptr::null_mut()
}

pub(super) unsafe fn with_scope_meta(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut c_void,
    mcxt: *mut c_void,
    ctx_name: &'static core::ffi::CStr,
    cb: impl FnOnce(
        *const CSiftScopeStorage,
        *mut CF2Store,
        *const CPlanSnapshot,
        *const SiftScopeMetaC,
    ),
) {
    let storage = unsafe { &*storage_ptr };
    let (rel, summary) = (storage.base, storage.summaries);
    let mut store_raw: *mut c_void = ptr::null_mut();
    unsafe { pg_rs_call(rel, |eb| sift_pg_f2_store_open(rel, &mut store_raw, eb)) };
    let store = store_raw.cast::<CF2Store>();
    if unsafe { sift_f2s_readiness(rel, snap) } != 0
        || (summary == rel && !unsafe { sift_f2s_supported(rel, store.cast(), ord) })
    {
        return;
    }
    unsafe { crate::f2::scope::store::common::horizon_begin_pair(rel, summary) };
    let mut scratch: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_mcxt_create(mcxt, ctx_name.as_ptr(), false, &mut scratch, eb)
        })
    };
    let old = unsafe { sift_pg_mcxt_switch(scratch) };
    let mut plan_raw: *const c_void = ptr::null();
    let mut local_slot: RouteMetaSlot = unsafe { core::mem::zeroed() };
    let mut slot: *mut RouteMetaSlot = ptr::null_mut();
    let mut pin: *mut SiftCachePin = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w5b_plan_get(rel, scratch, false, &mut plan_raw, eb)
        });
        let sref = sift_scope_storage_ref(storage_ptr.cast(), plan_raw, ord);
        if !sref.is_null() {
            slot = route_meta_acquire(summary, &*sref, &mut local_slot, &mut pin);
        }
        if !slot.is_null() && sift_f2s_schema_matches(store, &(*slot).meta) {
            cb(storage_ptr, store, plan_raw.cast(), &(*slot).meta);
        }
        route_meta_release(slot, pin);
        if summary != rel {
            sift_pg_w4_horizon_end(summary);
            sift_pg_w4_horizon_end(rel);
        }
        let _ = sift_pg_mcxt_switch(old);
        let mut eb = SiftErrBuf::zeroed();
        let _ = sift_host_pg_mcxt_delete(scratch.cast(), &mut eb);
    }
}
