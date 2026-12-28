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
    SiftRsF1UnitHistArgs, SiftRsF1UnitRollupArgs, sift_rs_f1_unit_head, sift_rs_f1_unit_hist,
    sift_rs_f1_unit_rollup, sift_rs_f1_unit_rows,
};
use crate::root::cluster::sift_rs_col_zone_point;
use crate::scan::read::ops::{
    SiftRsColUnitFilterInlineTextArgs, sift_rs_col_lane_n, sift_rs_col_leaf_windowed,
    sift_rs_col_read, sift_rs_col_read_rows, sift_rs_col_row_tids, sift_rs_col_tids,
    sift_rs_col_unit_dict_match, sift_rs_col_unit_filter_inline_text, sift_rs_col_unit_index,
    sift_rs_col_unit_index_find,
};
use crate::scan::source::ops::{
    SiftRsColBeginZonesArgs, SiftRsColOpenTableArgs, sift_col_drop_batches,
    sift_rs_col_add_batches, sift_rs_col_begin_zones, sift_rs_col_close, sift_rs_col_next,
    sift_rs_col_open_table, sift_rs_col_sel_all,
};
use crate::seg::core::{cseg_close_impl, cseg_live_impl, cseg_open_impl};
use crate::seg::core_exports::{sift_rs_cseg_page_rows, sift_rs_cseg_unit_keys};
use crate::seg::maint_exports::{sift_rs_cseg_bulkdelete, sift_rs_cseg_decode_unit};
use crate::seg::maint_verify::sift_rs_cseg_verify;
use crate::seg::pagg::{cseg_cube_impl, sift_rs_cseg_preagg_bytes};
use crate::seg::vers_live::{sift_rs_cseg_ver_range, sift_rs_cseg_ver_sum, sift_rs_cseg_ver_unit};
use crate::seg::zone_prune::{cseg_kinds_exact_impl, sift_rs_cseg_leaf_stats};
use crate::seg_write::begin::{SiftRsColwBeginArgs, sift_rs_colw_begin};
use crate::seg_write::finish::sift_rs_colw_finish;
use crate::seg_write::{sift_rs_colw_add, sift_rs_colw_set_preagg};
use crate::store::types::CSiftSegEntry;
use crate::store_run::sel::{
    SiftRsSrcselFilterTypesArgs, sift_rs_srcsel_fill, sift_rs_srcsel_filter_types,
    sift_rs_srcsel_leaf_buf, sift_rs_srcsel_live, sift_rs_srcsel_ords, sift_rs_srcsel_read,
    sift_rs_srcsel_read_lane, sift_rs_srcsel_unit, sift_rs_srcsel_vet, sift_rs_srcsel_vet_needed,
    sift_srcsel_init,
};
use crate::table::common::pg_alloc_in;
use crate::track::track::sift_rs_col_track_rechain;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
pub fn direct_stor_op(rel: *mut sift_abi::HostRel) -> Result<u16, SiftError> {
    host_out(0, |out, err| unsafe {
        sift_rs_r3_meta_resolve_major(rel, out, err)
    })
}
pub fn alloc_directory(count: i64) -> Result<*mut u8, SiftError> {
    let size = 736 + count.max(0) as usize * core::mem::size_of::<CSiftSegEntry>();
    pg_alloc_in(ptr::null_mut(), size, true)
}
pub fn reset_segment(
    relation: *mut sift_abi::HostRel,
    segment: *mut CSiftTblSeg,
) -> Result<(), SiftError> {
    unsafe {
        let seg = segment;
        (*seg).npages = 0;
        wbuf_page_rs(relation.cast(), seg, 0).map(|_| {})
    }
}
pub fn check_step(
    check: *mut c_void,
    callback: *mut c_void,
    context: *mut sift_abi::HostMemCtx,
    step: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let step_fn: unsafe extern "C" fn(*mut c_void) = *(&raw const callback).cast();
        host_out(false, |out, err| {
            sift_rs_r3_check_step(check.cast(), step, step_fn, context.cast(), out, err)
        })
        .map(u64::from)
    }
}
pub fn extension_lock(relation: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    unsafe { call_host(|eb| sift_rs_r3_extension_lock(relation.cast(), eb)) }
}
pub fn colw_begin(
    format: i64,
    wt: *mut c_void,
    schema: *mut sift_abi::handles::SiftColSchema,
    pol: *mut c_void,
    parent: *mut sift_abi::HostMemCtx,
    seg_gen: u64,
    budget: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let mut out = ptr::null_mut();
        {
            sift_rs_colw_begin(SiftRsColwBeginArgs {
                wt,
                seg_gen,
                schema: schema.cast(),
                pol: pol.cast(),
                format: format as c_int,
                parent,
                budget: budget as usize,
                out: &mut out,
            })
        }?;
        Ok(out as usize as u64)
    }
}
pub fn colw_add(w: *mut c_void, b: *mut c_void) -> Result<(), SiftError> {
    unsafe { sift_rs_colw_add(w.cast(), b.cast()) }
}
pub fn colw_finish(w: *mut c_void, entry: *mut c_void) -> Result<(), SiftError> {
    unsafe { sift_rs_colw_finish(w.cast(), entry.cast()) }
}
pub fn colw_set_preagg(
    w: *mut c_void,
    spec: *mut sift_abi::handles::SiftAggSpec,
) -> Result<(), SiftError> {
    unsafe { sift_rs_colw_set_preagg(w.cast(), spec.cast()) }
}
pub fn cseg_open(
    relation: *mut sift_abi::HostRel,
    entry: *mut c_void,
    context: *mut sift_abi::HostMemCtx,
) -> Result<*mut sift_pg_col::host::types::SiftColSegmentC, SiftError> {
    unsafe {
        let cx = if context.is_null() {
            mcxt_current()
        } else {
            context
        };
        cseg_open_impl(relation.cast(), entry.cast(), cx).map(|segment| segment)
    }
}
pub fn cseg_close(seg: *mut sift_pg_col::host::types::SiftColSegmentC) -> Result<(), SiftError> {
    unsafe { cseg_close_impl(seg) }
}
pub fn cseg_ver_sum(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    sum: *mut c_void,
    u: u64,
) -> Result<(), SiftError> {
    unsafe { sift_rs_cseg_ver_sum(seg, u as u32, sum.cast()) }
}
pub fn cseg_ver_unit(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    xmin: *mut c_void,
    cmin: *mut c_void,
    u: u64,
) -> Result<(), SiftError> {
    unsafe { sift_rs_cseg_ver_unit(seg, u as u32, xmin.cast(), cmin.cast()) }
}
pub fn cseg_verify(seg: *mut sift_pg_col::host::types::SiftColSegmentC) -> Result<u64, SiftError> {
    unsafe {
        let mut out = 0u64;
        { sift_rs_cseg_verify(seg, &mut out) }?;
        Ok(out)
    }
}
pub fn col_open_table(
    rel: *mut sift_abi::HostRel,
    schema: *mut sift_abi::handles::SiftColSchema,
    dir: *mut c_void,
    layouts: *mut c_void,
    vis: *mut c_void,
    mcxt: *mut sift_abi::HostMemCtx,
    heap_sbs: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let out = host_out(ptr::null_mut(), |output, err| {
            sift_rs_col_open_table(SiftRsColOpenTableArgs {
                rel,
                schema: schema.cast(),
                dir,
                layouts: layouts.cast(),
                vis: vis.cast(),
                heap_sbs: heap_sbs as u32,
                mcxt,
                out: output,
                err,
            })
        })?;
        Ok(out as usize as u64)
    }
}
pub fn col_close(src: *mut crate::abi::src::SiftColSourceC) -> Result<(), SiftError> {
    unsafe { call_host(|eb| sift_rs_col_close(src.cast(), eb)) }
}
pub fn col_begin_zones(
    npreds: i64,
    src: *mut crate::abi::src::SiftColSourceC,
    preds: *mut c_void,
    sb_lo: u64,
    sb_hi: u64,
) -> Result<(), SiftError> {
    unsafe {
        call_host(|eb| {
            sift_rs_col_begin_zones(SiftRsColBeginZonesArgs {
                src: src.cast(),
                preds: preds.cast(),
                npreds: npreds as c_int,
                zones: ptr::null(),
                nzones: 0,
                sb_lo: sb_lo as u32,
                sb_hi: sb_hi as u32,
                err: eb,
            })
        })
    }
}
pub fn col_next(
    src: *mut crate::abi::src::SiftColSourceC,
    unit: *mut c_void,
) -> Result<u64, SiftError> {
    unsafe {
        let ok = host_out(false, |output, err| {
            sift_rs_col_next(src.cast(), unit.cast(), output, err)
        })?;
        Ok(u64::from(ok))
    }
}
pub fn col_sel_all(unit: *mut c_void, sel: *mut c_void) -> Result<(), SiftError> {
    unsafe { call_host(|eb| sift_rs_col_sel_all(unit.cast(), sel.cast(), eb)) }
}
pub fn col_tids(unit: *mut c_void, sel: *mut c_void, tids: *mut c_void) -> Result<(), SiftError> {
    unsafe { call_host(|eb| sift_rs_col_tids(unit.cast(), sel.cast(), tids.cast(), eb)) }
}
pub fn col_unit_index(unit: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        let out = host_out(ptr::null_mut(), |output, err| {
            sift_rs_col_unit_index(unit.cast(), output, err)
        })?;
        Ok(out as usize as u64)
    }
}
pub fn col_unit_index_find(ix: *mut c_void, sb: u64, key: u64) -> Result<u64, SiftError> {
    let row = unsafe { sift_rs_col_unit_index_find(ix.cast(), sb as u32, key) };
    Ok(u64::from(row))
}
pub fn col_leaf_windowed(col: i64, unit: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        let out = host_out(false, |output, err| {
            sift_rs_col_leaf_windowed(unit.cast(), col as c_int, output, err)
        })?;
        Ok(u64::from(out))
    }
}
pub fn col_read(
    col: i64,
    unit: *mut c_void,
    sel: *mut c_void,
    vec: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_rs_col_read(
            unit.cast(),
            col as c_int,
            sel.cast(),
            vec.cast()
        ))
    }
}
pub fn col_read_rows(
    col: i64,
    unit: *mut c_void,
    vec: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    lo: u64,
    m: u64,
) -> Result<(), SiftError> {
    unsafe {
        call_host(|eb| {
            sift_rs_col_read_rows(
                unit.cast(),
                col as c_int,
                lo as u32,
                m as u32,
                vec.cast(),
                cx,
                eb,
            )
        })
    }
}
pub fn col_unit_dict_match(
    col: i64,
    unit: *mut c_void,
    c: *mut c_void,
    lut: *mut c_void,
    op: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let out = host_out(false, |output, err| {
            sift_rs_col_unit_dict_match(
                unit.cast(),
                col as c_int,
                op as c_int,
                c.cast(),
                lut.cast(),
                output,
                err,
            )
        })?;
        Ok(u64::from(out))
    }
}
pub fn col_unit_filter_inline_text(
    col: i64,
    unit: *mut c_void,
    c: *mut c_void,
    bits: *mut c_void,
    op: u64,
    negate: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let out = host_out(false, |output, err| {
            sift_rs_col_unit_filter_inline_text(SiftRsColUnitFilterInlineTextArgs {
                unit: unit.cast(),
                col: col as c_int,
                op: op as c_int,
                c: c.cast(),
                negate: negate != 0,
                bits: bits.cast(),
                out: output,
                err,
            })
        })?;
        Ok(u64::from(out))
    }
}
pub fn begin_filtered_zones(
    npreds: i64,
    nzones: i64,
    src: *mut crate::abi::src::SiftColSourceC,
    preds: *mut c_void,
    zones: *mut c_void,
    sb_lo: u64,
    sb_hi: u64,
) -> Result<(), SiftError> {
    unsafe {
        call_host(|eb| {
            sift_rs_col_begin_zones(SiftRsColBeginZonesArgs {
                src: src.cast(),
                preds: preds.cast(),
                npreds: npreds as c_int,
                zones: zones.cast(),
                nzones: nzones as c_int,
                sb_lo: sb_lo as u32,
                sb_hi: sb_hi as u32,
                err: eb,
            })
        })
    }
}
pub fn col_add_batches(
    nbatches: i64,
    src: *mut crate::abi::src::SiftColSourceC,
    batches: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_rs_col_add_batches(
            src,
            batches.cast(),
            nbatches as c_int
        ))
    }
}
pub fn col_row_tids(
    n: i64,
    unit: *mut c_void,
    ords: *mut c_void,
    tids: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_rs_col_row_tids(
            unit.cast(),
            ords.cast(),
            n as u32,
            tids.cast()
        ))
    }
}
pub fn srcsel_leaf_buf(
    cxt: *mut sift_abi::HostMemCtx,
    b: *mut c_void,
    n: u64,
) -> Result<(), SiftError> {
    unsafe { sift_rs_srcsel_leaf_buf(cxt, b.cast(), n as usize) }
}
pub fn srcsel_live(a: *mut c_void, cu: *mut c_void, bits: *mut c_void) -> Result<(), SiftError> {
    unsafe { sift_rs_srcsel_live(a.cast(), cu.cast(), bits.cast()) }
}
pub fn srcsel_vet(
    a: *mut c_void,
    src: *mut crate::abi::src::SiftColSourceC,
    cu: *mut c_void,
    bits: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { sift_rs_srcsel_vet(a.cast(), src, cu.cast(), bits.cast()) }
}
#[derive(Debug)]
pub struct SrcselFilterTypesArgs {
    pub col: i64,
    pub a: *mut c_void,
    pub cs: *mut crate::abi::src::SiftColSourceC,
    pub cu: *mut c_void,
    pub bits: *mut c_void,
    pub typid: u64,
    pub astext: u64,
    pub types: u64,
}
pub fn srcsel_filter_types(
    SrcselFilterTypesArgs {
        col,
        a,
        cs,
        cu,
        bits,
        typid,
        astext,
        types,
    }: SrcselFilterTypesArgs,
) -> Result<u64, SiftError> {
    unsafe {
        let mut out = false;
        {
            sift_rs_srcsel_filter_types(SiftRsSrcselFilterTypesArgs {
                a: a.cast(),
                cs,
                cu: cu.cast(),
                col: col as c_int,
                typid: typid as u32,
                astext: astext != 0,
                types: types as u32,
                bits: bits.cast(),
                out: &mut out,
            })
        }?;
        Ok(u64::from(out))
    }
}
pub fn srcsel_read(
    col: i64,
    a: *mut c_void,
    cu: *mut c_void,
    vec: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { sift_rs_srcsel_read(a.cast(), cu.cast(), col as c_int, vec.cast()) }
}
pub fn f1_unit_head(
    col: i64,
    unit: *mut c_void,
    out_ent: *mut c_void,
    desc: u64,
    want: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let mut out = false;
        {
            sift_rs_f1_unit_head(
                unit.cast(),
                col as c_int,
                desc != 0,
                want as u32,
                out_ent.cast(),
                &mut out,
            )
        }?;
        Ok(u64::from(out))
    }
}
pub(crate) fn unit_hist(
    part: &mut crate::dml::reader_exec::TblPartRs,
    dim: c_int,
    def: *const u8,
    cx: *mut sift_abi::HostMemCtx,
    need: *const c_void,
    dict: *mut c_void,
    hist: *mut c_void,
) -> Result<bool, SiftError> {
    sift_pg_base::guard::result_out(false, |result| unsafe {
        sift_rs_f1_unit_hist(SiftRsF1UnitHistArgs {
            unit: (&raw const part.unit).cast(),
            col: dim,
            def: def.cast(),
            mcxt: cx,
            col_of_leaf: part.col.as_ptr(),
            leaf_of_col: part.leaf_of_col.as_ptr(),
            need: need.cast(),
            hdict: dict.cast(),
            h: hist.cast(),
            out: result,
        })
    })
}
pub(crate) fn unit_rollup(
    part: &mut crate::dml::reader_exec::TblPartRs,
    col: c_int,
    cx: *mut sift_abi::HostMemCtx,
    need: *const c_void,
    dict: *mut c_void,
    rollup: *mut c_void,
) -> Result<bool, SiftError> {
    sift_pg_base::guard::result_out(false, |result| unsafe {
        sift_rs_f1_unit_rollup(
            (&raw const part.unit).cast(),
            col,
            cx,
            part.col.as_ptr(),
            part.leaf_of_col.as_ptr(),
            need.cast(),
            SiftRsF1UnitRollupArgs {
                rdict: dict.cast(),
                r: rollup.cast(),
                out: result,
            },
        )
    })
}
pub fn cseg_live_rows(
    input_seg: *mut sift_pg_col::host::types::SiftColSegmentC,
) -> Result<u64, SiftError> {
    unsafe {
        let out = crate::seg::core_exports::cseg_live_rows(input_seg)?;
        Ok(out)
    }
}
pub fn cseg_bulkdelete(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    cb: *mut c_void,
    cbstate: *mut c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
) -> Result<u64, SiftError> {
    unsafe {
        let out = sift_pg_base::guard::result_out(0i64, |output| {
            sift_rs_cseg_bulkdelete(seg, cb, cbstate, stats, output)
        })?;
        Ok(out as u64)
    }
}
#[derive(Debug, Default)]
pub struct VersionRange {
    pub low: u64,
    pub high: u64,
}
pub fn version_range(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
) -> Result<VersionRange, SiftError> {
    unsafe {
        let mut output: VersionRange = Default::default();
        let (mut lo, mut hi) = (0u32, 0u32);
        sift_rs_cseg_ver_range(seg, &mut lo, &mut hi)?;
        output.low = u64::from(lo);
        output.high = u64::from(hi);
        Ok(output)
    }
}
pub fn cseg_live(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    bits: *mut c_void,
    u: u64,
) -> Result<(), SiftError> {
    unsafe { cseg_live_impl(seg, u as u32, bits.cast()) }
}
pub fn cseg_unit_keys(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    keys: *mut c_void,
    u: u64,
) -> Result<(), SiftError> {
    unsafe { sift_rs_cseg_unit_keys(seg, u as u32, keys.cast()) }
}
pub fn col_track_rechain(relid: u64) -> Result<(), SiftError> {
    unsafe { sift_rs_col_track_rechain(relid as u32) }
}
pub fn col_key_attr(
    heap: *mut sift_abi::HostRel,
    attno: i16,
    schema: *const sift_abi::handles::SiftColSchema,
    column: *const c_void,
) -> Result<bool, SiftError> {
    sift_pg_base::guard::result_out(false, |output| unsafe {
        sift_rs_col_key_attr(heap, attno, schema.cast(), column.cast(), output)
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
    unsafe {
        let mut output: Cube = Default::default();
        let mut len = 0u32;
        let out = cseg_cube_impl(seg, u as u32, &mut len)?;
        output.data = out.cast_mut().cast();
        output.length = u64::from(len);
        Ok(output)
    }
}
pub fn cseg_preagg_bytes(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
) -> Result<u64, SiftError> {
    unsafe {
        let mut out = 0u64;
        { sift_rs_cseg_preagg_bytes(seg, &mut out) }?;
        Ok(out)
    }
}
pub fn cseg_page_rows(
    seg: *mut c_void,
    page: *mut u8,
    unit: u32,
    block: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let first = ptr_at(page.cast(), 16).cast::<u32>();
        let offset = ptr_at(page.cast(), 24).cast::<u64>();
        sift_pg_base::guard::result_out(false, |output| {
            sift_rs_cseg_page_rows(seg.cast(), unit, block, first, offset, output)
        })
    }
}
pub fn cseg_kinds_exact(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
) -> Result<u64, SiftError> {
    unsafe {
        let out = cseg_kinds_exact_impl(seg)?;
        Ok(u64::from(out))
    }
}
pub fn cseg_decode_unit(
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    dst: *mut u8,
    u: u64,
) -> Result<(), SiftError> {
    unsafe {
        sift_rs_cseg_decode_unit(
            seg,
            u as u32,
            dst.cast(),
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
        )
    }
}
pub fn cseg_leaf_stats(
    col: i64,
    seg: *mut sift_pg_col::host::types::SiftColSegmentC,
    acc: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { sift_rs_cseg_leaf_stats(seg, col as c_int, acc.cast()) }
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
    unsafe {
        let mut output: ZonePoint = Default::default();
        let (mut pt, mut ok) = (0.0f64, false);
        sift_rs_col_zone_point(
            segs_ptr.cast(),
            nseg as c_int,
            c as c_int,
            units as i64,
            &mut pt,
            &mut ok,
        )?;
        output.found = u64::from(ok);
        output.bits = pt.to_bits();
        Ok(output)
    }
}
pub fn src_def_leaf(
    i: i64,
    cols: *mut c_void,
    desc: *mut sift_abi::PgTupleDesc,
    l: *mut c_void,
) -> Result<(), SiftError> {
    unsafe { sift_rs_src_def_leaf(cols.cast(), i as c_int, desc, l.cast()) }
}
pub fn leaf_stats(
    count: i64,
    columns: *mut c_void,
    stats: *mut sift_abi::handles::SiftAggScanStats,
    overflow: *mut c_void,
    nulls: *mut c_void,
    result: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_src_leaf_stats(
            columns.cast(),
            count as c_int,
            stats.cast(),
            overflow.cast(),
            nulls.cast(),
            result.cast(),
        );
        Ok(())
    }
}
pub fn init_selection(
    selection: *mut c_void,
    context: *mut sift_abi::HostMemCtx,
    relid: u64,
) -> Result<(), SiftError> {
    unsafe {
        sift_srcsel_init(selection.cast(), context, relid as u32);
        Ok(())
    }
}
#[derive(Debug, Default)]
pub struct SelectionUnit {
    pub found: u64,
    pub rows: u64,
}
pub fn selection_unit(a: *mut c_void, cu: *mut c_void) -> Result<SelectionUnit, SiftError> {
    unsafe {
        let mut output: SelectionUnit = Default::default();
        let (mut nrow, mut ok) = (0u32, false);
        sift_rs_srcsel_unit(a.cast(), cu.cast(), &mut nrow, &mut ok)?;
        output.found = u64::from(ok);
        output.rows = u64::from(nrow);
        Ok(output)
    }
}
pub fn srcsel_read_lane(
    col: i64,
    a: *mut c_void,
    cu: *mut c_void,
    l: *mut c_void,
    buf: *mut u8,
    dict: *mut c_void,
    vec: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_rs_srcsel_read_lane(
            a.cast(),
            cu.cast(),
            col as c_int,
            l.cast(),
            buf.cast(),
            dict.cast(),
            vec.cast(),
        )
    }
}
pub fn srcsel_fill(
    a: *mut c_void,
    l: *mut c_void,
    v: *mut c_void,
    buf: *mut u8,
    dict: *mut c_void,
    vec: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        sift_rs_srcsel_fill(
            a.cast(),
            l.cast(),
            v.cast(),
            buf.cast(),
            dict.cast(),
            vec.cast(),
        )
    }
}
pub fn srcsel_ords(n: i64, a: *mut c_void, rows: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        let mut out = ptr::null_mut();
        { sift_rs_srcsel_ords(a.cast(), rows.cast(), n as c_int, &mut out) }?;
        Ok(out as usize as u64)
    }
}
pub fn col_lane_n(col: i64, unit: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        let out = host_out(0u32, |output, err| {
            sift_rs_col_lane_n(unit.cast(), col as c_int, output, err)
        })?;
        Ok(u64::from(out))
    }
}
pub fn srcsel_vet_needed(cu: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        let mut out = false;
        { sift_rs_srcsel_vet_needed(cu.cast(), &mut out) }?;
        Ok(u64::from(out))
    }
}
pub fn cbatch_reset(b: *mut c_void, sb: u64) -> Result<(), SiftError> {
    unsafe {
        sift_cbatch_reset(b.cast(), sb as u32);
        Ok(())
    }
}
pub fn cbatch_row(b: *mut c_void, row: *mut c_void, r: u64) -> Result<(), SiftError> {
    unsafe {
        sift_cbatch_row(b.cast(), r as u32, row.cast());
        Ok(())
    }
}
pub fn col_drop_batches(
    src: *mut crate::abi::src::SiftColSourceC,
    sb_lo: u64,
    sb_hi: u64,
) -> Result<(), SiftError> {
    unsafe {
        sift_col_drop_batches(src, sb_lo as u32, sb_hi as u32);
        Ok(())
    }
}
pub fn f1_unit_rows(unit: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        let mut out = -1i32;
        { sift_rs_f1_unit_rows(unit.cast(), &mut out) }?;
        Ok(i64::from(out) as u64)
    }
}
