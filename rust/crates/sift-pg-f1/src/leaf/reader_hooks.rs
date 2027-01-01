use crate::abi::ws::{SIFT_SRC_MAX_BOUNDS, SiftCRunC, SiftColUnitC, SiftColWTestC, SiftSrcBoundC, SiftSrcDictC};
use crate::core::ctest::{SiftCTestC, SiftColPredC};
use crate::core::src_zone::{SiftSrcPruneC, SiftSrcZoneTestsC};
use crate::leaf::pg;
use crate::table::col::api::SiftColDef;
use crate::table::col::dict::SiftColValueC;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgTupleDesc, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
/// The C function that fills a deferred dictionary.
type DictFull = unsafe extern "C" fn(gctx: *const c_void, self_ptr: *mut SiftSrcDictC);
const B3_COLS_STR: u8 = 4;
const B3_COLT_BYTEA: u8 = 9;
const B3_COLT_UUID: u8 = 13;
const B3_COLT_MONEY: u8 = 15;
const B3_COLT_VARLENA: u8 = 19;
const B3_COLT_MACADDR: u8 = 20;
const B3_COLT_MACADDR8: u8 = 21;
const B3_COLT_TIMETZ: u8 = 22;
const B3_COLD_SHAPE: u16 = 0x0004;
use crate::table::col::runs::sift_crun_head_counts;
#[inline]
pub(crate) fn rel_tuples(rel: &HostRel) -> f64 {
    unsafe { sift_pg_base::sys::pg_pg_class_tuples(sift_pg_base::sys::pg_relation_class(rel.as_ptr().cast())) as f64 }
}
#[inline]
pub(crate) fn dict_full_cb() -> DictFull {
    unsafe {
        let p = pg::a_dict_full_cb() as usize;
        *(ptr::from_ref(&p).cast::<DictFull>())
    }
}
/// The stored form of the numeric that the text `txt` writes, into `out`.
pub(crate) unsafe fn text_numeric_try(txt: &core::ffi::CStr, out: &mut [u8]) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::numeric_input(txt.as_ptr(), out.as_mut_ptr().cast()) }?;
    Ok(c as u32)
}
pub(crate) unsafe fn ctest_make_try(
    def: &SiftColDef,
    dict: Option<sift_pg_base::pg::borrow::PgRef<'_, crate::table::col::dict::SiftCDictC>>,
    p: &SiftColPredC,
    t: &mut SiftCTestC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_pg_base::pg::pg_try_eb(err, || {
            crate::core::ctest::sift_ctest_make(
                ptr::from_ref(def).cast(),
                dict.map_or(ptr::null_mut(), |d| d.as_ptr().cast()),
                ptr::from_ref(p).cast(),
                ptr::from_mut(t).cast(),
            )
        })
    }
}
/// The alternatives of a shape test: each is a list of predicates that all have to hold.
///
/// # Safety
/// `test` is made by the shape operator and its predicates live for `'t`.
pub(crate) unsafe fn shape_alternatives<'t>(test: &'t SiftColWTestC) -> Result<Vec<&'t [SiftColPredC]>, SiftError> {
    let (mut lists, mut lens) = ([ptr::null::<SiftColPredC>(); 2], [0; 2]);
    // SAFETY: both arrays have room for the two alternatives that a test has at most.
    unsafe {
        let count = pg::colw_alts(ptr::from_ref(test).cast(), lists.as_mut_ptr().cast(), lens.as_mut_ptr().cast())?;
        let alternatives = lists.iter().zip(lens).take(count as usize);
        Ok(alternatives.map(|(&list, len): (_, c_int)| opt_slice(list, len.max(0) as usize)).collect())
    }
}
pub(crate) fn num_class_try(d: usize) -> Result<c_int, sift_host::SiftError> {
    let c = unsafe { pg::datum_get_numeric(d as u64) }?;
    Ok(c as i64 as c_int)
}
pub(crate) fn numeric_wide_key_try(
    scale: c_int,
    d: usize,
    round: c_int,
) -> Result<(c_int, i64, i64), sift_host::SiftError> {
    let (mut hi, mut lo) = (0i64, 0i64);
    let c = unsafe {
        pg::col_numeric_wide_key(
            i64::from(scale),
            d as u64,
            i64::from(round),
            (&raw mut hi).cast(),
            (&raw mut lo).cast(),
        )
    }?;
    Ok((c as i64 as c_int, hi, lo))
}
pub(crate) unsafe fn datum_values_try(
    def: &SiftColDef,
    d: usize,
    lanes: &mut [SiftColValueC],
) -> Result<(), sift_host::SiftError> {
    assert!(lanes.len() >= usize::from(def.lanes));
    unsafe { pg::col_datum_values(ptr::from_ref(def).cast(), d as u64, lanes.as_mut_ptr().cast()) }
}
pub(crate) unsafe fn interval_lanes_try(d: usize) -> Result<[i64; 3], sift_host::SiftError> {
    let mut lanes = [0i64; 3];
    let [l0, l1, l2] = lanes.each_mut().map(ptr::from_mut);
    unsafe { pg::col_interval_lanes(d as u64, l0.cast(), l1.cast(), l2.cast()) };
    Ok(lanes)
}
/// The address, length and display scale of the image of a numeric datum.
pub(crate) unsafe fn numeric_image_try(d: usize) -> Result<(usize, u32, i32), sift_host::SiftError> {
    let (mut len, mut dscale) = (0u32, 0i32);
    let image = unsafe { pg::col_numeric_image(d as u64, (&raw mut len).cast(), (&raw mut dscale).cast()) }?;
    Ok((image as usize, len, dscale))
}
pub(crate) unsafe fn shape_test_try(
    def: &SiftColDef,
    typid: u32,
    op: c_int,
    d: usize,
    mcxt: &HostMemCtx,
    t: &mut SiftColWTestC,
) -> Result<(), SiftError> {
    let def = ptr::from_ref(def).cast();
    pg::run(|err| unsafe {
        let (typid, op, t) = (u64::from(typid), i64::from(op), ptr::from_mut(t).cast());
        pg::raw::col_shape_test(def, typid, op, d as u64, mcxt.as_ptr(), t, err)
    })
}
pub(crate) unsafe fn shape_apply_try(
    unit: &SiftColUnitC,
    t: &SiftColWTestC,
    sel: &mut crate::abi::ws::SiftColSelC,
) -> Result<bool, sift_host::SiftError> {
    let (unit, t, sel) = (ptr::from_ref(unit).cast(), ptr::from_ref(t).cast(), ptr::from_mut(sel).cast());
    Ok(unsafe { pg::col_shape_apply(unit, t, sel) }? != 0)
}
#[inline]
pub(crate) fn def_is_wide(def: &SiftColDef) -> bool {
    def.lanes > 1
}
#[inline]
pub(crate) fn def_is_image(def: &SiftColDef) -> bool {
    let d = def;
    d.col_type == B3_COLT_VARLENA
        || d.col_type == B3_COLT_MACADDR
        || d.col_type == B3_COLT_MACADDR8
        || d.col_type == B3_COLT_TIMETZ
        || (d.store == B3_COLS_STR && (d.col_type == B3_COLT_UUID || d.col_type == B3_COLT_BYTEA))
}
#[inline]
pub(crate) fn def_arrlen_head(d: &SiftColDef) -> bool {
    d.col_type == B3_COLT_VARLENA && d.lanes == 3 && (d.flags & B3_COLD_SHAPE) == 0
}
#[inline]
pub(crate) fn def_arrlen_lane(def: &SiftColDef) -> bool {
    let d = def;
    d.col_type == B3_COLT_VARLENA && d.lane > 0 && (d.flags & B3_COLD_SHAPE) == 0
}
#[inline]
pub(crate) fn def_value_lanes(d: &SiftColDef) -> c_int {
    if def_arrlen_head(d) || d.shape() != 0 || d.lanes < 2 { 1 } else { c_int::from(d.lanes) }
}
#[inline]
pub(crate) fn def_lane_tested(def: &SiftColDef) -> bool {
    let d = def;
    d.lane == 0 && (d.lanes > 0 || d.col_type == B3_COLT_MONEY || (def_is_image(def) && d.col_type != B3_COLT_TIMETZ))
}
#[inline]
pub(crate) fn crun_head_info(rr: &SiftCRunC, nlo: &mut u32, nhi: &mut u32) -> bool {
    if rr.heads == 0 {
        return false;
    }
    sift_crun_head_counts(rr.heads, rr.n, nlo, nhi);
    true
}
#[inline]
pub(crate) unsafe fn tupdesc_attname(desc: &PgTupleDesc, attno: c_int) -> &[u8] {
    unsafe { pg::reader_attname(desc, attno).to_bytes() }
}
pub(crate) unsafe fn def_typid_try(
    desc: &sift_abi::PgTupleDesc,
    def: &SiftColDef,
) -> Result<u32, sift_host::SiftError> {
    let c = unsafe { pg::col_def_typid(desc, ptr::from_ref(def).cast()) };
    Ok(c as u32)
}
/// The table, attributes, columns and tuple descriptor of an index.
pub(crate) unsafe fn index_meta_copy_try(
    index: &HostRel,
) -> Result<(u32, c_int, &[SiftColDef], &PgTupleDesc), SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            let m = *sift_pg_col::am::index_api::sift_col_index_defs(index.as_ptr());
            let cols = opt_slice(m.cols.cast_const().cast(), m.ncols.max(0) as usize);
            let desc = sift_pg_base::sys::pg_relation_desc(index.as_ptr().cast()).cast_const();
            (m.heapoid, m.natts, cols, &*desc.cast())
        })
    }
}
pub(crate) unsafe fn col_att_expr_try(
    index: &HostRel,
    attno: c_int,
) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>, sift_host::SiftError> {
    Ok(unsafe {
        sift_pg_base::pg::borrow::PgRef::from_raw(sift_pg_base::pg::pg_try_call(|| {
            sift_pg_col::am::index_api::sift_col_att_expr(index, attno as i32)
        })?)
    })
}
#[inline]
pub(crate) fn inval_counter() -> u64 {
    unsafe { pg::a_inval_counter() }
}
pub(crate) unsafe fn col_scan_note_try(
    index: &HostRel,
    cs: &mut crate::abi::src::SiftColSourceC,
) -> Result<(), SiftError> {
    let settings = unsafe { pg::maintenance_settings(index.as_ptr().cast(), 0, 0) };
    if settings.8 && settings.9 {
        pg::run(|err| unsafe { pg::raw::scans_note(index.as_ptr().cast(), core::ptr::from_mut(cs).cast(), err) })?;
    }
    Ok(())
}
pub(crate) fn col_maint_tick_try(indexoid: u32, dirty_rows: i64) -> Result<(), sift_host::SiftError> {
    unsafe { pg::col_maint_tick(u64::from(indexoid), dirty_rows) }
}
pub(crate) unsafe fn srczone_preds_try(
    zones: &mut SiftSrcZoneTestsC,
    mcxt: &HostMemCtx,
    prune: &[SiftSrcPruneC],
    preds: &mut [SiftColPredC],
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::core::src_zone::sift_srczone_preds(
                ptr::from_mut(zones).cast(),
                mcxt.as_ptr(),
                ptr::null(),
                ptr::null(),
                prune.as_ptr().cast(),
                prune.len() as c_int,
                preds.as_mut_ptr().cast(),
            )
        })
    }
}
pub(crate) unsafe fn srcfold_bounds_try(
    quals: &sift_abi::PgList,
    bound: &mut [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS],
) -> Result<c_int, sift_host::SiftError> {
    let quals = ptr::from_ref(quals).cast();
    let c = unsafe { pg::srcfold_range(false, quals, 0, 0, bound.as_mut_ptr().cast()) }?;
    Ok(c as i64 as c_int)
}
pub(crate) unsafe fn srcfold_range_try(
    quals: &sift_abi::PgList,
    set: c_int,
    idx: c_int,
    bound: &mut [SiftSrcBoundC; SIFT_SRC_MAX_BOUNDS],
) -> Result<c_int, sift_host::SiftError> {
    let quals = ptr::from_ref(quals).cast();
    let c = unsafe { pg::srcfold_range(true, quals, i64::from(set), i64::from(idx), bound.as_mut_ptr().cast()) }?;
    Ok(c as i64 as c_int)
}
