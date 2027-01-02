use super::SEC_SCOPE_HDR;
use super::absorb_rt::sift_pg_f2_store_open;
use super::caches::{CSiftScopeSpan, LocalPool, LocalPoolKind, sift_cache_cx_bytes};
use super::cur_rt::{sift_f2s_readiness, sift_f2s_schema_matches};
use super::ent_cb_rt::zone_of;
use super::ent_rt::parts_new;
use super::hot_cache::{SlotKey, register_pin_cache_kind, sift_cache_adopt, sift_cache_commit, slot_matches};
use super::open::add_named_parts;
use super::pack_open::CSiftManifestScopeRef;
use super::pg_leaf::{sift_host_current_mcxt, sift_pg_mcxt_create};
use super::route_reader::{
    RouteReaderHandle, sift_rs_f2b_route_reader_bind, sift_rs_f2b_route_reader_free, sift_rs_f2b_route_reader_open,
};
use super::scan_storage::CSiftScopeStorage;
use super::slot_abi::{CPlanSnapshot, sift_pg_w5a_corrupt, sift_pg_w5a_f2_rel_hash, sift_pg_w5a_part_section};
use super::slot_meta_rt::sift_f2s_slot_zone;
use super::storage_rt::storage_ref;
use super::structs::CScopeParts;
use crate::cube::abi::Section;
use crate::cube::abi::{SiftScopeGranHeadC, SiftScopeGranSourceC, SiftScopeZoneC};
use crate::cube::gran_source::{GranuleOps, SourceOps};
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeReadMaskC};
use crate::f2::cube::route_api::object::{sift_scope_meta_close, sift_scope_meta_open_range};
use crate::host::{
    sift_pin_cache_claim, sift_pin_cache_drop, sift_pin_cache_drop_if, sift_pin_cache_fill, sift_pin_cache_pin,
    sift_pin_cache_unpin,
};
use crate::scope::store::cfg::maps::sift_f2s_supported;
use crate::scope::store::cfg::structs::{CF2Store, CScopeCfgFull};
use crate::scope::store::cow::api::sift_f2_scope_open_part;
use crate::scope::store::delta::rt::{sift_pg_cache_create_cx, sift_pg_cache_room};
use crate::scope::store::pg::fact_table::FactTable;
use crate::scope::store::pg::{sift_pg_w5b_plan_get, sift_pg_w5b_xs_mask};
use crate::shared::{SiftCachePin, SiftCacheSlot, SiftPinCache};
use core::cell::RefCell;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
use sift_pg_base::zero::FromZeros;
mod member_router;
pub mod pck2_cache;
mod pck2_keyset;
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
use crate::f2::cube::api_build::sift_scope_rmask_build;
use crate::f2::cube::api_build::sift_scope_rmask_members;
use crate::f2::cube::api_io::sift_v3_part_phys_first_at;
use crate::scope::store::rt::{sift_pg_horizon_vac_end as sift_pg_w4_horizon_end, sift_pg_w5b_part_l0_head};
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
    unsafe {
        let slot = { &mut *s.cast::<RouteMetaSlot>() };
        if !slot.pck2_owner.is_null() {
            sift_pg_base::pg::externs::sift_rs_owned_drop(slot.pck2_owner);
        }
        sift_scope_meta_close(&mut slot.meta);
        sift_rs_f2b_route_reader_free(slot.reader.cast::<RouteReaderHandle>().as_mut());
        if !slot.slot.cx.is_null() {
            (sift_pg_f2_storage::host::bindings().crt.sift_cache_delete_context)(slot.slot.cx);
        }
        *slot = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
impl SlotKey<u32> for RouteMetaSlot {
    fn matches(&self, hash: &u32) -> bool {
        *hash == 0 || self.relhash == *hash
    }
}
impl LocalPool for RouteCacheState {
    fn try_with<R>(f: impl FnOnce(&mut SiftPinCache) -> R) -> Option<R> {
        ROUTE_CACHE.with(|cell| {
            let Ok(mut opt) = cell.try_borrow_mut() else {
                return None;
            };
            opt.as_mut().map(|st| f(&mut st.pool))
        })
    }
}
pub(super) extern "C" fn route_inval_cb(hash: u32) {
    let _ = ROUTE_CACHE.try_with(|cell| {
        if let Ok(mut opt) = cell.try_borrow_mut() {
            if let Some(st) = opt.as_mut() {
                unsafe {
                    sift_pin_cache_drop_if(
                        &raw mut *st.pool,
                        slot_matches::<RouteMetaSlot, u32>,
                        (&raw const hash).cast(),
                    );
                }
            }
        }
    });
}
pub(super) fn with_route_cache<R>(f: impl FnOnce(&mut RouteCacheState) -> R) -> R {
    {
        ROUTE_CACHE.with(|cell| {
            let mut opt = cell.borrow_mut();
            let st = opt.get_or_insert_with(|| {
                let mut slots: Box<[RouteMetaSlot; ROUTE_META_CACHE_SLOTS]> = Box::new(FromZeros::new_zeroed());
                let mut pool: Box<SiftPinCache> = Box::new(FromZeros::new_zeroed());
                pool.slots = slots.as_mut_ptr().cast();
                pool.stride = size_of::<RouteMetaSlot>();
                pool.n = ROUTE_META_CACHE_SLOTS as i32;
                pool.release = Some(route_slot_release);
                RouteCacheState { slots, pool, registered: false }
            });
            if !st.registered {
                st.registered = true;
                register_pin_cache_kind::<LocalPoolKind<RouteCacheState>>(c"scope_reader", None, Some(route_inval_cb));
            }
            f(st)
        })
    }
}
pub(super) fn route_bind(slot: &mut RouteMetaSlot, rel: Option<&HostRel>) {
    if !slot.reader.is_null() {
        unsafe { sift_rs_f2b_route_reader_bind(slot.reader.cast::<RouteReaderHandle>().as_mut(), rel) };
    }
    if !slot.meta.chunk_rebind.is_null() && !slot.meta.chunk_reader.is_null() {
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) = unsafe { *(&raw const slot.meta.chunk_rebind).cast() };
        unsafe { f(slot.meta.chunk_reader, rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast()) };
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) route_meta_acquire(
    rel: &HostRel,
    sref: &CSiftManifestScopeRef,
    local: &mut RouteMetaSlot,
    pin_out: &mut *mut SiftCachePin,
) -> Result<*mut RouteMetaSlot, sift_host::SiftError> => {
        let loc = rel.locator();
        *pin_out = ptr::null_mut();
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
                    let pin = { sift_pin_cache_pin(&raw mut *st.pool, &raw mut s.slot, cur_cx) };
                    route_bind(s, Some(rel));
                    *pin_out = pin;
                    return s as *mut RouteMetaSlot;
                }
            }
            ptr::null_mut()
        });
        if !cached.is_null() {
            return Ok(cached);
        }
        let mut cx: *mut sift_abi::HostMemCtx = ptr::null_mut();
        {
            crate::pg_result(rel.as_ptr(), || sift_pg_cache_create_cx(c"sift cache scope reader".as_ptr(), &mut cx))
        };
        let _mcxt = { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
        let part = {
            crate::pg_result_val(Some(rel), || {
                crate::scope::store::pg_leaf::sift_pg_part_open(rel, sref.header_blk, sref.meta_gen)
            })
        }
        .as_ptr();
        let mut meta: SiftScopeMetaC = FromZeros::new_zeroed();
        let mut reader: *mut c_void = ptr::null_mut();
        let mut ok = false;
        let sec = { sift_pg_w5a_part_section(&*part, SEC_SCOPE_HDR) };
        if !sec.is_null() {
            let (mut ro_ok, mut rawlen, mut handle) = (false, 0u64, ptr::null_mut());
            crate::pg_result(rel.as_ptr(), || {
                sift_rs_f2b_route_reader_open(
                    rel,
                    &*part,
                    &*sec.cast(),
                    (*sec).len,
                    &mut ro_ok,
                    &mut rawlen,
                    &mut handle,
                )
            });
            if ro_ok {
                let opened = {
                    let obj = Section::shared(&mut *handle.cast::<RouteReaderHandle>(), rawlen);
                    sift_scope_meta_open_range(&mut meta, obj, SIFT_SMETA_OPEN_LAZY_TOPK)
                };
                if opened {
                    reader = handle;
                    ok = true;
                } else {
                    {
                        sift_rs_f2b_route_reader_free(handle.cast::<RouteReaderHandle>().as_mut())
                    };
                }
            }
        }
        if !ok {
            ok = sift_f2_scope_open_part(
                rel.as_ptr(),
                part,
                (&raw mut meta).cast(),
                SIFT_SMETA_OPEN_LAZY_TOPK | crate::scope::store::ctree_open_rt::OPEN_SKIP_EM,
            );
        }
        drop(_mcxt);
        if !ok {
            pg_mcxt_delete(cx);
            crate::pg_result(rel.as_ptr(), || {
                sift_pg_w5a_corrupt(rel.as_ptr(), c"The summary of scope is damaged.".as_ptr())
            });
        }
        *local = sift_pg_base::zero::FromZeros::new_zeroed();
        local.slot.cx = cx;
        local.slot.in_use = true;
        local.meta = meta.alias();
        local.reader = reader;
        let local_ptr = ptr::from_mut(local);
        let used = sift_cache_cx_bytes(cx);
        if (sift_pg_f2_storage::host::bindings().crt.sift_cache_limit_bytes)() == 0 || !sift_pg_cache_room(used) {
            return Ok(local_ptr);
        }
        let relhash = sift_pg_w5a_f2_rel_hash(rel.as_ptr());
        with_route_cache(|st| {
            let sl = sift_pin_cache_claim(&raw mut *st.pool).cast::<RouteMetaSlot>();
            if sl.is_null() {
                return Ok(local_ptr);
            }
            sift_cache_adopt(cx)?;
            sift_pin_cache_fill(&raw mut *st.pool, &raw mut (*sl).slot, cx);
            (*sl).locator = loc;
            (*sl).relhash = relhash;
            (*sl).scope_ord = sref.scope_ord;
            (*sl).meta_gen = sref.meta_gen;
            (*sl).header_blk = sref.header_blk;
            (*sl).meta = meta;
            (*sl).reader = reader;
            route_bind(&mut *sl, None);
            *pin_out = sift_pin_cache_pin(&raw mut *st.pool, &raw mut (*sl).slot, cur_cx);
            route_bind(&mut *sl, Some(rel));
            if !sift_cache_commit()? {
                sift_pin_cache_drop(&raw mut *st.pool, &raw mut (*sl).slot);
            }
            Ok(sl)
        })
    };
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) route_meta_release(slot: Option<&mut RouteMetaSlot>, pin: Option<&mut SiftCachePin>) => { let Some(slot) = slot else { return; }; if slot.slot.pins <= 1 { route_bind(slot, None); } { if let Some(pin) = pin { sift_pin_cache_unpin(pin); } else { route_slot_release(&raw mut slot.slot); } } };
}
fn member_head(p: &CScopeParts, gidx: u32) -> Result<SiftScopeGranHeadC, sift_host::SiftError> {
    {
        let (s, g) = p.require_granule(gidx);
        let z = sift_f2s_slot_zone(p, s, p.cfg().member_leaf, g);
        Ok(SiftScopeGranHeadC { member: SiftScopeZoneC { nnull: 0, ..zone_of(&z, 1) }, ..Default::default() })
    }
}
fn timed_head(p: &CScopeParts, gidx: u32) -> Result<SiftScopeGranHeadC, sift_host::SiftError> {
    {
        let sc = p.cfg();
        let (s, g) = p.require_granule(gidx);
        let z = sift_f2s_slot_zone(p, s, sc.time_leaf, g);
        let time = SiftScopeZoneC { nnull: 0, ..zone_of(&z, sc.time_unit) };
        Ok(SiftScopeGranHeadC { time, ..member_head(p, gidx)? })
    }
}
const fn zones_only(
    head: unsafe fn(&CScopeParts, u32) -> Result<SiftScopeGranHeadC, sift_host::SiftError>,
) -> SourceOps {
    SourceOps::Scope(GranuleOps { head, rows: None, cube: None, member_mask: None, members: None })
}
pub(super) static MEMBER_ZONES: SourceOps = zones_only(member_head);
static TIMED_ZONES: SourceOps = zones_only(timed_head);
crate::scope::store::pg::pg_safe_fns! {
    pub(crate) sift_f2s_read_mask(p: &CScopeParts, m: &SiftScopeMetaC, keys: &[i64], changed: &[i64], span: &CSiftScopeSpan, mask: &mut SiftScopeReadMaskC,) => { let src = SiftScopeGranSourceC::new(p, if span.all { &MEMBER_ZONES } else { &TIMED_ZONES }); sift_scope_rmask_build( m, keys, (!changed.is_empty()).then_some((changed, &src)), core::ptr::from_ref(span).cast(), mask, ); sift_pg_w5b_xs_mask((*mask).kept); };
}
pub(super) fn named_parts_open<'r>(
    rel: &'r HostRel,
    store: &mut CF2Store,
    plan: &CPlanSnapshot,
    m: &SiftScopeMetaC,
    cfg: &CScopeCfgFull,
    snap: &sift_abi::HostSnap,
) -> Option<(*mut CScopeParts, FactTable<'r>)> {
    unsafe {
        let (fact, base) = (
            crate::pg_result_val(rel.as_ptr().cast::<sift_abi::HostRel>().as_ref(), || FactTable::of(rel)),
            rel.as_ptr(),
        );
        let nparts = (*m).hdr.nparts as i32;
        let p = parts_new(
            &*base,
            &mut *core::ptr::from_mut(store).cast(),
            &*fact.as_ptr(),
            cfg,
            snap,
            ptr::null_mut(),
            nparts,
        );
        (crate::pg_result_val(base.cast::<sift_abi::HostRel>().as_ref(), || add_named_parts(&mut *p, plan, m)).missing
            == 0)
            .then_some((p, fact))
    }
}
fn with_slot_pck2_cache(
    slot: Option<&mut RouteMetaSlot>,
    f: impl FnOnce(&mut Pck2Cache) -> Result<(), sift_host::SiftError>,
) -> Result<bool, sift_host::SiftError> {
    let Some(s) = slot else {
        return Ok(false);
    };
    unsafe {
        if !s.pck2_cache_tried {
            s.pck2_cache_tried = true;
            if s.meta.pair_ckpt_v2.len() > 0 {
                if let Some(cache) = Pck2Cache::open(s.meta.pair_ckpt_v2.get())? {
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
    storage_ptr: &CSiftScopeStorage,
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
    unsafe {
        let storage = storage_ptr;
        let (rel, summary) = (storage.base, storage.summaries);
        let mut store_raw = ptr::null_mut();
        crate::pg_result(rel.cast(), || {
            sift_pg_f2_store_open(rel.cast::<sift_abi::HostRel>().as_ref(), &mut store_raw)
        });
        let store = store_raw.cast::<CF2Store>();
        if { sift_f2s_readiness(rel.cast::<sift_abi::HostRel>().as_ref(), snap.as_ref()) } != 0
            || (summary == rel.cast() && !{ sift_f2s_supported(&*store, ord) })
        {
            return;
        }
        crate::f2::scope::store::common::horizon_begin_pair(
            &*rel.cast::<sift_abi::HostRel>(),
            sift_pg_base::pg::held(summary.cast::<sift_abi::HostRel>()),
        );
        let mut scratch = ptr::null_mut();
        pg_rs_call(rel.cast(), |eb| {
            sift_pg_mcxt_create(sift_pg_base::pg::context(mcxt), ctx_name.as_ptr(), false, &mut scratch, eb)
        });
        let _mcxt = { sift_pg_base::pg::PgMcxtGuard::switch(scratch) };
        let mut plan_raw = ptr::null();
        let mut local_slot: RouteMetaSlot = FromZeros::new_zeroed();
        let mut slot: *mut RouteMetaSlot = ptr::null_mut();
        let mut pin = ptr::null_mut();
        {
            crate::pg_result(rel.cast(), || {
                sift_pg_w5b_plan_get(
                    &*rel.cast::<sift_abi::HostRel>(),
                    sift_pg_base::pg::context(scratch),
                    false,
                    &mut plan_raw,
                )
            });
            let sref = crate::pg_result_val(storage.summaries.cast::<sift_abi::HostRel>().as_ref(), || {
                storage_ref(storage, plan_raw.cast::<crate::shared::CPlanSnapshot>().as_ref(), ord)
            });
            if let Some(sref) = sref {
                slot = crate::pg_result_val(rel.cast::<sift_abi::HostRel>().as_ref(), || {
                    route_meta_acquire(&*summary.cast::<sift_abi::HostRel>(), &sref, &mut local_slot, &mut pin)
                });
            }
            if !slot.is_null() && sift_f2s_schema_matches(&*store, &(*slot).meta) {
                cb(storage_ptr, store, plan_raw.cast(), slot, &(*slot).meta);
            }
            route_meta_release(slot.as_mut(), pin.as_mut());
            if summary != rel.cast() {
                sift_pg_w4_horizon_end(summary.cast());
                sift_pg_w4_horizon_end(rel.cast());
            }
            drop(_mcxt);
            pg_mcxt_delete(scratch);
        }
    }
}
