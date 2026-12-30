use crate::common::host_out;
use crate::core::batch::sift_cbatch_reset;
use crate::core::batch_copy::sift_cbatch_row;
use crate::dml::c_prims::ptr_at;
use crate::dml::core::wbuf_page_rs;
use crate::dml::leaf::CSiftTblSeg;
use crate::guard::call_host;
use crate::host::{
    sift_rs_r3_check_step, sift_rs_r3_extension_lock, sift_rs_r3_meta_resolve_major,
};
use crate::keycols::sift_rs_col_key_attr;
use crate::pg::mcxt::mcxt_current;
use crate::reader::meta::{sift_rs_src_def_leaf, sift_src_leaf_stats};
use crate::reader::unit::{
    sift_rs_f1_unit_head, sift_rs_f1_unit_hist, sift_rs_f1_unit_rollup, sift_rs_f1_unit_rows,
};
use crate::root::cluster::sift_rs_col_zone_point;
use crate::scan::read::ops::{
    sift_rs_col_lane_n, sift_rs_col_leaf_windowed, sift_rs_col_read, sift_rs_col_read_rows,
    sift_rs_col_row_tids, sift_rs_col_tids, sift_rs_col_unit_dict_match,
    sift_rs_col_unit_filter_inline_text, sift_rs_col_unit_index, sift_rs_col_unit_index_find,
};
use crate::scan::source::ops::{
    SiftRsColBeginZonesArgs, sift_col_drop_batches, sift_rs_col_add_batches,
    sift_rs_col_begin_zones, sift_rs_col_close, sift_rs_col_next, sift_rs_col_open_table,
    sift_rs_col_sel_all,
};
use crate::seg::core::{cseg_close_impl, cseg_live_impl, cseg_open_impl};
use crate::seg::core_exports::{sift_rs_cseg_page_rows, sift_rs_cseg_unit_keys};
use crate::seg::maint_exports::{sift_rs_cseg_bulkdelete, sift_rs_cseg_decode_unit};
use crate::seg::maint_verify::sift_rs_cseg_verify;
use crate::seg::pagg::{cseg_cube_impl, sift_rs_cseg_preagg_bytes};
use crate::seg::vers_live::{sift_rs_cseg_ver_range, sift_rs_cseg_ver_sum, sift_rs_cseg_ver_unit};
use crate::seg::zone_prune::{cseg_kinds_exact_impl, sift_rs_cseg_leaf_stats};
use crate::seg_write::begin::sift_rs_colw_begin;
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::{sift_rs_colw_add, sift_rs_colw_set_preagg};
use crate::store::types::CSiftSegEntry;
use crate::store_run::sel::{
    sift_rs_srcsel_fill, sift_rs_srcsel_filter_types, sift_rs_srcsel_leaf_buf, sift_rs_srcsel_live,
    sift_rs_srcsel_ords, sift_rs_srcsel_read, sift_rs_srcsel_read_lane, sift_rs_srcsel_unit,
    sift_rs_srcsel_vet, sift_rs_srcsel_vet_needed, sift_srcsel_init,
};
use crate::table::common::pg_alloc_in;
use crate::track::track::sift_rs_col_track_rechain;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;

macro_rules! stor_fns {
    ($($vis:vis $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty => $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            $vis fn $name($($arg: $ty),*) -> Result<$ret, SiftError> {
                // SAFETY: caller upholds FFI handle and pointer validity for the delegated F1 op.
                unsafe { $body }
            }
        )*
    };
}

