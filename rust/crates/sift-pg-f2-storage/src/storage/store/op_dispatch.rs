use super::types::{CPlanSnapshot, CSiftCell, CStoreAttrPackInfo, PG_FLOAT4OID, PG_FLOAT8OID, PG_NUMERICOID};
use super::types_scan::{CMemCtxCallback, CSiftF2ColMap};
use crate::f2::storage::abi::base::{CColDef, CColPred, CGranuleDesc};
use crate::f2::storage::abi::granule::CExcReader;
use crate::f2::storage::abi::structs::{
    CSiftF2PartPin, CSiftF2Store, CSiftPart, CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::compact::runner::pg_try::pg_try;
use crate::f2::storage::l0::ops::slab;
use crate::f2::storage::l0::zone_verdict::SiftZone;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::agg::{SAGG_C_BOOL, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_NONE, SAGG_C_TEXT};
use sift_abi::col::SIFT_COL_CMP_SHAPE;
use sift_abi::ffi::CSiftTidIndexEntry;
use sift_abi::format::{SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_NONE, SIFT_ZONE_PROMO};
use sift_abi::handles::FormDataPgAttribute;
use sift_f2_l0::rows::Rows;
use sift_f2_l0::rows::batch::Pick;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
pub(super) use sift_pg_base::pg::mcxt::{host_mcxt_delete as delete_context, host_mcxt_reset as reset_context};
use sift_pg_sys::pg::GetCurrentSubTransactionId;
use sift_pg_table::rows::new_rows;
/// Mirror of `SiftF2PinSlot` (`src/col/f2/part/ffi.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PinSlot {
    pub pin: *mut CSiftF2PartPin,
    pub slot: *mut *mut CSiftF2PartPin,
    pub node: sift_pg_sys::pg::dlist_node,
}
const _: () = assert!(size_of::<CSiftF2PinSlot>() == 32);
use sift_abi::pg::BOOLOID as PG_BOOLOID;
const PG_INT8OID: u32 = 20;
const PG_INT2OID: u32 = 21;
use sift_abi::pg::{INT4OID as PG_INT4OID, TEXTOID as PG_TEXTOID, VARCHAROID as PG_VARCHAROID};
const PG_DATEOID: u32 = 1082;
const PG_TIMESTAMPOID: u32 = 1114;
const PG_TIMESTAMPTZOID: u32 = 1184;
use crate::abi::SIFT_BUDGET_WORK_MEM;
pub(super) use crate::f2::consts::{SEC_PREAGG, SIFT_SMETA_OPEN_LAZY_TOPK};
use crate::f2::manifest::core_f2_dsm_rt::sift_standby_recycled_attach;
pub use crate::f2::storage::abi::sift_f2st_phase_visit;
use crate::f2::storage::abi::{sift_granule_open_part, sift_part_granule_dir};
use sift_abi::ffi::CItemPointerData;
pub use sift_pg_table::types::CSiftPendDelIndex;
unsafe extern "C" {
    pub(super) static sift_agg_exact_float: bool;
    pub(super) static sift_f2_scope_ops: sift_abi::handles::SiftScopeOps;
}
use crate::f2::storage::compact::runner::f2cv_op::sift_f2c_mem_cx_allocated;
pub(super) use crate::host::sift_col_plan_memo;
pub(super) use crate::pg::externs::UnregisterSnapshot;
#[inline]
pub(crate) unsafe fn cmap_direct_col(map: Option<&CSiftF2ColMap>, leaf: c_int) -> c_int {
    let Some(map) = map else {
        return leaf;
    };
    unsafe { if *map.mode.add(leaf as usize) == 0 { c_int::from(*map.phys_col.add(leaf as usize)) } else { -1 } }
}
#[inline]
pub(crate) fn pred_nleaves(defs: &[CColDef], p: &CColPred) -> c_int {
    if p.op == SIFT_COL_CMP_SHAPE as c_int { c_int::from(defs[p.col as usize].lanes) } else { 1 }
}
#[inline]
pub fn f64_order_i64(mut d: f64) -> i64 {
    if d.is_nan() {
        return i64::MAX;
    }
    if d == 0.0 {
        d = 0.0;
    }
    let s = d.to_bits() as i64;
    if s < 0 { s ^ i64::MAX } else { s }
}
#[inline]
pub fn zone_ordered_range(z: Option<&SiftZone>, lo: &mut i64, hi: &mut i64) -> bool {
    let Some(z) = z else {
        return false;
    };
    let flags = z.flags;
    if (flags & (SIFT_ZONE_NONE | SIFT_ZONE_PROMO)) != 0 {
        return false;
    }
    if (flags & SIFT_ZONE_FLOAT) != 0 {
        *lo = f64_order_i64(f64::from_bits(z.min_bits));
        *hi = if (flags & SIFT_ZONE_HAS_NAN) != 0 { i64::MAX } else { f64_order_i64(f64::from_bits(z.max_bits)) };
        return true;
    }
    *lo = z.min_bits as i64;
    *hi = z.max_bits as i64;
    true
}
#[inline]
pub(crate) unsafe fn pdel_has(mut px: Option<&CSiftPendDelIndex>, tid: u64) -> bool {
    unsafe {
        while let Some(p) = px {
            if let Some(lookup) = p.lookup {
                return lookup(p.arg, tid);
            }
            if !p.htab.is_null() {
                let mut slot = ((tid.wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 32) as u32 & p.mask;
                loop {
                    let v = *p.htab.add(slot as usize);
                    if v == 0 {
                        break;
                    }
                    if v == tid {
                        return true;
                    }
                    slot = (slot + 1) & p.mask;
                }
            }
            px = p.parent.cast::<CSiftPendDelIndex>().as_ref();
        }
        false
    }
}
#[inline]
pub fn pdel_may_hit(p: &CSiftPendDelIndex, i: &CSiftTidIndexEntry) -> bool {
    i.tid_max >= p.tid_min && i.tid_min <= p.tid_max && (i.blk_bloom & p.blk_bloom) != 0
}
#[inline]
pub(super) fn agg_class(typid: u32) -> c_int {
    let c = match typid {
        PG_INT2OID | PG_INT4OID | PG_DATEOID => SAGG_C_I32,
        PG_INT8OID | PG_TIMESTAMPOID | PG_TIMESTAMPTZOID | PG_NUMERICOID => SAGG_C_I64,
        PG_FLOAT4OID | PG_FLOAT8OID => SAGG_C_F64,
        PG_BOOLOID => SAGG_C_BOOL,
        PG_TEXTOID | PG_VARCHAROID => SAGG_C_TEXT,
        _ => SAGG_C_NONE,
    };
    c as c_int
}
unsafe extern "C" fn store_xact_end_cb_rs(event: c_int, _arg: *mut c_void) {
    if matches!(event, 0..=4) {
        super::sift_rs_store_xact_end();
    }
}
unsafe extern "C" fn store_subxact_end_cb_rs(event: c_int, my_subid: u32, parent_subid: u32, _arg: *mut c_void) {
    if event == 1 || event == 2 {
        super::sift_rs_store_subxact_end(event == 1, my_subid, parent_subid);
    }
}
pub(super) unsafe fn adopt_in_xact(cx: McxtRef<'_>) -> Result<(), SiftError> {
    let cx = cx.as_ptr();
    unsafe {
        pg_try(move || {
            let top = sift_pg_base::pg::externs::TopTransactionContext;
            (crate::host::bindings().crt.sift_cache_adopt_in)(cx, top);
        })
    }
}
pub(super) unsafe fn delete_cache(cx: McxtRef<'_>) -> Result<(), SiftError> {
    let cx = cx.as_ptr();
    unsafe { pg_try(move || (crate::host::bindings().crt.sift_cache_delete_context)(cx)) }
}
pub(super) unsafe fn adopt_cache(cx: McxtRef<'_>) -> Result<(), SiftError> {
    let cx = cx.as_ptr();
    unsafe { pg_try(move || (crate::host::bindings().crt.sift_cache_adopt)(cx)) }
}
pub(super) fn cache_room(bytes: usize) -> Result<bool, SiftError> {
    unsafe { pg_try(move || (crate::host::bindings().crt.sift_cache_room)(bytes)) }
}
pub(super) fn commit_cache() -> Result<bool, SiftError> {
    unsafe { pg_try(move || (crate::host::bindings().crt.sift_cache_commit)()) }
}
pub(super) unsafe fn resync_cache(cx: McxtRef<'_>) -> Result<(), SiftError> {
    let cx = cx.as_ptr();
    unsafe { pg_try(move || (crate::host::bindings().crt.sift_cache_resync_context)(cx)) }
}
pub(super) unsafe fn cache_bytes(cx: McxtRef<'_>) -> usize {
    unsafe { sift_f2c_mem_cx_allocated(cx.as_ptr().cast(), true) }
}
pub(super) fn attach_recycled() -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            sift_standby_recycled_attach();
        })
    }
}
pub(super) fn touch_xact() -> Result<u32, SiftError> {
    pg_try(move || {
        (crate::host::bindings().crt.sift_xact_touch)();
        GetCurrentSubTransactionId()
    })
}
pub(super) fn register_xact() -> Result<(), SiftError> {
    pg_try(move || {
        let _ = (crate::host::bindings().crt.sift_xact_callback)(Some(store_xact_end_cb_rs), ptr::null_mut());
        (crate::host::bindings().crt.sift_subxact_callback)(Some(store_subxact_end_cb_rs), ptr::null_mut());
    })
}
pub(super) fn register_cache() -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            super::types::sift_store_register();
        })
    }
}
pub(super) fn invalidate(oid: u32) -> Result<(), SiftError> {
    unsafe { pg_try(move || super::types::sift_store_invalidate(oid)) }
}
pub(super) unsafe fn register_reset(cx: McxtRef<'_>, cb: &mut CMemCtxCallback) -> Result<(), SiftError> {
    let (cx, cb) = (cx.as_ptr(), ptr::from_mut(cb));
    unsafe {
        pg_try(move || {
            crate::f2::storage::abi::mcxt_register_cb(&*cx, cb.cast());
        })
    }
}
pub(super) unsafe fn row_key(
    store: &CSiftF2Store,
    cells: &[CSiftCell],
    item: &CItemPointerData,
    key: &mut [u8],
) -> Result<(), SiftError> {
    let (spec, cells_ptr, key_ptr) = (ptr::from_ref(&store.spec), cells.as_ptr(), key.as_mut_ptr());
    let blk = (u64::from(item.bi_hi) << 16) | u64::from(item.bi_lo);
    let tid64 = (blk << 16) | u64::from(item.ip_posid);
    unsafe {
        pg_try(move || {
            let spec = &*spec.cast::<crate::abi::sift_types::CSiftPartSpec>();
            sift_pg_base::guard::write_slice(
                key_ptr.cast(),
                &crate::storage::l0::rowbuf::api::sift_row_key(
                    spec,
                    sift_pg_base::guard::opt_slice(cells_ptr.cast(), spec.ncols as usize),
                    tid64,
                ),
            );
        })
    }
}
pub(super) unsafe fn has_top_key(def: &CColDef) -> Result<bool, SiftError> {
    let def = ptr::from_ref(def);
    unsafe {
        pg_try(move || {
            let mut k = ptr::null();
            let mut kl: c_int = 0;
            crate::f2::storage::root::rel::rel::sift_f2_def_top_key(def.cast(), &mut k, &mut kl)
        })
    }
}
pub(super) fn stage_pending(rel: &sift_abi::HostRel) -> Result<bool, SiftError> {
    unsafe { pg_try(move || crate::f2::storage::l0::ops::stage_exports::sift_stage_has_pending(rel.as_ptr())) }
}
pub(super) fn flush_stage(rel: &sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe {
        pg_try(move || {
            crate::f2::storage::l0::ops::stage::api::sift_stage_flush(rel.as_ptr());
        })
    }
}
pub(super) fn cached_plan(rel: &sift_abi::HostRel, flushed: bool) -> Result<*mut c_void, SiftError> {
    unsafe {
        pg_try(move || {
            if flushed {
                crate::f2::storage::root::cache::sift_plan_cache_get(
                    rel.as_ptr(),
                    sift_pg_base::pg::externs::CurrentMemoryContext,
                )
            } else {
                crate::f2::storage::root::cache::sift_plan_cache_get_plan(rel)
                    .map_or(core::ptr::null(), core::ptr::from_ref)
            }
            .cast_mut()
            .cast()
        })
    }
}
pub(super) unsafe fn hydrate_plan(
    rel: &HostRel,
    plan: &CPlanSnapshot,
    cx: Option<McxtRef<'_>>,
) -> Result<*mut c_void, SiftError> {
    let (rel, plan, cx) = (rel.as_ptr(), ptr::from_ref(plan).cast_mut(), cx.map_or(ptr::null_mut(), |c| c.as_ptr()));
    unsafe {
        pg_try(move || {
            let mut view: *mut u8 = plan.cast();
            crate::f2::manifest::mf::rt_tail::sift_plan_ensure_hydrated(
                rel,
                (&raw mut view).cast(),
                context_or_current(cx),
            );
            view.cast()
        })
    }
}
pub(super) fn part_appends(rel: &sift_abi::HostRel, part_id: u64) -> Result<(u64, u64), SiftError> {
    unsafe {
        pg_try(move || {
            let loc = sift_pg_base::pg::RelFields::locator(rel);
            let appends: u64 = (crate::host::bindings().crt.sift_part_appends)(&loc, part_id as u32);
            let delta: u64 = if super::types::sift_store_recovery() {
                0
            } else {
                (crate::host::bindings().crt.sift_part_cd_appends)(&loc, part_id as u32)
            };
            (appends, delta)
        })
    }
}
pub(super) fn context_or_current(cx: *mut sift_abi::HostMemCtx) -> *mut sift_abi::HostMemCtx {
    if cx.is_null() { unsafe { sift_pg_base::pg::externs::CurrentMemoryContext } } else { cx }
}
pub(super) unsafe fn read_section(
    rel: &HostRel,
    part: &CSiftPart,
    section: c_int,
) -> Result<(*mut c_void, u64), SiftError> {
    let (rel, part) = (rel.as_ptr(), ptr::from_ref(part).cast_mut());
    unsafe {
        pg_try(move || {
            let mut len = 0u64;
            let data = crate::f2::storage::part::base::api::sift_part_read_section(rel, part, section as u16, &mut len);
            (data, len)
        })
    }
}
pub(super) unsafe fn granule_dir(rel: &HostRel, part: &CSiftPart) -> Result<*mut CGranuleDesc, SiftError> {
    let part = ptr::from_ref(part).cast_mut();
    unsafe { pg_try(move || sift_part_granule_dir(rel, part)) }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn open_reader(
    rel: &HostRel,
    part: &CSiftPart,
    want: &[bool],
    desc: &CGranuleDesc,
    rec: &mut [u8],
    reader: &mut CExcReader,
    granule: u64,
    col: u64,
) -> Result<(), SiftError> {
    let (part, want_ptr, desc_ptr, data_len, rec_ptr, reader_ptr) = (
        ptr::from_ref(part).cast_mut(),
        want.as_ptr(),
        ptr::from_ref(desc),
        desc.data_len,
        rec.as_mut_ptr(),
        ptr::from_mut(reader),
    );
    unsafe {
        pg_try(move || {
            crate::host::sift_part_read_granule_into(
                rel.as_ptr().cast(),
                part.cast(),
                granule as u32,
                want_ptr,
                desc_ptr.cast(),
                rec_ptr.cast(),
            );
            let v = sift_granule_open_part(rel, part, rec_ptr.cast(), data_len, desc_ptr);
            sift_pg_col::gran::tramps::gran_result(None, || {
                crate::storage::granule::core::ext::sift_rs_exc_reader_open(&v, col as c_int, &mut *reader_ptr.cast())
            });
        })
    }
}
pub(super) unsafe fn build_map(
    store: &CSiftF2Store,
    rel: &HostRel,
    part: &CSiftPart,
    cx: Option<McxtRef<'_>>,
) -> Result<*mut c_void, SiftError> {
    let (store_p, rel_p, part_p, cx_p) = (
        ptr::from_ref(store).cast_mut(),
        rel.as_ptr(),
        ptr::from_ref(part).cast_mut(),
        cx.map_or(ptr::null_mut(), |c| c.as_ptr()),
    );
    unsafe {
        pg_try(move || {
            let st = &*store_p;
            let ops = &*st.host;
            match ops.build_col_map {
                Some(f) => f(store_p.cast(), rel_p.cast(), part_p.cast(), context_or_current(cx_p).cast()).cast(),
                None => ptr::null_mut(),
            }
        })
    }
}
/// The rows of a slab with the columns of `want`, or `None` when they take more memory than the statement may use.
pub(super) unsafe fn slab_rows_within_budget(
    rel: &HostRel,
    spec: &sift_pg_base::abi::CSiftPartSpec,
    want: &[bool],
    part_id: u64,
    head: u32,
) -> Result<Option<Rows>, SiftError> {
    let mut rows = new_rows(spec)?;
    // SAFETY: the relation is open, and the snapshot is that of the statement.
    unsafe {
        let (snap, budget) = pg_try(|| {
            let budget = (crate::host::bindings().crt.sift_mem_budget_bytes)(SIFT_BUDGET_WORK_MEM, 1, 1) as usize;
            (super::types::sift_store_snapshot(), budget)
        })?;
        slab::read_slab(
            rel,
            part_id,
            head,
            spec,
            snap.as_ref(),
            &Pick { tid: None, cols: Some(want) },
            Some(&mut rows),
        )?;
        Ok((rows.mem_bytes() <= budget).then_some(rows))
    }
}
pub(super) unsafe fn close_reader(reader: &mut CExcReader) -> Result<(), SiftError> {
    let reader = ptr::from_mut(reader);
    unsafe {
        pg_try(move || {
            crate::f2::storage::granule::core::sift_exc_reader_close(&mut *reader.cast());
        })
    }
}
pub(super) fn indexes(rel: &sift_abi::HostRel) -> Result<(*mut c_void, c_int), SiftError> {
    unsafe {
        pg_try(move || {
            let mut count: c_int = 0;
            let oids: *mut c_void = super::types::sift_store_indexes(rel.as_ptr(), &mut count).cast();
            (oids, count)
        })
    }
}
pub(super) fn build(rel: &sift_abi::HostRel) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || super::types::sift_store_build(rel.as_ptr()).cast()) }
}
pub(super) unsafe fn pack(
    cx: Option<McxtRef<'_>>,
    cell: &mut CSiftCell,
    kind: c_int,
    scale: u8,
    len: i16,
    value: u64,
    spill: bool,
) -> Result<(), SiftError> {
    let (cx, cell) = (cx.map_or(ptr::null_mut(), |c| c.as_ptr()), ptr::from_mut(cell));
    unsafe { pg_try(move || super::types::sift_store_pack(kind, scale, len, value, cx, spill, cell.cast())) }
}
pub(super) unsafe fn pack_info(
    rel: Option<&HostRel>,
    attr: Option<&FormDataPgAttribute>,
    pos: c_int,
    info: &mut CStoreAttrPackInfo,
) -> Result<(), SiftError> {
    let (rel, attr, info) = (
        rel.map_or(ptr::null_mut(), |r| r.as_ptr()),
        attr.map_or(ptr::null_mut(), |a| ptr::from_ref(a).cast_mut()),
        ptr::from_mut(info),
    );
    unsafe { pg_try(move || super::types::sift_store_attr_pack(rel, attr, pos, info.cast())) }
}
pub(super) unsafe fn shred(
    store: &CSiftF2Store,
    cx: Option<McxtRef<'_>>,
    values: &[u64],
    nulls: &[bool],
    cells: &mut [CSiftCell],
    elem: Option<&mut [*mut CSiftCell]>,
) -> Result<(), SiftError> {
    let (store, cx, values, nulls, cells, elem) = (
        ptr::from_ref(store).cast_mut(),
        cx.map_or(ptr::null_mut(), |c| c.as_ptr()),
        values.as_ptr().cast_mut(),
        nulls.as_ptr().cast_mut(),
        cells.as_mut_ptr(),
        elem.map_or(ptr::null_mut(), |e| e.as_mut_ptr().cast()),
    );
    unsafe { pg_try(move || super::types::sift_store_shred(store.cast(), cx, values, nulls, cells.cast(), elem)) }
}
pub(super) fn schema(rel: &sift_abi::HostRel) -> Result<*mut c_void, SiftError> {
    unsafe { pg_try(move || super::types::sift_store_schema(rel.as_ptr()).cast()) }
}
pub(super) unsafe fn att_bloom(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    tail: &CSiftPartTailView,
    desc: &CSiftPartDesc,
    version: u64,
    bloom: u64,
) -> Result<u64, SiftError> {
    let (rel, entry, tail, desc) = (
        rel.as_ptr(),
        ptr::from_ref(entry).cast_mut().cast(),
        ptr::from_ref(tail).cast_mut().cast(),
        ptr::from_ref(desc).cast_mut().cast(),
    );
    unsafe { pg_try(move || super::types::sift_store_att_bloom(rel, entry, tail, desc, version, bloom)) }
}
