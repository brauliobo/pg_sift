use super::SEC_SCOPE_HDR;
use super::absorb_rt::sift_pg_f2_store_open;
use super::caches::{CSiftScopeSpan, sift_cache_cx_bytes, sift_cache_limit_bytes};
use super::cur_rt::{sift_f2s_readiness, sift_f2s_schema_matches};
use super::ent_rt::sift_f2s_parts_new;
use super::hot_cache::{
    register_pin_cache_kind, sift_cache_adopt, sift_cache_commit, sift_cache_delete_context,
};
use super::named_parts::sift_f2s_named_parts;
use super::pack_open::CSiftManifestScopeRef;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
    sift_pg_part_read_sec_bytes,
};
use super::route_reader::{
    sift_rs_f2b_route_reader_bind, sift_rs_f2b_route_reader_free, sift_rs_f2b_route_reader_open,
    sift_rs_f2b_route_reader_read,
};
use super::scan_storage::CSiftScopeStorage;
use super::slot_abi::{
    CPlanSnapshot, CScopeGranHead, CScopeGranSourceFull, CScopeZone, scale_time_i64,
    sift_pg_w5a_corrupt, sift_pg_w5a_f2_rel_hash, sift_pg_w5a_part_section,
};
use super::slot_meta_rt::sift_f2s_slot_zone;
use super::slot_rt::sift_f2s_slot_of;
use super::storage_api::sift_scope_storage_ref;
use super::structs::CScopeParts;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeReadMaskC, SiftScopeSectionC};
use crate::f2::cube::route_api::object::{sift_scope_meta_close, sift_scope_meta_open_range};
use crate::host::{
    sift_pin_cache_bytes, sift_pin_cache_claim, sift_pin_cache_drop, sift_pin_cache_drop_all,
    sift_pin_cache_drop_if, sift_pin_cache_fill, sift_pin_cache_pin, sift_pin_cache_unpin,
};
use crate::scope::store::cfg::maps::sift_f2s_supported;
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull, sift_pg_store_is_table};
use crate::scope::store::cow::api::sift_f2_scope_open_part;
use crate::scope::store::delta::rt::{sift_pg_cache_create_cx, sift_pg_cache_room};
use crate::scope::store::pg::{
    sift_pg_w4_table_close_nolock, sift_pg_w4_table_open_fact, sift_pg_w5b_colz_zstd_decomp,
    sift_pg_w5b_plan_get, sift_pg_w5b_xs_mask,
};
use crate::scope::store::types::sift_pg_rel_locator_copy;
use crate::shared::{SiftCachePin, SiftCacheSlot, SiftPinCache};
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_ZONE_NONE;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_wire::page::crc32c;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
mod member_router;
mod pck2_cache;
pub use self::member_router::*;
use self::pck2_cache::Pck2Cache;
pub(super) const ROUTE_META_CACHE_SLOTS: usize = 8;
pub(super) use crate::f2::consts::{SIFT_SMETA_CODED_MEM, SIFT_SMETA_NULL_FILTERED};
pub(super) use crate::f2::scope::common::{
    SIFT_PARTENTRY_HAS_TIME0, SIFT_PARTENTRY_HAS_TIME1, SIFT_SMETA_OPEN_LAZY_TOPK,
};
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
    pck2_cache: *mut Pck2Cache,
    pck2_owner: *mut sift_abi::handles::SiftRsOwned,
    pck2_cache_tried: bool,
}
sift_pg_base::from_zeros!(RouteMetaSlot);
pub(super) use crate::f2::scope::store::members_scan_rt::CColVal;
pub(crate) use crate::shared::CColPred;
pub(crate) use sift_pg_f2_storage::host::CScopeRouter;
const _: () = {
    assert!(size_of::<CScopeRouter>() == 40);
    assert!(offset_of!(CScopeRouter, parts) == 32);
    assert!(size_of::<CColVal>() == 48);
    assert!(size_of::<CColPred>() == 32);
};
use crate::f2::cube::api_io::sift_v3_part_phys_first_at;
use crate::scope::store::rt::{
    sift_pg_horizon_vac_end as sift_pg_w4_horizon_end, sift_pg_w5b_part_l0_head,
    sift_pg_w5b_part_open,
};
#[inline]
unsafe fn sift_scope_rmask_build(
    m: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    span: *const CSiftScopeSpan,
    mask: *mut SiftScopeReadMaskC,
) {
    unsafe {
        crate::f2::cube::api_build::sift_scope_rmask_build(
            m,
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
#[inline]
unsafe fn sift_scope_rmask_members(
    m: &SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    keyless: *const i64,
    nkeyless: u32,
    src: *const CScopeGranSourceFull,
    mask: *mut SiftScopeReadMaskC,
) {
    unsafe {
        crate::f2::cube::api_build::sift_scope_rmask_members(
            m,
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
impl Drop for RouteCacheState {
    fn drop(&mut self) {
        for slot in self.slots.iter_mut() {
            if !slot.pck2_owner.is_null() {
                unsafe { sift_pg_base::pg::externs::sift_rs_owned_drop(slot.pck2_owner) };
                slot.pck2_owner = ptr::null_mut();
                slot.pck2_cache = ptr::null_mut();
            }
        }
    }
}
sift_pg_base::pg_backend_local! {
    static ROUTE_CACHE: RefCell<Option<RouteCacheState>> = const { RefCell::new(None) };
}
pub(super) unsafe extern "C" fn route_slot_release(s: *mut SiftCacheSlot) {
    let slot = unsafe { &mut *s.cast::<RouteMetaSlot>() };
    unsafe {
        if !slot.pck2_owner.is_null() {
            sift_pg_base::pg::externs::sift_rs_owned_drop(slot.pck2_owner);
        }
        sift_scope_meta_close(&mut slot.meta);
        sift_rs_f2b_route_reader_free(slot.reader.cast());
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
    unsafe {
        let hash = *arg.cast::<u32>();
        hash == 0 || { (*s.cast::<RouteMetaSlot>()).relhash } == hash
    }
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
pub(super) use crate::f2::scope::store::pairs_rt::pairs_evict_one_cb as route_evict_one_cb;
pub(super) use crate::f2::scope::store::pairs_rt::pairs_oldest_cb as route_oldest_cb;
pub(super) unsafe extern "C" fn route_evict_all_cb(ctx: *mut c_void) {
    unsafe { sift_pin_cache_drop_all(ctx) };
}
pub(super) unsafe extern "C" fn route_bytes_cb(ctx: *mut c_void) -> usize {
    unsafe { sift_pin_cache_bytes(ctx) }
}
pub(super) fn with_route_cache<R>(f: impl FnOnce(&mut RouteCacheState) -> R) -> R {
    {
        ROUTE_CACHE.with(|cell| {
            let mut opt = cell.borrow_mut();
            let st = opt.get_or_insert_with(|| {
                let mut slots: Box<[RouteMetaSlot; ROUTE_META_CACHE_SLOTS]> =
                    Box::new(FromZeros::new_zeroed());
                let mut pool: Box<SiftPinCache> = Box::new(FromZeros::new_zeroed());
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
}
pub(super) unsafe fn route_read_sec_cb(
    rel: *mut HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const c_void,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::status_of(
            &mut *err,
            sift_pg_part_read_sec_bytes(rel, part.cast_mut(), sec.cast(), off, len, dst.cast()),
        )
    }
}
pub(super) unsafe fn route_crc_cb(data: *const u8, len: usize) -> u32 {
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
        pg_global::result(|| {
            sift_rs_f2b_route_reader_read(
                arg.cast(),
                off,
                len,
                opt_slice_mut(out.cast(), len as usize),
            )
        })
    };
}
pub(super) unsafe fn route_bind(slot: &mut RouteMetaSlot, rel: *mut HostRel) {
    if !slot.reader.is_null() {
        unsafe { sift_rs_f2b_route_reader_bind(slot.reader.cast(), rel) };
    }
    if !slot.meta.chunk_rebind.is_null() && !slot.meta.chunk_reader.is_null() {
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) =
            unsafe { *(&raw const slot.meta.chunk_rebind).cast() };
        unsafe { f(slot.meta.chunk_reader, rel.cast()) };
    }
}
pub(super) unsafe fn route_meta_acquire(
    rel: *mut HostRel,
    sref: &CSiftManifestScopeRef,
    local: *mut RouteMetaSlot,
    pin_out: &mut *mut SiftCachePin,
) -> *mut RouteMetaSlot {
    let mut loc = CRelFileLocator::default();
    unsafe {
        sift_pg_rel_locator_copy(rel, &mut loc);
        *pin_out = ptr::null_mut();
    }
    let cur_cx = sift_host_current_mcxt();
    let cached = with_route_cache(|st| {
        for s in st.slots.iter_mut() {
            if s.slot.in_use
                && !s.slot.stale
                && s.locator == loc
                && s.scope_ord == sref.scope_ord
                && s.meta_gen == sref.meta_gen
                && s.header_blk == sref.header_blk
            {
                let pin = unsafe { sift_pin_cache_pin(&raw mut *st.pool, &raw mut s.slot, cur_cx) };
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
            crate::status_of(
                eb,
                sift_pg_cache_create_cx(c"sift cache scope reader".as_ptr(), &mut cx),
            )
        })
    };
    let old = unsafe { sift_pg_mcxt_switch(cx) };
    let mut part = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            crate::status_of(
                eb,
                sift_pg_w5b_part_open(rel, sref.header_blk, sref.meta_gen, &mut part),
            )
        })
    };
    let mut meta: SiftScopeMetaC = FromZeros::new_zeroed();
    let mut reader: *mut c_void = ptr::null_mut();
    let mut ok = false;
    let sec = unsafe { sift_pg_w5a_part_section(part, SEC_SCOPE_HDR) };
    if !sec.is_null() {
        let (mut ro_ok, mut rawlen, mut handle) = (false, 0u64, ptr::null_mut());
        unsafe {
            crate::pg_result(rel, || {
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
                )
            });
        }
        if ro_ok {
            let obj = SiftScopeSectionC {
                p: ptr::null(),
                len: rawlen,
                off: 0,
                read: (route_scope_read as *const u8).cast(),
                arg: handle,
            };
            if unsafe { sift_scope_meta_open_range(&mut meta, &obj, SIFT_SMETA_OPEN_LAZY_TOPK) } {
                reader = handle;
                ok = true;
            } else {
                unsafe { sift_rs_f2b_route_reader_free(handle.cast()) };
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
            let mut eb = SiftErrBuf::default();
            let _ = sift_host_pg_mcxt_delete(cx, &mut eb);
            pg_rs_call(rel, |eb2| {
                crate::status_of(
                    eb2,
                    sift_pg_w5a_corrupt(rel, c"The summary of scope is damaged.".as_ptr()),
                )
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
        *pin_out = sift_pin_cache_pin(&raw mut *st.pool, &raw mut (*sl).slot, cur_cx);
        route_bind(&mut *sl, rel);
        if !sift_cache_commit() {
            sift_pin_cache_drop(&raw mut *st.pool, &raw mut (*sl).slot);
        }
        sl
    })
}
pub(super) unsafe fn route_meta_release(slot: *mut RouteMetaSlot, pin: *mut SiftCachePin) {
    unsafe {
        if slot.is_null() {
            return;
        }
        if (*slot).slot.pins <= 1 {
            route_bind(&mut *slot, ptr::null_mut());
        }
        if !pin.is_null() {
            sift_pin_cache_unpin(pin);
        } else {
            route_slot_release(&raw mut (*slot).slot);
        }
    }
}
pub(super) unsafe extern "C" fn member_head(arg: *mut c_void, gidx: u32, h: *mut CScopeGranHead) {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let sc = &*(*p_ptr).sc.cast::<CScopeCfgFull>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let z = sift_f2s_slot_zone(p_ptr, s, sc.member_leaf, g);
        (*h).member = CScopeZone {
            min: z.lo_bits as i64,
            max: z.hi_bits as i64,
            nnull: 0,
            has_min_max: (z.flags & SIFT_ZONE_NONE) == 0,
            _pad: [0; 3],
        };
    }
}
pub(super) unsafe extern "C" fn timed_head(arg: *mut c_void, gidx: u32, h: *mut CScopeGranHead) {
    unsafe {
        let p_ptr = arg.cast::<CScopeParts>();
        let sc = &*(*p_ptr).sc.cast::<CScopeCfgFull>();
        let mut g = 0u32;
        let s = sift_f2s_slot_of(p_ptr, gidx, &mut g);
        let z = sift_f2s_slot_zone(p_ptr, s, sc.time_leaf, g);
        (*h).time = CScopeZone {
            min: scale_time_i64(z.lo_bits as i64, sc.time_unit),
            max: scale_time_i64(z.hi_bits as i64, sc.time_unit),
            nnull: 0,
            has_min_max: (z.flags & SIFT_ZONE_NONE) == 0,
            _pad: [0; 3],
        };
        member_head(arg, gidx, h);
    }
}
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
    unsafe {
        let src = CScopeGranSourceFull {
            arg: p.cast(),
            head: if (*span).all {
                (member_head as *const u8).cast()
            } else {
                (timed_head as *const u8).cast()
            },
            cube: ptr::null(),
            tail_ring: ptr::null(),
            rows: ptr::null(),
            runs: ptr::null(),
            member_mask: ptr::null(),
            part_preagg: ptr::null(),
        };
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
    rel: *mut HostRel,
    store: *mut CF2Store,
    plan: *const CPlanSnapshot,
    m: *const SiftScopeMetaC,
    cfg: &CScopeCfgFull,
    snap: *mut sift_abi::HostSnap,
    heap_out: &mut *mut c_void,
) -> *mut CScopeParts {
    unsafe {
        let mut heap = rel;
        if !sift_pg_store_is_table(store.cast()) {
            pg_rs_call(rel, |eb| {
                crate::status_of(eb, sift_pg_w4_table_open_fact(rel, &mut heap))
            });
        }
        *heap_out = heap.cast();
        let p = sift_f2s_parts_new(
            rel,
            store.cast(),
            heap,
            cfg,
            snap,
            ptr::null_mut(),
            (*m).hdr.nparts as i32,
        );
        if sift_f2s_named_parts(p.cast(), plan.cast(), m.cast()) == 0 {
            return p;
        }
        if heap != rel {
            sift_pg_w4_table_close_nolock(heap);
        }
        ptr::null_mut()
    }
}
unsafe fn with_slot_pck2_cache(
    slot: *mut RouteMetaSlot,
    f: impl FnOnce(&mut Pck2Cache) -> Result<(), sift_host::SiftError>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if slot.is_null() {
            return Ok(false);
        }
        let s = &mut *slot;
        if !s.pck2_cache_tried {
            s.pck2_cache_tried = true;
            if s.meta.pair_ckpt_v2.len > 0 {
                if let Some(cache) = Pck2Cache::open((&raw const s.meta.pair_ckpt_v2).cast())? {
                    let (raw, owner) = sift_pg_base::pg::mcxt::pg_own_box(s.slot.cx, cache)?;
                    s.pck2_cache = raw;
                    s.pck2_owner = owner;
                }
            }
        }
        if s.pck2_cache.is_null() {
            Ok(false)
        } else {
            f(&mut *s.pck2_cache)?;
            Ok(true)
        }
    }
}
pub(super) unsafe fn with_scope_meta(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    mcxt: *mut sift_abi::HostMemCtx,
    ctx_name: &'static core::ffi::CStr,
    cb: impl FnOnce(
        *const CSiftScopeStorage,
        *mut CF2Store,
        *const CPlanSnapshot,
        *mut RouteMetaSlot,
        *const SiftScopeMetaC,
    ),
) {
    let storage = unsafe { &*storage_ptr };
    let (rel, summary) = (storage.base, storage.summaries);
    let mut store_raw = ptr::null_mut();
    unsafe {
        pg_rs_call(rel.cast(), |eb| {
            crate::status_of(eb, sift_pg_f2_store_open(rel.cast(), &mut store_raw))
        })
    };
    let store = store_raw.cast::<CF2Store>();
    if unsafe { sift_f2s_readiness(rel.cast(), snap) } != 0
        || (summary == rel.cast() && !unsafe { sift_f2s_supported(rel.cast(), store.cast(), ord) })
    {
        return;
    }
    unsafe { crate::f2::scope::store::common::horizon_begin_pair(rel.cast(), summary.cast()) };
    let mut scratch = ptr::null_mut();
    unsafe {
        pg_rs_call(rel.cast(), |eb| {
            sift_pg_mcxt_create(mcxt, ctx_name.as_ptr(), false, &mut scratch, eb)
        })
    };
    let old = unsafe { sift_pg_mcxt_switch(scratch) };
    let mut plan_raw = ptr::null();
    let mut local_slot: RouteMetaSlot = FromZeros::new_zeroed();
    let mut slot: *mut RouteMetaSlot = ptr::null_mut();
    let mut pin = ptr::null_mut();
    unsafe {
        pg_rs_call(rel.cast(), |eb| {
            crate::status_of(
                eb,
                sift_pg_w5b_plan_get(rel.cast(), scratch, false, &mut plan_raw),
            )
        });
        let sref = sift_scope_storage_ref(storage_ptr, plan_raw.cast(), ord);
        if !sref.is_null() {
            slot = route_meta_acquire(summary.cast(), &*sref, &mut local_slot, &mut pin);
        }
        if !slot.is_null() && sift_f2s_schema_matches(store, &(*slot).meta) {
            cb(storage_ptr, store, plan_raw.cast(), slot, &(*slot).meta);
        }
        route_meta_release(slot, pin);
        if summary != rel.cast() {
            sift_pg_w4_horizon_end(summary.cast());
            sift_pg_w4_horizon_end(rel.cast());
        }
        let _ = sift_pg_mcxt_switch(old);
        let mut eb = SiftErrBuf::default();
        let _ = sift_host_pg_mcxt_delete(scratch, &mut eb);
    }
}