stor_fns! {
    pub direct_stor_op(rel: *mut sift_abi::HostRel) -> u16 => host_out(0, |out, err| sift_rs_r3_meta_resolve_major(rel, out, err));
    pub reset_segment(relation: *mut sift_abi::HostRel, segment: *mut CSiftTblSeg) -> () => { (*segment).npages = 0; wbuf_page_rs(relation.cast(), segment, 0).map(|_| {}) };
    pub check_step(check: *mut c_void, callback: *mut c_void, context: *mut sift_abi::HostMemCtx, step: u64) -> u64 => {
        let step_fn: unsafe extern "C" fn(*mut c_void) = *(&raw const callback).cast();
        host_out(false, |out, err| sift_rs_r3_check_step(check.cast(), step, step_fn, context.cast(), out, err)).map(u64::from)
    };
    pub extension_lock(relation: *mut sift_abi::HostRel) -> () => call_host(|eb| sift_rs_r3_extension_lock(relation.cast(), eb));
    pub colw_begin(format: i64, wt: *mut c_void, schema: *mut sift_abi::handles::SiftColSchema, pol: *mut c_void, parent: *mut sift_abi::HostMemCtx, seg_gen: u64, budget: u64) -> u64 => {
        let mut out = ptr::null_mut();
        sift_rs_colw_begin(wt, seg_gen, schema.cast(), pol.cast(), format as c_int, parent, budget as usize, &mut out)?;
        Ok(out as usize as u64)
    };
    pub colw_add(w: *mut c_void, b: *mut c_void) -> () => sift_rs_colw_add(w.cast(), b.cast());
    pub colw_finish(w: *mut c_void, entry: *mut c_void) -> () => sift_rs_colw_finish(w.cast(), entry.cast());
    pub colw_set_preagg(w: *mut c_void, spec: *mut sift_abi::handles::SiftAggSpec) -> () => sift_rs_colw_set_preagg(w.cast(), spec.cast());
    pub cseg_open(relation: *mut sift_abi::HostRel, entry: *const c_void, context: *mut sift_abi::HostMemCtx) -> *mut sift_pg_col::host::types::SiftColSegmentC => {
        let cx = if context.is_null() { mcxt_current() } else { context };
        cseg_open_impl(relation.cast(), entry.cast(), cx)
    };
    pub cseg_close(seg: *mut sift_pg_col::host::types::SiftColSegmentC) -> () => cseg_close_impl(seg);
    pub cseg_ver_sum(seg: *mut sift_pg_col::host::types::SiftColSegmentC, sum: *mut c_void, u: u64) -> () => sift_rs_cseg_ver_sum(seg, u as u32, sum.cast());
    pub cseg_ver_unit(seg: *mut sift_pg_col::host::types::SiftColSegmentC, xmin: *mut c_void, cmin: *mut c_void, u: u64) -> () => sift_rs_cseg_ver_unit(seg, u as u32, xmin.cast(), cmin.cast());
    pub cseg_verify(seg: *mut sift_pg_col::host::types::SiftColSegmentC) -> u64 => sift_pg_base::guard::result_out(0u64, |out| sift_rs_cseg_verify(seg, out));
    pub col_open_table(rel: *mut sift_abi::HostRel, schema: *const sift_abi::handles::SiftColSchema, dir: *mut c_void, layouts: *const c_void, vis: *const c_void, mcxt: *mut sift_abi::HostMemCtx, heap_sbs: u64) -> u64 =>
        host_out(ptr::null_mut(), |output, err| sift_rs_col_open_table(rel, schema.cast(), dir, layouts.cast(), vis.cast(), heap_sbs as u32, mcxt, output, err)).map(|out| out as usize as u64);
    pub col_close(src: *mut crate::abi::src::SiftColSourceC) -> () => call_host(|eb| sift_rs_col_close(src.cast(), eb));
    pub col_begin_zones(npreds: i64, src: *mut crate::abi::src::SiftColSourceC, preds: *const c_void, sb_lo: u64, sb_hi: u64) -> () =>
        call_host(|eb| sift_rs_col_begin_zones(SiftRsColBeginZonesArgs { src: src.cast(), preds: preds.cast(), npreds: npreds as c_int, zones: ptr::null(), nzones: 0, sb_lo: sb_lo as u32, sb_hi: sb_hi as u32, err: eb }));
    pub col_next(src: *mut crate::abi::src::SiftColSourceC, unit: *mut c_void) -> u64 => host_out(false, |output, err| sift_rs_col_next(src.cast(), unit.cast(), output, err)).map(u64::from);
    pub col_sel_all(unit: *const c_void, sel: *mut c_void) -> () => call_host(|eb| sift_rs_col_sel_all(unit.cast(), sel.cast(), eb));
    pub col_tids(unit: *const c_void, sel: *const c_void, tids: *mut c_void) -> () => call_host(|eb| sift_rs_col_tids(unit.cast(), sel.cast(), tids.cast(), eb));
    pub col_unit_index(unit: *const c_void) -> u64 => host_out(ptr::null_mut(), |output, err| sift_rs_col_unit_index(unit.cast(), output, err)).map(|out| out as usize as u64);
    pub col_unit_index_find(ix: *const c_void, sb: u64, key: u64) -> u64 => Ok(u64::from(sift_rs_col_unit_index_find(ix.cast(), sb as u32, key)));
    pub col_leaf_windowed(col: i64, unit: *const c_void) -> u64 => host_out(false, |output, err| sift_rs_col_leaf_windowed(unit.cast(), col as c_int, output, err)).map(u64::from);
    pub col_read(col: i64, unit: *const c_void, sel: *const c_void, vec: *mut c_void) -> () => sift_pg_base::host_result!(sift_rs_col_read(unit.cast(), col as c_int, sel.cast(), vec.cast()));
    pub col_read_rows(col: i64, unit: *const c_void, vec: *mut c_void, cx: *mut sift_abi::HostMemCtx, lo: u64, m: u64) -> () => call_host(|eb| sift_rs_col_read_rows(unit.cast(), col as c_int, lo as u32, m as u32, vec.cast(), cx, eb));
    pub col_unit_dict_match(col: i64, unit: *const c_void, c: *const c_void, lut: *mut c_void, op: u64) -> u64 => host_out(false, |output, err| sift_rs_col_unit_dict_match(unit.cast(), col as c_int, op as c_int, c.cast(), lut.cast(), output, err)).map(u64::from);
    pub col_unit_filter_inline_text(col: i64, unit: *const c_void, c: *const c_void, bits: *mut c_void, op: u64, negate: u64) -> u64 => host_out(false, |output, err| sift_rs_col_unit_filter_inline_text(unit.cast(), col as c_int, op as c_int, c.cast(), negate != 0, bits.cast(), output, err)).map(u64::from);
    pub begin_filtered_zones(npreds: i64, nzones: i64, src: *mut crate::abi::src::SiftColSourceC, preds: *const c_void, zones: *const c_void, sb_lo: u64, sb_hi: u64) -> () =>
        call_host(|eb| sift_rs_col_begin_zones(SiftRsColBeginZonesArgs { src: src.cast(), preds: preds.cast(), npreds: npreds as c_int, zones: zones.cast(), nzones: nzones as c_int, sb_lo: sb_lo as u32, sb_hi: sb_hi as u32, err: eb }));
    pub col_add_batches(nbatches: i64, src: *mut crate::abi::src::SiftColSourceC, batches: *const c_void) -> () => sift_pg_base::host_result!(sift_rs_col_add_batches(src, batches.cast(), nbatches as c_int));
    pub col_row_tids(n: i64, unit: *const c_void, ords: *const c_void, tids: *mut c_void) -> () => sift_pg_base::host_result!(sift_rs_col_row_tids(unit.cast(), ords.cast(), n as u32, tids.cast()));
    pub srcsel_leaf_buf(cxt: *mut sift_abi::HostMemCtx, b: *mut c_void, n: u64) -> () => sift_rs_srcsel_leaf_buf(cxt, b.cast(), n as usize);
    pub srcsel_live(a: *mut c_void, cu: *mut c_void, bits: *mut c_void) -> () => sift_rs_srcsel_live(a.cast(), cu.cast(), bits.cast());
    pub srcsel_vet(a: *mut c_void, src: *mut crate::abi::src::SiftColSourceC, cu: *mut c_void, bits: *mut c_void) -> () => sift_rs_srcsel_vet(a.cast(), src, cu.cast(), bits.cast());
    pub srcsel_filter_types(col: i64, a: *mut c_void, cs: *mut crate::abi::src::SiftColSourceC, cu: *mut c_void, bits: *mut c_void, typid: u64, astext: u64, types: u64) -> u64 =>
        sift_pg_base::guard::result_out(false, |out| sift_rs_srcsel_filter_types(a.cast(), cs, cu.cast(), col as c_int, typid as u32, astext != 0, types as u32, bits.cast(), out)).map(u64::from);
    pub srcsel_read(col: i64, a: *mut c_void, cu: *mut c_void, vec: *mut c_void) -> () => sift_rs_srcsel_read(a.cast(), cu.cast(), col as c_int, vec.cast());
    pub f1_unit_head(col: i64, unit: *mut c_void, out_ent: *mut c_void, desc: u64, want: u64) -> u64 =>
        sift_pg_base::guard::result_out(false, |out| sift_rs_f1_unit_head(unit.cast(), col as c_int, desc != 0, want as u32, out_ent.cast(), out)).map(u64::from);
    pub(crate) unit_hist(part: &mut crate::dml::reader_exec::TblPartRs, dim: c_int, def: *const u8, cx: *mut sift_abi::HostMemCtx, need: *const c_void, dict: *mut c_void, hist: *mut c_void) -> bool =>
        sift_pg_base::guard::result_out(false, |result| sift_rs_f1_unit_hist((&raw const part.unit).cast(), dim, def.cast(), cx, part.col.as_ptr(), part.leaf_of_col.as_ptr(), need.cast(), dict.cast(), hist.cast(), result));
    pub(crate) unit_rollup(part: &mut crate::dml::reader_exec::TblPartRs, col: c_int, cx: *mut sift_abi::HostMemCtx, need: *const c_void, dict: *mut c_void, rollup: *mut c_void) -> bool =>
        sift_pg_base::guard::result_out(false, |result| sift_rs_f1_unit_rollup((&raw const part.unit).cast(), col, cx, part.col.as_ptr(), part.leaf_of_col.as_ptr(), need.cast(), dict.cast(), rollup.cast(), result));
    pub cseg_live_rows(input_seg: *mut sift_pg_col::host::types::SiftColSegmentC) -> u64 => crate::seg::core_exports::cseg_live_rows(input_seg);
    pub cseg_bulkdelete(seg: *mut sift_pg_col::host::types::SiftColSegmentC, cb: *mut c_void, cbstate: *mut c_void, stats: *mut sift_abi::handles::SiftAggScanStats) -> u64 =>
        sift_pg_base::guard::result_out(0i64, |output| sift_rs_cseg_bulkdelete(seg, cb, cbstate, stats, output)).map(|out| out as u64);
    pub cseg_live(seg: *mut sift_pg_col::host::types::SiftColSegmentC, bits: *mut c_void, u: u64) -> () => cseg_live_impl(seg, u as u32, bits.cast());
    pub cseg_unit_keys(seg: *mut sift_pg_col::host::types::SiftColSegmentC, keys: *mut c_void, u: u64) -> () => sift_rs_cseg_unit_keys(seg, u as u32, keys.cast());
    pub col_track_rechain(relid: u64) -> () => sift_rs_col_track_rechain(relid as u32);
    pub col_key_attr(heap: *mut sift_abi::HostRel, attno: i16, schema: *const sift_abi::handles::SiftColSchema, column: *const c_void) -> bool =>
        sift_pg_base::guard::result_out(false, |output| sift_rs_col_key_attr(heap, attno, schema.cast(), column.cast(), output));
    pub cseg_preagg_bytes(seg: *mut sift_pg_col::host::types::SiftColSegmentC) -> u64 => sift_pg_base::guard::result_out(0u64, |out| sift_rs_cseg_preagg_bytes(seg, out));
    pub cseg_page_rows(seg: *mut c_void, page: *mut u8, unit: u32, block: u32) -> bool => {
        let first = ptr_at(page.cast(), 16).cast::<u32>();
        let offset = ptr_at(page.cast(), 24).cast::<u64>();
        sift_pg_base::guard::result_out(false, |output| sift_rs_cseg_page_rows(seg.cast(), unit, block, first, offset, output))
    };
    pub cseg_kinds_exact(seg: *mut sift_pg_col::host::types::SiftColSegmentC) -> u64 => cseg_kinds_exact_impl(seg).map(u64::from);
    pub cseg_decode_unit(seg: *mut sift_pg_col::host::types::SiftColSegmentC, dst: *mut u8, u: u64) -> () => sift_rs_cseg_decode_unit(seg, u as u32, dst.cast(), ptr::null(), ptr::null(), ptr::null_mut());
    pub cseg_leaf_stats(col: i64, seg: *mut sift_pg_col::host::types::SiftColSegmentC, acc: *mut c_void) -> () => sift_rs_cseg_leaf_stats(seg, col as c_int, acc.cast());
    pub src_def_leaf(i: i64, cols: *mut c_void, desc: *mut sift_abi::PgTupleDesc, l: *mut c_void) -> () => sift_rs_src_def_leaf(cols.cast(), i as c_int, desc, l.cast());
    pub leaf_stats(count: i64, columns: *mut c_void, stats: *mut sift_abi::handles::SiftAggScanStats, overflow: *mut c_void, nulls: *mut c_void, result: *mut c_void) -> () => {
        sift_src_leaf_stats(columns.cast(), count as c_int, stats.cast(), overflow.cast(), nulls.cast(), result.cast());
        Ok(())
    };
    pub init_selection(selection: *mut c_void, context: *mut sift_abi::HostMemCtx, relid: u64) -> () => { sift_srcsel_init(selection.cast(), context, relid as u32); Ok(()) };
    pub srcsel_read_lane(col: i64, a: *mut c_void, cu: *mut c_void, l: *mut c_void, buf: *mut u8, dict: *mut c_void, vec: *mut c_void) -> () => sift_rs_srcsel_read_lane(a.cast(), cu.cast(), col as c_int, l.cast(), buf.cast(), dict.cast(), vec.cast());
    pub srcsel_fill(a: *mut c_void, l: *mut c_void, v: *mut c_void, buf: *mut u8, dict: *mut c_void, vec: *mut c_void) -> () => sift_rs_srcsel_fill(a.cast(), l.cast(), v.cast(), buf.cast(), dict.cast(), vec.cast());
    pub srcsel_ords(n: i64, a: *mut c_void, rows: *mut c_void) -> u64 => sift_pg_base::guard::result_out(ptr::null_mut(), |out| sift_rs_srcsel_ords(a.cast(), rows.cast(), n as c_int, out)).map(|out| out as usize as u64);
    pub col_lane_n(col: i64, unit: *const c_void) -> u64 => host_out(0u32, |output, err| sift_rs_col_lane_n(unit.cast(), col as c_int, output, err)).map(u64::from);
    pub srcsel_vet_needed(cu: *const c_void) -> u64 => sift_pg_base::guard::result_out(false, |out| sift_rs_srcsel_vet_needed(cu.cast(), out)).map(u64::from);
    pub cbatch_reset(b: *mut c_void, sb: u64) -> () => { sift_cbatch_reset(b.cast(), sb as u32); Ok(()) };
    pub cbatch_row(b: *mut c_void, row: *mut c_void, r: u64) -> () => { sift_cbatch_row(b.cast(), r as u32, row.cast()); Ok(()) };
    pub col_drop_batches(src: *mut crate::abi::src::SiftColSourceC, sb_lo: u64, sb_hi: u64) -> () => { sift_col_drop_batches(src, sb_lo as u32, sb_hi as u32); Ok(()) };
    pub f1_unit_rows(unit: *mut c_void) -> u64 => sift_pg_base::guard::result_out(-1i32, |out| sift_rs_f1_unit_rows(unit.cast(), out)).map(|out| i64::from(out) as u64);
}

