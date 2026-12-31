use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::structs::{
    CColView, CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::types::CScanBatchView;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::host::{SiftScopeL2RootC, SiftScopeMetaC};
pub(crate) use crate::storage::store::types::sift_store_mvcc;
use crate::storage::store::types::{
    CSiftColDeltaGranMap, CSiftDynZone, CSiftF2GranuleBuf, CSiftScopePlanSynopsis, CSiftScopePlanSynopsisKey,
    CSiftStorePart,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_part::prune::SiftVariantExcSummary;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields;
use sift_pg_base::zero::FromZeros;
pub fn pg_open_rel(oid: u32) -> Result<*mut HostRel, SiftError> {
    // SAFETY: `relation_open` takes any OID and raises on error inside `pg_try`.
    unsafe {
        pg_try(move || sift_pg_base::pg::server::relation_open(oid, sift_pg_base::abi::consts::ACCESS_SHARE_LOCK))
    }
}
pub fn pg_close_rel(rel: *mut HostRel, unlock: bool) {
    if !rel.is_null() {
        // SAFETY: external caller owns the relation handle returned by `pg_open_rel`.
        let _ = unsafe { pg_try(move || crate::storage::store::types::sift_store_close_rel(rel, unlock)) };
    }
}
pub(crate) fn pg_part_open_desc(
    rel: &sift_abi::HostRel,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftPart, SiftError> {
    unsafe { pg_try(move || crate::f2::storage::part::base::api::sift_part_open_desc(rel.as_ptr(), d.cast(), part_id)) }
}
pub(crate) fn pg_pin_open(
    rel: &sift_abi::HostRel,
    store: *mut CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftF2PartPin, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_open(rel.as_ptr(), store, d.cast(), part_id).cast()
        })
    }
}
pub(crate) fn pg_pin_release(pin: *mut CSiftF2PartPin) {
    if !pin.is_null() {
        let _ = crate::storage::store::op_dispatch::release_pin(pin.cast());
    }
}
pub(crate) fn pg_pin_open_and_attach(
    p: *mut CSiftStorePart,
    rel: &sift_abi::HostRel,
    store: *mut CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftF2PartPin, SiftError> {
    let pin = pg_pin_open(rel, store, d, part_id)?;
    crate::storage::store::op_dispatch_scan::attach_slot(
        pin.cast(),
        unsafe { (&raw mut (*p).pin_slot).cast() },
        unsafe { (&raw mut (*p).pin).cast() },
    );
    unsafe { (*pin).ext_holds += 1 };
    Ok(pin)
}
pub(crate) fn pg_pin_ensure_read_page(pin: *mut CSiftF2PartPin) -> Result<(), SiftError> {
    if unsafe { (*(*pin).part).read_page.is_null() } {
        crate::storage::store::op_dispatch_scan::init_read_page(unsafe { (*pin).part }, unsafe { (*pin).cx })?;
    }
    Ok(())
}
pub(crate) fn pg_pin_exc(
    rel: &sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
) -> Result<(*const SiftVariantExcSummary, c_int), SiftError> {
    let (op_exc, op_count) = crate::storage::store::op_dispatch::pin_exc(rel.as_ptr(), pin.cast())?;
    Ok((op_exc.cast(), op_count))
}
pub(crate) fn pg_pin_zones(
    rel: &sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
    col: c_int,
) -> Result<*const SiftZone, SiftError> {
    let op_zones = crate::storage::store::op_dispatch::pin_zones(rel.as_ptr(), pin.cast(), col)?;
    Ok(op_zones.cast())
}
pub(crate) fn pg_pin_tidx(rel: &sift_abi::HostRel, pin: *mut CSiftF2PartPin) -> Result<*const u8, SiftError> {
    unsafe { pg_try(move || crate::f2::storage::l0::gbuf::gbuf::sift_f2_pin_tidx(rel.as_ptr(), pin.cast()).cast()) }
}
pub(crate) fn pg_pin_dv_granule(
    rel: &sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
    g: u32,
) -> Result<*const c_void, SiftError> {
    unsafe {
        pg_try(move || crate::f2::storage::l0::gbuf::dv::sift_f2_pin_dv_granule(rel.as_ptr(), pin.cast(), g).cast())
    }
}
pub(crate) fn pg_gbuf_ensure_chunks(
    rel: &sift_abi::HostRel,
    gb: *mut CSiftF2GranuleBuf,
    chunks: &[c_int],
) -> Result<u64, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::slice::sift_f2_gbuf_ensure_chunks(
                rel.as_ptr(),
                gb.cast(),
                chunks.as_ptr(),
                chunks.len() as i32,
            )
        })
    }
}
pub(crate) fn pg_gbuf_tids(gb: *mut CSiftF2GranuleBuf) -> Result<*const u64, SiftError> {
    unsafe { pg_try(move || crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_tids(gb.cast())) }
}
pub(crate) fn pg_col_delta_granule(
    delta: *mut c_void,
    e: *const CSiftPartitionEntry,
    pin: *mut CSiftF2PartPin,
    g: u32,
) -> Result<*const CSiftColDeltaGranMap, SiftError> {
    if delta.is_null() {
        return Ok(ptr::null());
    }
    let op_map =
        crate::storage::store::op_dispatch_scan::delta_granule(delta, e.cast_mut().cast(), pin.cast(), u64::from(g))?;
    Ok(op_map.cast())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pg_exc_blocks_pred(
    rel: &sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
    cdef: *const c_void,
    pred: *const CColPred,
    exc: *const SiftVariantExcSummary,
    nexc: c_int,
    g: u32,
    leaf: c_int,
) -> Result<bool, SiftError> {
    // SAFETY: `rel` is open; caller supplies live `pin`, `cdef`, `pred`, and `exc` pointers.
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::pin_scan::sift_f2_exc_blocks_pred(
                crate::f2::storage::part::pin_scan::SiftF2ExcBlocksPredArgs {
                    rel: rel.as_ptr(),
                    pin: pin.cast(),
                    part: (*pin).part,
                    def: cdef.cast(),
                    pred,
                    ex: exc.cast(),
                    nex: nexc,
                    g,
                    col: leaf,
                },
            )
        })
    }
}
pub(crate) fn pg_part_dict_load(
    rel: &sift_abi::HostRel,
    part: *const CSiftPart,
    col: c_int,
    kind: c_int,
) -> Result<*const c_void, SiftError> {
    // SAFETY: `rel` is open and caller supplies a live `part`.
    unsafe {
        pg_try(move || {
            crate::f2::storage::build::scan::op_dispatch::sift_part_dict_load(rel.as_ptr(), part.cast_mut(), col, kind)
                .cast()
        })
    }
}
pub(crate) fn pg_dyn_subcol_zone(dp: *const c_void, subcol: i32, g: u32) -> Result<*const CSiftDynZone, SiftError> {
    // SAFETY: caller supplies a live dynamic part pointer.
    unsafe { pg_try(move || crate::f2::storage::root::api::sift_dyn_subcol_zone(dp.cast(), subcol, g).cast()) }
}
pub(crate) fn pg_decode_payloads(
    gview: *const sift_pg_col::host::types::CGranuleView,
    phys: c_int,
    v: &mut CColView,
) -> Result<(), SiftError> {
    let dst = core::ptr::from_mut(v).cast();
    // SAFETY: caller supplies a live granule `gview`.
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::view::sift_f2_decode_payloads(gview.cast_mut(), phys, dst);
        })
    }
}
pub(crate) fn pg_invoke_sink(sink: *mut c_void, arg: *mut c_void, b: *const CScanBatchView) -> Result<(), SiftError> {
    crate::storage::store::op_dispatch_scan::invoke_sink(sink, arg, b.cast_mut().cast())
}
pub fn pg_list_ptrs<T>(list: *mut sift_abi::PgList) -> Result<Vec<*mut T>, SiftError> {
    Ok(unsafe { sift_pg_base::pg::list_iter::<T>(list).collect() })
}
pub(crate) fn pg_synopsis_find_key(
    syn: &mut CSiftScopePlanSynopsis,
    key: i64,
) -> Result<*const CSiftScopePlanSynopsisKey, SiftError> {
    let op_found = crate::storage::store::op_dispatch_meta::find_key(core::ptr::from_mut(syn).cast(), key)?;
    Ok(op_found.cast())
}
pub(crate) fn pg_synopsis_may_have_key(syn: &mut CSiftScopePlanSynopsis, key: i64) -> Result<bool, SiftError> {
    crate::storage::store::op_dispatch_meta::may_have_key(core::ptr::from_mut(syn).cast(), key)
}
pub(crate) fn pg_scope_l2_find(meta: *const SiftScopeMetaC, key: i64) -> Result<Option<u64>, SiftError> {
    let mut scratch = SiftScopeL2RootC::new_zeroed();
    let found = crate::storage::store::op_dispatch_meta::find_l2(meta, &mut scratch, key)?;
    Ok(unsafe { found.as_ref().map(|root| root.row_count) })
}
pub(crate) fn pg_fresh_snap() -> Result<*mut sift_abi::HostSnap, SiftError> {
    crate::storage::store::op_dispatch_meta::fresh_snapshot()
}
pub(crate) fn pg_unreg_snap(snap: *mut sift_abi::HostSnap) {
    if !snap.is_null() {
        let _ = crate::storage::store::op_dispatch_meta::unregister(snap);
    }
}
pub(crate) fn pg_errctx_push(buf: &mut [u8], rel: &sift_abi::HostRel) -> Result<(), SiftError> {
    // SAFETY: `buf` is a `SIFT_ERRCTX_BYTES`-byte stack buffer popped before leaving the frame.
    unsafe { crate::host::sift_errctx_push(buf.as_mut_ptr().cast(), rel.oid()) };
    Ok(())
}
pub(crate) fn pg_errctx_pop(buf: &mut [u8]) {
    unsafe {
        crate::host::sift_errctx_pop(buf.as_mut_ptr().cast());
    }
}
pub(crate) fn pg_pin_zones_for_phys(
    rel: &sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
    phys: *const i16,
    col: c_int,
) -> Result<(c_int, *const SiftZone), SiftError> {
    let leaf = if !phys.is_null() { c_int::from(unsafe { *phys.add(col as usize) }) } else { col };
    let zones = if leaf >= 0 { pg_pin_zones(rel, pin, leaf)? } else { ptr::null() };
    Ok((leaf, zones))
}
