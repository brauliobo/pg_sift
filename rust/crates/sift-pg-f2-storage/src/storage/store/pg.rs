use crate::f2::storage::abi::base::{CColDef, CColPred};
use crate::f2::storage::abi::structs::{
    CColView, CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::types::CScanBatchView;
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::host::{SiftScopeL2RootC, SiftScopeMetaC};
pub(crate) use crate::storage::store::types::sift_store_mvcc;
use crate::storage::store::types::{CSiftColDeltaGranMap, CSiftF2GranuleBuf, CSiftScopePlanSynopsis, CSiftStorePart};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_f2_part::prune::SiftVariantExcSummary;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRef;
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
pub(crate) unsafe fn pg_part_open_desc(
    rel: &sift_abi::HostRel,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftPart, SiftError> {
    let d = ptr::from_ref(d).cast();
    unsafe { pg_try(move || crate::f2::storage::part::base::api::sift_part_open_desc(rel.as_ptr(), d, part_id)) }
}
pub(crate) unsafe fn pg_pin_open(
    rel: &sift_abi::HostRel,
    store: &CSiftF2Store,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftF2PartPin, SiftError> {
    let (store, d) = (ptr::from_ref(store).cast_mut(), ptr::from_ref(d).cast());
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_open(rel.as_ptr(), store, d, part_id).cast()
        })
    }
}
pub(crate) unsafe fn pg_pin_release(pin: Option<PgRef<'_, CSiftF2PartPin>>) {
    if let Some(pin) = pin {
        let _ = unsafe {
            pg_try(move || {
                crate::f2::storage::l0::gbuf::pin_cache::sift_f2_pin_release(pin.as_ptr().cast());
            })
        };
    }
}
pub(crate) unsafe fn pg_pin_open_and_attach(
    p: &mut CSiftStorePart,
    rel: &sift_abi::HostRel,
    store: &CSiftF2Store,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftF2PartPin, SiftError> {
    unsafe {
        let pin = pg_pin_open(rel, store, d, part_id)?;
        crate::storage::root::stor::gbuf::pin_slot_attach(
            &*pin.cast(),
            &mut *(&raw mut p.pin_slot).cast(),
            Some(&mut *(&raw mut p.pin).cast()),
        );
        (*pin).ext_holds += 1;
        Ok(pin)
    }
}
pub(crate) unsafe fn pg_pin_ensure_read_page(pin: &mut CSiftF2PartPin) -> Result<(), SiftError> {
    unsafe {
        let part = &mut *pin.part_ptr();
        if part.read_page.is_null() {
            let rp =
                super::types::pg_alloc0(pin.cx, core::mem::size_of::<sift_pg_col::host::types::CSiftPartReadPage>())?;
            part.read_page = rp.cast();
            part.read_page_mask = 0;
        }
    }
    Ok(())
}
pub(crate) unsafe fn pg_pin_exc(
    rel: &sift_abi::HostRel,
    pin: &mut CSiftF2PartPin,
) -> Result<(*const SiftVariantExcSummary, c_int), SiftError> {
    let pin = ptr::from_mut(pin).cast();
    unsafe {
        pg_try(move || {
            let mut count: c_int = 0;
            let exc = crate::f2::storage::root::trampolines::sift_f2_pin_exc(rel.as_ptr(), pin, &mut count).cast();
            (exc, count)
        })
    }
}
pub(crate) unsafe fn pg_pin_zones(
    rel: &sift_abi::HostRel,
    pin: &mut CSiftF2PartPin,
    col: c_int,
) -> Result<*const SiftZone, SiftError> {
    let pin = ptr::from_mut(pin).cast();
    unsafe { pg_try(move || crate::f2::storage::root::trampolines::sift_f2_pin_zones(rel, &*pin, col).cast()) }
}
pub(crate) unsafe fn pg_pin_tidx(rel: &sift_abi::HostRel, pin: &mut CSiftF2PartPin) -> Result<*const u8, SiftError> {
    let pin = ptr::from_mut(pin).cast();
    unsafe { pg_try(move || crate::f2::storage::l0::gbuf::gbuf::sift_f2_pin_tidx(rel.as_ptr(), pin).cast()) }
}
pub(crate) unsafe fn pg_pin_dv_granule(
    rel: &sift_abi::HostRel,
    pin: &mut CSiftF2PartPin,
    g: u32,
) -> Result<*const c_void, SiftError> {
    let pin = ptr::from_mut(pin).cast();
    unsafe { pg_try(move || crate::f2::storage::l0::gbuf::dv::sift_f2_pin_dv_granule(rel.as_ptr(), pin, g).cast()) }
}
pub(crate) unsafe fn pg_gbuf_ensure_chunks(
    rel: &sift_abi::HostRel,
    gb: &mut CSiftF2GranuleBuf,
    chunks: &[c_int],
) -> Result<u64, SiftError> {
    let gb = ptr::from_mut(gb).cast();
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::gbuf::slice::sift_f2_gbuf_ensure_chunks(
                rel.as_ptr(),
                gb,
                chunks.as_ptr(),
                chunks.len() as i32,
            )
        })
    }
}
pub(crate) unsafe fn pg_gbuf_tids(gb: &mut CSiftF2GranuleBuf) -> Result<*const u64, SiftError> {
    let gb = ptr::from_mut(gb).cast();
    unsafe { pg_try(move || crate::f2::storage::l0::gbuf::gbuf::sift_f2_gbuf_tids(gb)) }
}
pub(crate) unsafe fn pg_col_delta_granule(
    delta: Option<&sift_abi::handles::SiftColDeltaScan>,
    e: &CSiftPartitionEntry,
    pin: &mut CSiftF2PartPin,
    g: u32,
) -> Result<*const CSiftColDeltaGranMap, SiftError> {
    let Some(delta) = delta else {
        return Ok(ptr::null());
    };
    unsafe {
        let mut gm = ptr::null();
        crate::host::sift_rs_col_delta_scan_granule(
            delta.as_ptr().cast(),
            ptr::from_ref(e).cast(),
            ptr::from_mut(pin).cast(),
            g,
            &mut gm,
        )?;
        Ok(gm.cast())
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn pg_exc_blocks_pred(
    rel: &sift_abi::HostRel,
    pin: &mut CSiftF2PartPin,
    part: &CSiftPart,
    cdef: Option<&CColDef>,
    pred: &CColPred,
    exc: &[SiftVariantExcSummary],
    g: u32,
    leaf: c_int,
) -> Result<bool, SiftError> {
    let (pin, part, def, pred, ex, nex) = (
        ptr::from_mut(pin).cast(),
        ptr::from_ref(part),
        cdef.map_or(ptr::null(), ptr::from_ref),
        ptr::from_ref(pred),
        if exc.is_empty() { ptr::null() } else { exc.as_ptr().cast() },
        exc.len() as c_int,
    );
    // SAFETY: `rel` is open; caller supplies live `pin`, `part`, `cdef`, `pred`, and `exc`.
    unsafe {
        pg_try(move || {
            crate::f2::storage::part::pin_scan::sift_f2_exc_blocks_pred(
                crate::f2::storage::part::pin_scan::SiftF2ExcBlocksPredArgs {
                    rel: rel.as_ptr(),
                    pin,
                    part,
                    def,
                    pred,
                    ex,
                    nex,
                    g,
                    col: leaf,
                },
            )
        })
    }
}
pub(crate) unsafe fn pg_part_dict_load(
    rel: &sift_abi::HostRel,
    part: &CSiftPart,
    col: c_int,
    kind: c_int,
) -> Result<*const c_void, SiftError> {
    let part = ptr::from_ref(part).cast_mut();
    // SAFETY: `rel` is open and caller supplies a live `part`.
    unsafe {
        pg_try(move || {
            crate::f2::storage::build::scan::op_dispatch::sift_part_dict_load(rel.as_ptr(), part, col, kind).cast()
        })
    }
}
pub(crate) fn pg_decode_payloads(
    gview: &sift_pg_col::host::types::CGranuleView,
    phys: c_int,
    v: &mut CColView,
) -> Result<(), SiftError> {
    // SAFETY: caller supplies a live granule `gview`.
    unsafe {
        pg_try(move || {
            crate::f2::storage::root::view::sift_f2_decode_payloads(gview, phys, &mut *ptr::from_mut(v).cast());
        })
    }
}
pub(crate) unsafe fn pg_invoke_sink(sink: *mut c_void, arg: *mut c_void, b: &CScanBatchView) -> Result<(), SiftError> {
    let b = ptr::from_ref(b).cast();
    unsafe {
        pg_try(move || {
            let f: unsafe extern "C" fn(*mut c_void, *const c_void) = *(&raw const sink).cast();
            f(arg, b);
        })
    }
}
pub unsafe fn pg_list_ptrs<T>(list: Option<&sift_abi::PgList>) -> Result<Vec<*mut T>, SiftError> {
    let list = list.map_or(ptr::null_mut(), |l| ptr::from_ref(l).cast_mut());
    Ok(unsafe { sift_pg_base::pg::list_iter::<T>(list).collect() })
}
pub(crate) fn pg_synopsis_find_key(
    syn: &mut CSiftScopePlanSynopsis,
    key: i64,
) -> Result<*const sift_f2_wire::synopses::spsy::SiftScopePlanSynopsisKey, SiftError> {
    let syn = core::ptr::from_mut(syn).cast();
    unsafe { pg_try(move || (crate::host::bindings().scope.sift_scope_plan_synopsis_find_key)(syn, key).cast()) }
}
pub(crate) fn pg_synopsis_may_have_key(syn: &mut CSiftScopePlanSynopsis, key: i64) -> Result<bool, SiftError> {
    let syn = core::ptr::from_mut(syn).cast();
    unsafe { pg_try(move || (crate::host::bindings().scope.sift_scope_plan_synopsis_may_have_key)(syn, key)) }
}
pub(crate) unsafe fn pg_scope_l2_find(
    meta: &SiftScopeMetaC,
    key: i64,
) -> Result<Option<sift_f2_wire::store_abi_types::ScopeKeyStats>, SiftError> {
    let mut scratch = SiftScopeL2RootC::new_zeroed();
    let (meta, scratch_p) = (ptr::from_ref(meta), ptr::from_mut(&mut scratch));
    unsafe {
        let found = pg_try(move || (crate::host::bindings().cube.sift_scope_l2_find)(meta, key, scratch_p))?;
        Ok(found.as_ref().map(|root| sift_f2_wire::store_abi_types::ScopeKeyStats {
            rows: root.row_count,
            members: root.member_count.into(),
            granules: root.l1_count.into(),
        }))
    }
}
pub(crate) fn pg_fresh_snap() -> Result<*mut sift_abi::HostSnap, SiftError> {
    unsafe { pg_try(move || (crate::host::bindings().scope.sift_f2s_fresh_snapshot)()) }
}
pub(crate) unsafe fn pg_unreg_snap(snap: *mut sift_abi::HostSnap) {
    if !snap.is_null() {
        let _ = unsafe { pg_try(move || super::op_dispatch::UnregisterSnapshot(snap)) };
    }
}
pub(crate) fn pg_errctx_push(buf: &mut [u8], rel: &sift_abi::HostRel) -> Result<(), SiftError> {
    // SAFETY: `buf` is a `SIFT_ERRCTX_BYTES`-byte stack buffer popped before leaving the frame.
    unsafe { (crate::host::bindings().crt.sift_errctx_push)(buf.as_mut_ptr().cast(), rel.oid()) };
    Ok(())
}
pub(crate) fn pg_errctx_pop(buf: &mut [u8]) {
    unsafe {
        (crate::host::bindings().crt.sift_errctx_pop)(buf.as_mut_ptr().cast());
    }
}
pub(crate) unsafe fn pg_pin_zones_for_phys(
    rel: &sift_abi::HostRel,
    pin: &mut CSiftF2PartPin,
    phys: Option<&[i16]>,
    col: c_int,
) -> Result<(c_int, *const SiftZone), SiftError> {
    let leaf = phys.map_or(col, |p| c_int::from(p[col as usize]));
    let zones = if leaf >= 0 { unsafe { pg_pin_zones(rel, pin, leaf)? } } else { ptr::null() };
    Ok((leaf, zones))
}
