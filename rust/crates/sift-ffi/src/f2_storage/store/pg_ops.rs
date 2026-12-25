//! Compact PG leaf-op helpers shared across `f2_storage::store` submodules.
//! Keeps every `CStorePgOp` call site a single line and eliminates duplicate wrappers.

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_f2_part::prune::SiftVariantExcSummary;
use sift_host::SiftError;

use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2d_storage_ffi::abi::CColPred;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartitionEntry,
};
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::r3_f2_gp_ffi::scan_ffi::types::CSiftF2Batch;

use super::types::{
    CSiftColDeltaGranMap, CSiftDynZone, CSiftF2GranuleBuf, CSiftScopeL2Root,
    CSiftScopePlanSynopsis, CSiftScopePlanSynopsisKey, CSiftStorePart, CStorePgOp, store_op,
};

pub(crate) fn pg_open_rel(oid: u32, mode: c_int) -> Result<*mut c_void, SiftError> {
    let mut op = CStorePgOp {
        n0: mode,
        u0: u64::from(oid),
        ..Default::default()
    };
    store_op(0, &mut op)?;
    Ok(op.p0)
}

pub(crate) fn pg_close_rel(rel: *mut c_void, mode: c_int) {
    if !rel.is_null() {
        let mut op = CStorePgOp {
            n0: mode,
            p0: rel,
            ..Default::default()
        };
        let _ = store_op(1, &mut op);
    }
}

pub(crate) fn pg_cache_op_ctx(kind: c_int, cx: *mut c_void) -> Result<CStorePgOp, SiftError> {
    let mut op = CStorePgOp {
        n0: kind,
        p0: cx,
        ..Default::default()
    };
    store_op(6, &mut op)?;
    Ok(op)
}

pub(crate) fn pg_snap_is_mvcc(snap: *mut c_void) -> Result<bool, SiftError> {
    let mut op = CStorePgOp {
        n0: 8,
        p0: snap,
        ..Default::default()
    };
    store_op(13, &mut op)?;
    Ok(op.b0)
}

