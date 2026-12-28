use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::structs::{
    CColView, CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::types::CScanBatchView;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::storage::store::types::{
    CSiftColDeltaGranMap, CSiftDynZone, CSiftF2GranuleBuf, CSiftScopeL2Root,
    CSiftScopePlanSynopsis, CSiftScopePlanSynopsisKey, CSiftStorePart,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_f2_part::prune::SiftVariantExcSummary;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
pub(crate) fn pg_open_rel(oid: u32) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || crate::storage::store::types::sift_store_open_rel(oid)).map(|ptr| ptr.cast())
    }
}
pub(crate) fn pg_try_rel(oid: u32) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || crate::storage::store::types::sift_store_try_rel(oid)).map(|ptr| ptr.cast())
    }
}
pub(crate) fn pg_try_index(oid: u32) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || crate::storage::store::types::sift_store_try_index(oid))
            .map(|ptr| ptr.cast())
    }
}
pub(crate) fn pg_close_rel(rel: *mut sift_abi::HostRel, unlock: bool) {
    if !rel.is_null() {
        let _ = unsafe {
            pg_try(move || crate::storage::store::types::sift_store_close_rel(rel, unlock))
        };
    }
}
pub(crate) fn pg_close_index(rel: *mut sift_abi::HostRel) {
    if !rel.is_null() {
        let _ =
            unsafe { pg_try(move || crate::storage::store::types::sift_store_close_index(rel)) };
    }
}
pub(crate) fn pg_snap_is_mvcc(snap: *mut sift_abi::HostSnap) -> bool {
    unsafe { crate::storage::store::types::sift_store_mvcc(snap) }
}
pub(crate) fn pg_part_open_desc(
    rel: *mut sift_abi::HostRel,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftPart, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::base::api::sift_part_open_desc(rel, d.cast(), part_id)
        })
    }
}
pub(crate) fn pg_pin_open(
    rel: *mut sift_abi::HostRel,
    store: *mut CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftF2PartPin, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_open(rel, store, d.cast(), part_id)
                .cast()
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
    rel: *mut sift_abi::HostRel,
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
        crate::storage::store::op_dispatch_scan::init_read_page(unsafe { (*pin).part }, unsafe {
            (*pin).cx
        })?;
    }
    Ok(())
}
pub(crate) fn pg_pin_exc(
    rel: *mut sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
) -> Result<(*const SiftVariantExcSummary, c_int), SiftError> {
    let (op_exc, op_count) = crate::storage::store::op_dispatch::pin_exc(rel, pin.cast())?;
    Ok((op_exc.cast(), op_count))
}
pub(crate) fn pg_pin_zones(
    rel: *mut sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
    col: c_int,
) -> Result<*const SiftZone, SiftError> {
    let op_zones = crate::storage::store::op_dispatch::pin_zones(rel, pin.cast(), col)?;
    Ok(op_zones.cast())
}
pub(crate) fn pg_pin_tidx(
    rel: *mut sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
) -> Result<*const u8, SiftError> {
    unsafe {
        pg_try(move || crate::f2::storage::l0::gbuf::gbuf::sift_f2_pin_tidx(rel, pin.cast()).cast())
    }
}
pub(crate) fn pg_pin_dv_granule(
    rel: *mut sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
    g: u32,
) -> Result<*const c_void, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::dv::sift_f2_pin_dv_granule(rel, pin.cast(), g).cast()
        })
    }
}
pub(crate) fn pg_gbuf_ensure_chunks(
    rel: *mut sift_abi::HostRel,
    gb: *mut CSiftF2GranuleBuf,
    chunks: &[c_int],
) -> Result<u64, SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::slice::sift_f2_gbuf_ensure_chunks(
                rel,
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
    let op_map = crate::storage::store::op_dispatch_scan::delta_granule(
        delta,
        e.cast_mut().cast(),
        pin.cast(),
        u64::from(g),
    )?;
    Ok(op_map.cast())
}
pub(crate) struct PgExcBlocksPredArgs {
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) pin: *mut CSiftF2PartPin,
    pub(crate) cdef: *const c_void,
    pub(crate) pred: *const CColPred,
    pub(crate) exc: *const SiftVariantExcSummary,
    pub(crate) nexc: c_int,
    pub(crate) g: u32,
    pub(crate) leaf: c_int,
}
pub(crate) fn pg_exc_blocks_pred(
    PgExcBlocksPredArgs {
        rel,
        pin,
        cdef,
        pred,
        exc,
        nexc,
        g,
        leaf,
    }: PgExcBlocksPredArgs,
) -> Result<bool, SiftError> {
    crate::storage::store::filter::blocks_pred(crate::storage::store::filter::BlocksPredArgs {
        rel,
        pin: pin.cast(),
        part: unsafe { (*pin).part },
        def: cdef.cast_mut(),
        pred: pred.cast_mut().cast(),
        exc: exc.cast_mut().cast(),
        nexc,
        granule: u64::from(g),
        leaf,
    })
}
pub(crate) fn pg_part_dict_load(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    col: c_int,
    kind: c_int,
) -> Result<*const c_void, SiftError> {
    let op_dict = crate::storage::store::filter::load_dict(rel, part.cast_mut(), col, kind)?;
    Ok(op_dict.cast_const())
}
pub(crate) fn pg_dyn_subcol_zone(
    dp: *const c_void,
    subcol: i32,
    g: u32,
) -> Result<*const CSiftDynZone, SiftError> {
    let op_zone =
        crate::storage::store::filter::subcol_zone(dp.cast_mut().cast(), subcol, u64::from(g))?;
    Ok(op_zone.cast())
}
pub(crate) fn pg_decode_payloads(
    gview: *const sift_pg_col::host::types::CGranuleView,
    phys: c_int,
    v: &mut CColView,
) -> Result<(), SiftError> {
    crate::storage::store::filter::decode_payloads(
        gview.cast_mut(),
        core::ptr::from_mut(v).cast(),
        phys,
    )
}
pub(crate) fn pg_invoke_sink(
    sink: *mut c_void,
    arg: *mut c_void,
    b: *const CScanBatchView,
) -> Result<(), SiftError> {
    crate::storage::store::op_dispatch_scan::invoke_sink(sink, arg, b.cast_mut().cast())
}
pub fn pg_list_ptrs<T>(list: *mut sift_abi::PgList) -> Result<Vec<*mut T>, SiftError> {
    let lc_length =
        unsafe { crate::storage::store::types::sift_store_items(list, core::ptr::null_mut()) };
    let n = lc_length.max(0) as usize;
    let mut out = vec![ptr::null_mut::<T>(); n];
    if n > 0 {
        unsafe { crate::storage::store::types::sift_store_items(list, out.as_mut_ptr().cast()) };
    }
    Ok(out)
}
pub(crate) fn pg_synopsis_find_key(
    syn: &mut CSiftScopePlanSynopsis,
    key: i64,
) -> Result<*const CSiftScopePlanSynopsisKey, SiftError> {
    let op_found =
        crate::storage::store::op_dispatch_meta::find_key(core::ptr::from_mut(syn).cast(), key)?;
    Ok(op_found.cast())
}
pub(crate) fn pg_synopsis_may_have_key(
    syn: &mut CSiftScopePlanSynopsis,
    key: i64,
) -> Result<bool, SiftError> {
    crate::storage::store::op_dispatch_meta::may_have_key(core::ptr::from_mut(syn).cast(), key)
}
pub(crate) fn pg_scope_l2_find(meta: *const c_void, key: i64) -> Result<Option<u64>, SiftError> {
    let mut scratch: CSiftScopeL2Root = FromZeros::new_zeroed();
    let op_found = crate::storage::store::op_dispatch_meta::find_l2(
        meta.cast_mut(),
        (&raw mut scratch).cast(),
        key,
    )?;
    if op_found.is_null() {
        Ok(None)
    } else {
        Ok(Some(unsafe {
            (*op_found.cast::<CSiftScopeL2Root>()).row_count
        }))
    }
}
pub(crate) fn pg_fresh_snap() -> Result<*mut sift_abi::HostSnap, SiftError> {
    crate::storage::store::op_dispatch_meta::fresh_snapshot()
}
pub(crate) fn pg_unreg_snap(snap: *mut sift_abi::HostSnap) {
    if !snap.is_null() {
        let _ = crate::storage::store::op_dispatch_meta::unregister(snap);
    }
}
pub(crate) fn pg_errctx_push(buf: &mut [u8], rel: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    let mut eb = sift_abi::SiftErrBuf::default();
    let (st, r) = unsafe { crate::host::f2_rel_fields(rel, false, &mut eb) };
    sift_pg_base::pg::error::check_status(st, &eb)?;
    unsafe { crate::host::sift_errctx_push(buf.as_mut_ptr().cast(), r.oid) };
    Ok(())
}
pub(crate) fn pg_errctx_pop(buf: &mut [u8]) {
    unsafe {
        crate::host::sift_errctx_pop(buf.as_mut_ptr().cast());
    }
}
pub(crate) fn pg_pin_zones_for_phys(
    rel: *mut sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
    phys: *const i16,
    col: c_int,
) -> Result<(c_int, *const SiftZone), SiftError> {
    let leaf = if !phys.is_null() {
        c_int::from(unsafe { *phys.add(col as usize) })
    } else {
        col
    };
    let zones = if leaf >= 0 {
        pg_pin_zones(rel, pin, leaf)?
    } else {
        ptr::null()
    };
    Ok((leaf, zones))
}
