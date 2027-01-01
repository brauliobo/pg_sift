use crate::f2::storage::abi::base::{CColDef, CColPred};
use crate::f2::storage::abi::structs::{
    CColView, CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::l0::zone_verdict::SiftZone;
use crate::host::{SiftScopeL2RootC, SiftScopeMetaC};
pub(crate) use crate::storage::store::types::sift_store_mvcc;
use crate::storage::store::types::{CSiftColDeltaGranMap, CSiftF2GranuleBuf, CSiftScopePlanSynopsis, CSiftStorePart};
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_part::prune::SiftVariantExcSummary;
use sift_host::SiftError;
use sift_pg_base::pg::OnRelation;
use sift_pg_base::pg::RelFields;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn pg_part_open_desc<'a>(
    rel: &'a sift_abi::HostRel,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<PgRef<'a, CSiftPart>, SiftError> {
    let d = ptr::from_ref(d).cast();
    unsafe {
        pg_try(move || PgRef::from_raw(crate::storage::part::base::api::sift_part_open_desc(rel.as_ptr(), d, part_id)))?
            .ok_or_else(|| SiftError::invariant("missing open part"))
    }
}
pub(crate) unsafe fn pg_pin_open<'a>(
    rel: &'a HostRel,
    store: &CSiftF2Store,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<PgRef<'a, CSiftF2PartPin>, SiftError> {
    unsafe {
        let pin = crate::storage::l0::gbuf::sift_r3_pin_open(rel, store, &*ptr::from_ref(d).cast(), part_id, false)?;
        Ok(PgRef::from_non_null(pin.cast()))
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
pub(crate) unsafe fn pg_pin_open_and_attach<'a>(
    p: &mut CSiftStorePart,
    rel: &'a sift_abi::HostRel,
    store: &CSiftF2Store,
    d: &CSiftPartDesc,
    part_id: u32,
) -> Result<PgRef<'a, CSiftF2PartPin>, SiftError> {
    unsafe {
        let pin = pg_pin_open(rel, store, d, part_id)?;
        p.pin = pin.as_ptr().cast();
        let slot = &mut *(&raw mut p.pin_slot).cast::<crate::storage::root::stor::gbuf::CGbufPinSlot>();
        slot.slot = ptr::from_mut(&mut p.pin).cast();
        crate::storage::root::stor::gbuf::pin_slot_attach(&*pin.as_ptr().cast(), slot);
        (*pin.as_ptr()).ext_holds += 1;
        Ok(pin)
    }
}
pub(crate) unsafe fn pg_pin_ensure_read_page(pin: &mut CSiftF2PartPin) -> Result<(), SiftError> {
    unsafe {
        let part = &mut *pin.part_ptr();
        if part.read_page.is_null() {
            let rp =
                sift_pg_base::pg::mem::alloc_typed_in::<sift_pg_col::host::types::CSiftPartReadPage>(pin.cx, 1, true)?;
            part.read_page = rp.cast();
            part.read_page_mask = 0;
        }
    }
    Ok(())
}
pub(crate) unsafe fn pg_pin_exc<'a>(
    rel: &HostRel,
    pin: &'a mut CSiftF2PartPin,
) -> Result<&'a [SiftVariantExcSummary], SiftError> {
    unsafe {
        let entries = crate::storage::part::pin_scan::sift_rs_f2_pin_exc(rel, pin).on_relation(rel)?;
        Ok(crate::guard::opt_slice(entries.as_ptr().cast(), entries.len()))
    }
}
pub(crate) unsafe fn pg_pin_zones<'a>(
    rel: &HostRel,
    pin: &'a mut CSiftF2PartPin,
    col: c_int,
) -> Result<&'a [SiftZone], SiftError> {
    unsafe {
        let zones =
            crate::storage::part::pin_scan::sift_rs_f2_pin_zones(rel, pin, col).on_relation(rel)?.unwrap_or_default();
        Ok(crate::guard::opt_slice(zones.as_ptr().cast(), zones.len()))
    }
}
pub(crate) unsafe fn pg_pin_tidx<'a>(
    rel: &'a HostRel,
    pin: &'a CSiftF2PartPin,
) -> Result<&'a [sift_abi::ffi::CSiftTidIndexEntry], SiftError> {
    unsafe {
        crate::storage::l0::gbuf::gbuf::sift_r3_pin_tidx(sift_pg_table::host::PinnedRead { rel, pin }).on_relation(rel)
    }
}
pub(crate) unsafe fn pg_pin_dv_granule<'a>(
    rel: &HostRel,
    pin: &'a mut CSiftF2PartPin,
    g: u32,
) -> Result<Option<&'a crate::storage::l0::delvec::CDvGran>, SiftError> {
    let pin = ptr::from_mut(pin).cast();
    unsafe { pg_try(move || crate::storage::l0::gbuf::dv::sift_f2_pin_dv_granule(rel.as_ptr(), pin, g).as_ref()) }
}
pub(crate) unsafe fn pg_gbuf_ensure_chunks(
    rel: &sift_abi::HostRel,
    gb: &mut CSiftF2GranuleBuf,
    chunks: &[c_int],
) -> Result<u64, SiftError> {
    crate::storage::l0::gbuf::slice::ensure_chunks(rel, gb, chunks)
}
pub(crate) use crate::storage::l0::gbuf::gbuf::sift_r3_gbuf_tids as pg_gbuf_tids;
pub(crate) unsafe fn pg_col_delta_granule<'a>(
    delta: Option<&'a sift_abi::handles::SiftColDeltaScan>,
    e: &CSiftPartitionEntry,
    pin: &mut CSiftF2PartPin,
    g: u32,
) -> Result<Option<&'a CSiftColDeltaGranMap>, SiftError> {
    let Some(delta) = delta else {
        return Ok(None);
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
        Ok(gm.cast::<CSiftColDeltaGranMap>().as_ref())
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
pub(crate) unsafe fn pg_part_dict_load<'a>(
    rel: &sift_abi::HostRel,
    part: &'a CSiftPart,
    col: c_int,
    kind: c_int,
) -> Result<Option<&'a super::types::CSiftPartDict>, SiftError> {
    let part = ptr::from_ref(part).cast_mut();
    // SAFETY: `rel` is open and caller supplies a live `part`.
    unsafe {
        pg_try(move || {
            crate::f2::storage::build::scan::op_dispatch::sift_part_dict_load(rel, part, col, kind)
                .cast::<super::types::CSiftPartDict>()
                .as_ref()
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
pub unsafe fn pg_list_ptrs<'a, T>(list: Option<&'a sift_abi::PgList>) -> Vec<Option<PgRef<'a, T>>> {
    let list = list.map_or(ptr::null_mut(), |l| ptr::from_ref(l).cast_mut());
    unsafe { sift_pg_base::pg::list_iter::<T>(list).map(|p| PgRef::from_raw(p)).collect() }
}
pub(crate) fn pg_synopsis_find_key(
    syn: &mut CSiftScopePlanSynopsis,
    key: i64,
) -> Result<Option<&sift_f2_wire::synopses::spsy::SiftScopePlanSynopsisKey>, SiftError> {
    let syn = core::ptr::from_mut(syn).cast();
    unsafe {
        pg_try(move || {
            (crate::host::bindings().scope.sift_scope_plan_synopsis_find_key)(syn, key)
                .cast::<sift_f2_wire::synopses::spsy::SiftScopePlanSynopsisKey>()
                .as_ref()
        })
    }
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
pub(crate) struct FreshSnapshot(PgRef<'static, sift_abi::HostSnap>);
impl FreshSnapshot {
    pub(super) fn get(&self) -> &sift_abi::HostSnap {
        unsafe { &*self.0.as_ptr() }
    }
}
impl Drop for FreshSnapshot {
    fn drop(&mut self) {
        let snap = self.0;
        let _ = unsafe { pg_try(move || super::op_dispatch::UnregisterSnapshot(snap.as_ptr())) };
    }
}
pub(crate) fn pg_fresh_snap() -> Result<Option<FreshSnapshot>, SiftError> {
    unsafe {
        pg_try(move || PgRef::from_raw((crate::host::bindings().scope.sift_f2s_fresh_snapshot)()))
            .map(|p| p.map(FreshSnapshot))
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
pub(crate) unsafe fn pg_pin_zones_for_phys<'a>(
    rel: &sift_abi::HostRel,
    pin: &'a mut CSiftF2PartPin,
    phys: Option<&[i16]>,
    col: c_int,
) -> Result<(c_int, &'a [SiftZone]), SiftError> {
    let leaf = phys.map_or(col, |p| c_int::from(p[col as usize]));
    let zones = if leaf >= 0 { unsafe { pg_pin_zones(rel, pin, leaf)? } } else { &[] };
    Ok((leaf, zones))
}