pub(crate) fn pg_part_open_desc(
    rel: *mut c_void,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftPart, SiftError> {
    let mut op = CStorePgOp {
        n0: 0,
        p0: rel,
        p1: d.cast_mut().cast(),
        u0: u64::from(part_id),
        ..Default::default()
    };
    store_op(14, &mut op)?;
    Ok(op.p3.cast())
}

pub(crate) fn pg_pin_open(
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftF2PartPin, SiftError> {
    let mut op = CStorePgOp {
        n0: 4,
        p0: rel,
        p1: store.cast(),
        p2: d.cast_mut().cast(),
        u0: u64::from(part_id),
        ..Default::default()
    };
    store_op(14, &mut op)?;
    Ok(op.p3.cast())
}

pub(crate) fn pg_pin_release(pin: *mut CSiftF2PartPin) {
    if !pin.is_null() {
        let mut op = CStorePgOp {
            n0: 5,
            p0: pin.cast(),
            ..Default::default()
        };
        let _ = store_op(14, &mut op);
    }
}

pub(crate) fn pg_pin_open_and_attach(
    p: *mut CSiftStorePart,
    rel: *mut c_void,
    store: *mut CSiftF2Store,
    d: *const CSiftPartDesc,
    part_id: u32,
) -> Result<*mut CSiftF2PartPin, SiftError> {
    let pin = pg_pin_open(rel, store, d, part_id)?;
    let mut att = CStorePgOp {
        n0: 13,
        p0: pin.cast(),
        // SAFETY: `p` is valid writable `CSiftStorePart`.
        p1: unsafe { (&raw mut (*p).pin_slot).cast() },
        p2: unsafe { (&raw mut (*p).pin).cast() },
        ..Default::default()
    };
    store_op(30, &mut att)?;
    // SAFETY: `pin` is valid.
    unsafe { (*pin).ext_holds += 1 };
    Ok(pin)
}

pub(crate) fn pg_pin_ensure_read_page(pin: *mut CSiftF2PartPin) -> Result<(), SiftError> {
    // SAFETY: `pin` and `pin.part` are valid.
    if unsafe { (*(*pin).part).read_page.is_null() } {
        let mut rp = CStorePgOp {
            n0: 12,
            p0: unsafe { (*pin).part.cast() },
            p1: unsafe { (*pin).cx.cast() },
            ..Default::default()
        };
        store_op(31, &mut rp)?;
    }
    Ok(())
}

pub(crate) fn pg_pin_exc(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
) -> Result<(*const SiftVariantExcSummary, c_int), SiftError> {
    let mut op = CStorePgOp {
        n0: 6,
        p0: rel,
        p1: pin.cast(),
        ..Default::default()
    };
    store_op(14, &mut op)?;
    Ok((op.p3.cast(), op.n1))
}

pub(crate) fn pg_pin_zones(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    col: c_int,
) -> Result<*const SiftZone, SiftError> {
    let mut op = CStorePgOp {
        n0: 7,
        p0: rel,
        p1: pin.cast(),
        n1: col,
        ..Default::default()
    };
    store_op(14, &mut op)?;
    Ok(op.p3.cast())
}

pub(crate) fn pg_pin_tidx(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
) -> Result<*const u8, SiftError> {
    let mut op = CStorePgOp {
        n0: 12,
        p0: rel,
        p1: pin.cast(),
        ..Default::default()
    };
    store_op(30, &mut op)?;
    Ok(op.p2.cast())
}

pub(crate) fn pg_pin_dv_granule(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    g: u32,
) -> Result<*const c_void, SiftError> {
    let mut op = CStorePgOp {
        n0: 11,
        p0: rel,
        p1: pin.cast(),
        u0: u64::from(g),
        ..Default::default()
    };
    store_op(30, &mut op)?;
    Ok(op.p2.cast_const())
}

pub(crate) fn pg_gbuf_ensure_chunks(
    rel: *mut c_void,
    gb: *mut CSiftF2GranuleBuf,
    chunks: &[c_int],
) -> Result<u64, SiftError> {
    let mut op = CStorePgOp {
        n0: 2,
        p0: rel,
        p1: gb.cast(),
        p2: chunks.as_ptr().cast_mut().cast(),
        n1: chunks.len() as c_int,
        ..Default::default()
    };
    store_op(31, &mut op)?;
    Ok(op.u0)
}

pub(crate) fn pg_gbuf_tids(gb: *mut CSiftF2GranuleBuf) -> Result<*const u64, SiftError> {
    let mut op = CStorePgOp {
        n0: 3,
        p0: gb.cast(),
        ..Default::default()
    };
    store_op(31, &mut op)?;
    Ok(op.p2.cast())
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
    let mut op = CStorePgOp {
        n0: 6,
        p0: delta,
        p1: e.cast_mut().cast(),
        p2: pin.cast(),
        u0: u64::from(g),
        ..Default::default()
    };
    store_op(31, &mut op)?;
    Ok(op.p3.cast())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn pg_exc_blocks_pred(
    rel: *mut c_void,
    pin: *mut CSiftF2PartPin,
    cdef: *const c_void,
    pred: *const CColPred,
    exc: *const SiftVariantExcSummary,
    nexc: c_int,
    g: u32,
    leaf: c_int,
) -> Result<bool, SiftError> {
    let mut op = CStorePgOp {
        n0: 22,
        p0: rel,
        p1: pin.cast(),
        p2: unsafe { (*pin).part.cast() },
        p3: cdef.cast_mut(),
        p4: pred.cast_mut().cast(),
        p5: exc.cast_mut().cast(),
        n1: nexc,
        u0: u64::from(g),
        n2: leaf,
        ..Default::default()
    };
    store_op(32, &mut op)?;
    Ok(op.b0)
}

pub(crate) fn pg_part_dict_load(
    rel: *mut c_void,
    part: *const CSiftPart,
    col: c_int,
    kind: c_int,
) -> Result<*const c_void, SiftError> {
    let mut op = CStorePgOp {
        n0: 5,
        p0: rel,
        p1: part.cast_mut().cast(),
        n1: col,
        n2: kind,
        ..Default::default()
    };
    store_op(32, &mut op)?;
    Ok(op.p2.cast_const())
}

pub(crate) fn pg_dyn_subcol_zone(
    dp: *const c_void,
    subcol: i32,
    g: u32,
) -> Result<*const CSiftDynZone, SiftError> {
    let mut op = CStorePgOp {
        n0: 20,
        p0: dp.cast_mut(),
        n1: subcol,
        u0: u64::from(g),
        ..Default::default()
    };
    store_op(32, &mut op)?;
    Ok(op.p2.cast())
}

pub(crate) fn pg_decode_payloads(
    gview: *const c_void,
    phys: c_int,
    v: &mut CColView,
) -> Result<(), SiftError> {
    let mut op = CStorePgOp {
        n0: 29,
        p0: gview.cast_mut(),
        p1: (v as *mut CColView).cast(),
        n1: phys,
        ..Default::default()
    };
    store_op(32, &mut op)
}

pub(crate) fn pg_prefetch_op(
    kind: c_int,
    p: *mut c_void,
    u0: u64,
    u1: u64,
) -> Result<(bool, bool), SiftError> {
    let mut op = CStorePgOp {
        n0: 18,
        n1: kind,
        p0: p,
        u0,
        u1,
        ..Default::default()
    };
    store_op(31, &mut op)?;
    Ok((op.b0, op.b1))
}

pub(crate) fn pg_invoke_sink(
    sink: *mut c_void,
    arg: *mut c_void,
    b: *const CSiftF2Batch,
) -> Result<(), SiftError> {
    let mut op = CStorePgOp {
        n0: 23,
        p0: sink,
        p1: arg,
        p2: b.cast_mut().cast(),
        ..Default::default()
    };
    store_op(31, &mut op)
}

pub(crate) fn pg_list_ptrs<T>(list: *mut c_void) -> Result<Vec<*mut T>, SiftError> {
    let mut lc = CStorePgOp {
        n0: 30,
        p0: list,
        ..Default::default()
    };
    store_op(31, &mut lc)?;
    let n = lc.n1.max(0) as usize;
    let mut out = vec![ptr::null_mut::<T>(); n];
    if n > 0 {
        let mut ex = CStorePgOp {
            n0: 30,
            p0: list,
            p1: out.as_mut_ptr().cast(),
            n1: n as c_int,
            ..Default::default()
        };
        store_op(31, &mut ex)?;
    }
    Ok(out)
}

pub(crate) fn pg_synopsis_find_key(
    syn: &mut CSiftScopePlanSynopsis,
    key: i64,
) -> Result<*const CSiftScopePlanSynopsisKey, SiftError> {
    let mut op = CStorePgOp {
        n0: 14,
        p0: (syn as *mut CSiftScopePlanSynopsis).cast(),
        i0: key,
        ..Default::default()
    };
    store_op(22, &mut op)?;
    Ok(op.p2.cast())
}

pub(crate) fn pg_synopsis_may_have_key(
    syn: &mut CSiftScopePlanSynopsis,
    key: i64,
) -> Result<bool, SiftError> {
    let mut op = CStorePgOp {
        n0: 15,
        p0: (syn as *mut CSiftScopePlanSynopsis).cast(),
        i0: key,
        ..Default::default()
    };
    store_op(22, &mut op)?;
    Ok(op.b0)
}

pub(crate) fn pg_scope_l2_find(meta: *const c_void, key: i64) -> Result<Option<u64>, SiftError> {
    let mut scratch = MaybeUninit::<CSiftScopeL2Root>::zeroed();
    let mut op = CStorePgOp {
        n0: 12,
        p0: meta.cast_mut(),
        p1: scratch.as_mut_ptr().cast(),
        i0: key,
        ..Default::default()
    };
    store_op(22, &mut op)?;
    if op.p3.is_null() {
        Ok(None)
    } else {
        // SAFETY: `op.p3` points to a valid `CSiftScopeL2Root`.
        Ok(Some(unsafe {
            (*op.p3.cast::<CSiftScopeL2Root>()).row_count
        }))
    }
}

pub(crate) fn pg_fresh_snap() -> Result<*mut c_void, SiftError> {
    let mut op = CStorePgOp {
        n0: 8,
        ..Default::default()
    };
    store_op(22, &mut op)?;
    Ok(op.p0)
}

pub(crate) fn pg_unreg_snap(snap: *mut c_void) {
    if !snap.is_null() {
        let mut op = CStorePgOp {
            n0: 9,
            p0: snap,
            ..Default::default()
        };
        let _ = store_op(22, &mut op);
    }
}

pub(crate) fn pg_errctx_push(buf: &mut [u8], rel: *mut c_void) -> Result<(), SiftError> {
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    let (st, r) = unsafe { crate::r3_f2as_ffi::pg_req::f2_rel_fields(rel, false, &mut eb) };
    if st != sift_abi::SiftStatus::Ok {
        return Err(crate::guard::err_from_buf(st, &eb));
    }
    unsafe {
        crate::r3_core_ffi::errctx_extlock::sift_errctx_push(buf.as_mut_ptr().cast(), r.u32s[0]);
    }
    Ok(())
}

pub(crate) fn pg_errctx_pop(buf: &mut [u8]) {
    unsafe {
        crate::r3_core_ffi::errctx_extlock::sift_errctx_pop(buf.as_mut_ptr().cast());
    }
}

pub(crate) fn pg_pin_zones_for_phys(
    rel: *mut c_void,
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