pub fn alloc_directory(count: i64) -> Result<*mut u8, SiftError> {
    let size = 736 + count.max(0) as usize * core::mem::size_of::<CSiftSegEntry>();
    pg_alloc_in(ptr::null_mut(), size, true)
}

#[derive(Debug, Default)]
pub struct VersionRange {
    pub low: u64,
    pub high: u64,
}
pub fn version_range(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
) -> Result<VersionRange, SiftError> {
    let (mut lo, mut hi) = (0u32, 0u32);
    // SAFETY: `seg` is a valid segment handle.
    unsafe { sift_rs_cseg_ver_range(seg, &mut lo, &mut hi)? };
    Ok(VersionRange {
        low: u64::from(lo),
        high: u64::from(hi),
    })
}

#[derive(Debug, Default)]
pub struct Cube {
    pub data: *mut u8,
    pub length: u64,
}
pub fn cube(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    u: u64,
) -> Result<Cube, SiftError> {
    let mut len = 0u32;
    // SAFETY: `seg` is a valid segment handle.
    let out = unsafe { cseg_cube_impl(seg, u as u32, &mut len)? };
    Ok(Cube {
        data: out.cast_mut().cast(),
        length: u64::from(len),
    })
}

#[derive(Debug, Default)]
pub struct ZonePoint {
    pub found: u64,
    pub bits: u64,
}
pub fn zone_point(
    nseg: i64,
    c: i64,
    segs_ptr: *mut c_void,
    units: u64,
) -> Result<ZonePoint, SiftError> {
    let (mut pt, mut ok) = (0.0f64, false);
    // SAFETY: `segs_ptr` points to `nseg` segment entries.
    unsafe {
        sift_rs_col_zone_point(
            segs_ptr.cast(),
            nseg as c_int,
            c as c_int,
            units as i64,
            &mut pt,
            &mut ok,
        )?
    };
    Ok(ZonePoint {
        found: u64::from(ok),
        bits: pt.to_bits(),
    })
}

#[derive(Debug, Default)]
pub struct SelectionUnit {
    pub found: u64,
    pub rows: u64,
}
pub fn selection_unit(a: *mut c_void, cu: *mut c_void) -> Result<SelectionUnit, SiftError> {
    let (mut nrow, mut ok) = (0u32, false);
    // SAFETY: `a` and `cu` are valid selection and unit pointers.
    unsafe { sift_rs_srcsel_unit(a.cast(), cu.cast(), &mut nrow, &mut ok)? };
    Ok(SelectionUnit {
        found: u64::from(ok),
        rows: u64::from(nrow),
    })
}
