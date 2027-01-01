use crate::abi::src::{SiftColSourceC, SiftDirSnapshotC};
use crate::abi::ws::{
    SiftColSelC, SiftColUnitC, SiftColVecC, SiftSrcBufC, SiftSrcDictC, SiftSrcLeafBufC, SiftSrcSelC, SiftSrcVecC,
};
use crate::common::host_out;
use crate::core::SiftColBatchC;
use crate::core::batch::sift_cbatch_reset;
use crate::core::batch_copy::sift_cbatch_row;
use crate::core::store_card::SiftSrcLeafC;
use crate::dml::c_prims::CSiftColVisibility;
use crate::guard::call_host;
use crate::host::{sift_rs_r3_check_step, sift_rs_r3_extension_lock, sift_rs_r3_meta_resolve_major};
use crate::keycols::sift_rs_col_key_attr;
use crate::pg::mcxt::mcxt_current;
use crate::reader::meta::{sift_rs_src_def_leaf, sift_src_leaf_stats};
use crate::reader::unit::{sift_rs_f1_unit_head, sift_rs_f1_unit_hist, sift_rs_f1_unit_rollup, sift_rs_f1_unit_rows};
use crate::root::cluster::sift_rs_col_zone_point;
use crate::scan::read::ops::{
    sift_rs_col_lane_n, sift_rs_col_leaf_windowed, sift_rs_col_read, sift_rs_col_read_rows, sift_rs_col_row_tids,
    sift_rs_col_tids, sift_rs_col_unit_filter_inline_text, sift_rs_col_unit_index, sift_rs_col_unit_index_find,
};
use crate::scan::source::ops::{
    SiftRsColBeginZonesArgs, sift_col_drop_batches, sift_rs_col_add_batches, sift_rs_col_begin_zones,
    sift_rs_col_close, sift_rs_col_next, sift_rs_col_open_table, sift_rs_col_sel_all,
};
use crate::seg::core::{cseg_close_impl, cseg_live_impl, cseg_open_impl};
use crate::seg::core_exports::sift_rs_cseg_unit_keys;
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
    sift_rs_srcsel_ords, sift_rs_srcsel_read, sift_rs_srcsel_read_lane, sift_rs_srcsel_unit, sift_rs_srcsel_vet,
    sift_rs_srcsel_vet_needed, sift_srcsel_init,
};
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::common::pg_alloc_in;
use crate::track::track::sift_rs_col_track_rechain;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_host::SiftError;
use sift_pg_col::host::types::SiftColSegmentC;

/// The reader or group scan owns the source in its context. Closing parks its scan state.
pub(super) struct Source<'a> {
    raw: ptr::NonNull<SiftColSourceC>,
    scope: core::marker::PhantomData<(&'a HostRel, &'a HostMemCtx)>,
}
impl Source<'_> {
    pub(super) fn as_ptr(&self) -> *mut SiftColSourceC {
        self.raw.as_ptr()
    }
}
fn checked_words<T>(bits: &mut [T], rows: u32) -> Result<&mut [T], SiftError> {
    bits.get_mut(..crate::seg::net::col_nwords(rows)).ok_or_else(|| SiftError::invariant("short bitmap"))
}
fn selection_words<'a, T>(bits: &'a mut [T], sel: &SiftSrcSelC, unit: &SiftColUnitC) -> Result<&'a mut [T], SiftError> {
    let rows = if sel.compact {
        sel.sel.count
    } else if sel.keep.is_null() {
        unit.nrows
    } else {
        sel.nrow
    };
    checked_words(bits, rows)
}
fn unit_rows(seg: &crate::dml::segment::Segment, u: u32) -> Result<usize, SiftError> {
    seg.units()
        .get(u as usize)
        .map(|unit| unit.nrows as usize)
        .ok_or_else(|| SiftError::invariant("invalid segment unit"))
}
macro_rules! stor_fns {
    ($($vis:vis $name:ident $(<$lt:lifetime>)?($($arg:ident: $ty:ty $(=> $raw:expr)?),* $(,)?)
        -> $ret:ty => $body:expr;)*) => {
        $(
            #[allow(clippy::too_many_arguments)]
            $vis fn $name $(<$lt>)?($($arg: $ty),*) -> Result<$ret, SiftError> {
                $($(let $arg = $raw;)? )*
                // SAFETY: the storage owners keep the borrowed records live through the call.
                unsafe { $body }
            }
        )*
    };
}

stor_fns! {
    pub direct_stor_op(rel: &HostRel => rel.as_ptr()) -> u16 => {
        host_out(0, |out, err| sift_rs_r3_meta_resolve_major(rel, out, err))
    };
    pub(super) check_step(
        check: Option<&mut sift_abi::handles::SiftCheck>,
        step: u64,
        context: &mut super::aux_bulk::TblVerifyRs<'_>,
        directory: bool,
    ) -> u64 => {
        let callback =
            if directory { super::aux_bulk::tv_step_dir_cb } else { super::aux_bulk::tv_step_seg_cb };
        host_out(false, |out, err| {
            sift_rs_r3_check_step(
                check.map_or(ptr::null_mut(), |c| ptr::from_mut(c).cast()),
                step,
                callback,
                ptr::from_mut(context).cast(),
                out,
                err,
            )
        })
        .map(u64::from)
    };
    pub(super) extension_lock(relation: &HostRel => relation.as_ptr()) -> () => {
        call_host(|eb| sift_rs_r3_extension_lock(relation.cast(), eb))
    };
    pub(super) colw_begin(
        format: i64,
        wt: &sift_abi::HostWriteTarget => ptr::from_ref(wt).cast_mut(),
        schema: &SiftColSchema,
        pol: &[crate::table::col::dict_ser::SiftCcPolicyC],
        parent: &HostMemCtx => parent.as_ptr(),
        seg_gen: u64,
        budget: usize,
    ) -> *mut crate::seg_write::ColSegWriter => {
        if pol.len()!=schema.ncols as usize {return Err(SiftError::invariant("one policy per column required"))}
        let mut out = ptr::null_mut();
        sift_rs_colw_begin(
            wt.cast(),
            seg_gen,
            schema,
            pol.as_ptr(),
            format as c_int,
            parent,
            budget,
            &mut out,
        )?;
        Ok(out)
    };
    pub(super) colw_add(w: &mut crate::seg_write::ColSegWriter, b: &SiftColBatchC) -> () => {
        sift_rs_colw_add(w, b)
    };
    pub(super) colw_finish(
        w: &mut crate::seg_write::ColSegWriter,
        entry: &mut CSiftSegEntry => ptr::from_mut(entry).cast(),
    ) -> () => {
        sift_rs_colw_finish(w, entry)
    };
    pub(super) colw_set_preagg(
        w: &mut crate::seg_write::ColSegWriter,
        spec: &crate::pagg::types::SiftCPaggSpecC => ptr::from_ref(spec),
    ) -> () => {
        sift_rs_colw_set_preagg(w, spec.cast())
    };
    pub(super) cseg_open(
        relation: &HostRel,
        entry: &CSiftSegEntry,
        context: Option<&HostMemCtx>,
    ) -> *mut SiftColSegmentC => {
        cseg_open_impl(
            relation.as_ptr().cast(),
            ptr::from_ref(entry).cast(),
            context.map_or_else(|| mcxt_current(), HostMemCtx::as_ptr),
        )
    };
    pub(super) cseg_close(seg: &mut crate::dml::segment::Segment) -> () => cseg_close_impl(seg.raw());
    pub(super) cseg_ver_sum(seg: &mut crate::dml::segment::Segment, u: u32) -> sift_table_f1::mvcc::VerSum => {
        sift_rs_cseg_ver_sum(seg.raw(), u)
    };
    pub(super) cseg_ver_unit(seg: &mut crate::dml::segment::Segment, xmin: &mut [u32], cmin: &mut [u32], u: u32) -> () => {
        let rows = unit_rows(seg, u)?;
        if xmin.len().min(cmin.len()) < rows {
            return Err(SiftError::invariant("short version buffers"));
        }
        sift_rs_cseg_ver_unit(seg.raw(), u, xmin.as_mut_ptr(), cmin.as_mut_ptr())
    };
    pub(super) cseg_verify(seg: &mut crate::dml::segment::Segment) -> u64 => {
        sift_pg_base::guard::result_out(0u64, |out| sift_rs_cseg_verify(seg.raw(), out))
    };
    pub(super) col_open_table<'a>(
        rel: &'a HostRel => rel.as_ptr(),
        schema: &'a SiftColSchema => ptr::from_ref(schema),
        dir: &'a SiftDirSnapshotC => ptr::from_ref(dir).cast_mut().cast(),
        layouts: &[Option<&SiftColSchema>] => layouts.as_ptr(),
        vis: &CSiftColVisibility => ptr::from_ref(vis),
        mcxt: &'a HostMemCtx => mcxt.as_ptr(),
        heap_sbs: u64,
    ) -> Source<'a> => {
        let raw = host_out(ptr::null_mut(), |output, err| {
            sift_rs_col_open_table(
                rel,
                schema.cast(),
                dir,
                layouts.cast(),
                vis.cast(),
                heap_sbs as u32,
                mcxt,
                output,
                err,
            )
        })?;
        ptr::NonNull::new(raw.cast())
            .map(|raw| Source { raw, scope: core::marker::PhantomData })
            .ok_or_else(|| SiftError::invariant("missing column source"))
    };
    pub(super) col_close(src: &Source<'_> => src.as_ptr()) -> () => {
        call_host(|eb| sift_rs_col_close(src.cast(), eb))
    };
    pub(super) col_begin_zones(src: &Source<'_> => src.as_ptr(), sb_lo: u64, sb_hi: u64) -> () => {
        call_host(|eb| {
            sift_rs_col_begin_zones(SiftRsColBeginZonesArgs {
                src: src.cast(),
                preds: ptr::null(),
                npreds: 0,
                zones: ptr::null(),
                nzones: 0,
                sb_lo: sb_lo as u32,
                sb_hi: sb_hi as u32,
                err: eb,
            })
        })
    };
    pub(super) col_next(src: &Source<'_> => src.as_ptr(), unit: &mut SiftColUnitC) -> u64 => {
        host_out(false, |output, err| sift_rs_col_next(src.cast(), unit, output, err)).map(u64::from)
    };
    pub(super) col_sel_all(unit: &SiftColUnitC, sel: &mut SiftColSelC) -> () => {
        call_host(|eb| sift_rs_col_sel_all(unit, sel, eb))
    };
    pub(super) col_tids(
        unit: &SiftColUnitC,
        sel: &SiftColSelC,
        tids: &mut [sift_abi::ffi::CItemPointerData],
    ) -> () => {
        if tids.len() < sel.count as usize {
            return Err(SiftError::invariant("short TID buffer"));
        }
        call_host(|eb| sift_rs_col_tids(unit, sel, tids.as_mut_ptr(), eb))
    };
    pub(super) col_unit_index<'a>(
        unit: &SiftColUnitC,
        context: &'a HostMemCtx,
    ) -> Option<&'a crate::scan::read::SiftColUnitIndexC> => {
        let _guard = sift_pg_base::pg::PgMcxtGuard::switch(context.as_ptr());
        Ok(sift_rs_col_unit_index(unit)?.as_ref())
    };
    pub(super) col_unit_index_find(ix: &crate::scan::read::SiftColUnitIndexC, sb: u64, key: u64) -> u64 => {
        Ok(u64::from(sift_rs_col_unit_index_find(ix, sb as u32, key)))
    };
    pub(super) col_leaf_windowed(col: i64, unit: &SiftColUnitC) -> u64 => {
        host_out(false, |output, err| sift_rs_col_leaf_windowed(unit, col as c_int, output, err)).map(u64::from)
    };
    pub(super) col_read(col: i64, unit: &SiftColUnitC, vec: &mut SiftColVecC) -> () => {
        sift_pg_base::host_result!(sift_rs_col_read(unit, col as c_int, ptr::null(), vec))
    };
    pub(super) col_read_rows(
        col: i64,
        unit: &SiftColUnitC,
        vec: &mut SiftColVecC,
        cx: &HostMemCtx => cx.as_ptr(),
        lo: u64,
        m: u64,
    ) -> () => {
        call_host(|eb| sift_rs_col_read_rows(unit, col as c_int, lo as u32, m as u32, vec, cx, eb))
    };
    pub(super) col_unit_filter_inline_text(
        col: i64,
        unit: &SiftColUnitC,
        c: &crate::table::col::dict::SiftColValueC,
        bits: &mut [u64] => checked_words(bits, unit.nrows)?.as_mut_ptr(),
        op: u64,
        negate: u64,
    ) -> u64 => {
        host_out(false, |output, err| {
            sift_rs_col_unit_filter_inline_text(unit, col as c_int, op as c_int, c, negate != 0, bits, output, err)
        })
        .map(u64::from)
    };
    pub(super) begin_filtered_zones(
        src: &Source<'_> => src.as_ptr(),
        preds: &[crate::core::ctest::SiftColPredC],
        zones: &[crate::core::src_zone::SiftColPruneC],
        sb_lo: u64,
        sb_hi: u64,
    ) -> () => {
        call_host(|eb| {
            sift_rs_col_begin_zones(SiftRsColBeginZonesArgs {
                src: src.cast(),
                preds: preds.as_ptr(),
                npreds: preds.len() as c_int,
                zones: zones.as_ptr(),
                nzones: zones.len() as c_int,
                sb_lo: sb_lo as u32,
                sb_hi: sb_hi as u32,
                err: eb,
            })
        })
    };
    pub(super) col_add_batches(src: &Source<'_> => src.as_ptr(), batch: &SiftColBatchC) -> () => {
        sift_pg_base::host_result!(sift_rs_col_add_batches(src, &ptr::from_ref(batch).cast_mut(), 1))
    };
    pub(super) col_row_tids(
        unit: &SiftColUnitC,
        a: &SiftSrcSelC,
        rows: &[u32],
        tids: &mut [sift_abi::ffi::CItemPointerData],
    ) -> () => {
        if tids.len() < rows.len() {
            return Err(SiftError::invariant("short row TID buffer"));
        }
        let ords = sift_rs_srcsel_ords(a, rows.as_ptr(), rows.len() as c_int)?;
        let res = sift_rs_col_row_tids(unit, ords, rows.len() as u32, tids.as_mut_ptr());
        crate::table::f2::leaf::pfree(ords.cast());
        res
    };
    pub(super) srcsel_leaf_buf(cxt: &HostMemCtx => cxt.as_ptr(), b: &mut SiftSrcLeafBufC, n: u64) -> () => {
        sift_rs_srcsel_leaf_buf(cxt, b, n as usize)
    };
    pub(super) srcsel_live(
        a: &mut SiftSrcSelC,
        cu: &mut SiftColUnitC,
        bits: &mut [core::mem::MaybeUninit<u64>] => selection_words(bits, a, cu)?.as_mut_ptr().cast(),
    ) -> () => {
        sift_rs_srcsel_live(a, cu, bits)
    };
    pub(super) srcsel_vet(
        a: &mut SiftSrcSelC,
        src: &Source<'_> => src.as_ptr(),
        cu: &mut SiftColUnitC,
        bits: &mut [u64] => selection_words(bits, a, cu)?.as_mut_ptr(),
    ) -> () => {
        sift_rs_srcsel_vet(a, src, cu, bits)
    };
    pub(super) srcsel_filter_types(
        col: i64,
        a: &mut SiftSrcSelC,
        cs: &Source<'_> => cs.as_ptr(),
        cu: &mut SiftColUnitC,
        bits: &mut [u64] => selection_words(bits, a, cu)?.as_mut_ptr(),
        typid: u64,
        astext: u64,
        types: u64,
    ) -> u64 => {
        sift_pg_base::guard::result_out(false, |out| {
            sift_rs_srcsel_filter_types(a, cs, cu, col as c_int, typid as u32, astext != 0, types as u32, bits, out)
        })
        .map(u64::from)
    };
    pub(super) srcsel_read(
        col: i64,
        a: &mut SiftSrcSelC,
        cu: &mut SiftColUnitC,
        vec: &mut SiftColVecC,
    ) -> () => {
        sift_rs_srcsel_read(a, cu, col as c_int, vec)
    };
    pub(super) f1_unit_head(
        col: i64,
        unit: &SiftColUnitC,
        ent: &mut [crate::abi::ws::SiftCHeadEntC],
        desc: bool,
    ) -> u64 => {
        sift_pg_base::guard::result_out(false, |out| {
            sift_rs_f1_unit_head(unit, col as c_int, desc, ent.len() as u32, ent.as_mut_ptr(), out)
        })
        .map(u64::from)
    };
    pub(super) unit_hist(
        part: &mut crate::dml::reader_exec::TblPartRs<'_>,
        dim: c_int,
        def: &SiftColDef => ptr::from_ref(def),
        cx: &HostMemCtx => cx.as_ptr(),
        need: &crate::abi::ws::SiftSrcRollupNeedC,
        dict: &mut SiftSrcDictC,
        hist: &mut crate::abi::ws::SiftSrcHistC,
    ) -> bool => {
        sift_pg_base::guard::result_out(false, |result| {
            sift_rs_f1_unit_hist(
                (&raw const part.unit).cast(),
                dim,
                def.cast(),
                cx,
                part.col.as_ptr(),
                part.leaf_of_col.as_ptr(),
                need,
                dict,
                hist,
                result,
            )
        })
    };
    pub(super) unit_rollup(
        part: &mut crate::dml::reader_exec::TblPartRs<'_>,
        col: c_int,
        cx: &HostMemCtx => cx.as_ptr(),
        need: &crate::abi::ws::SiftSrcRollupNeedC,
        dict: &mut [SiftSrcDictC; super::leaf::SIFT_SRC_MAX_RDIMS] => dict.as_mut_ptr(),
        rollup: &mut crate::abi::ws::SiftSrcRollupC,
    ) -> bool => {
        sift_pg_base::guard::result_out(false, |result| {
            sift_rs_f1_unit_rollup(
                (&raw const part.unit).cast(),
                col,
                cx,
                part.col.as_ptr(),
                part.leaf_of_col.as_ptr(),
                need,
                dict,
                rollup,
                result,
            )
        })
    };
    pub(super) cseg_live_rows(input_seg: &mut crate::dml::segment::Segment) -> u64 => {
        crate::seg::core_exports::cseg_live_rows(input_seg.raw())
    };
    pub(super) cseg_bulkdelete(
        seg: &mut crate::dml::segment::Segment,
        batch: &mut sift_table_f1::vac_engine::F1VacBatch,
        stats: &mut sift_pg_sys::pg::IndexBulkDeleteResult,
    ) -> u64 => {
        sift_pg_base::guard::result_out(0i64, |output| {
            sift_rs_cseg_bulkdelete(
                seg.raw(),
                (super::vac::vac_dead_has as *mut u8).cast(),
                ptr::from_mut(batch).cast(),
                ptr::from_mut(stats).cast(),
                output,
            )
        })
        .map(|out| out as u64)
    };
    pub(super) cseg_live(seg: &mut crate::dml::segment::Segment, bits: &mut [u64], u: u32) -> () => {
        let rows = unit_rows(seg, u)?;
        if bits.len() < crate::seg::net::col_nwords(rows as u32) {
            return Err(SiftError::invariant("short unit buffer"));
        }
        cseg_live_impl(seg.raw(), u, bits.as_mut_ptr())
    };
    pub(super) cseg_unit_keys(seg: &mut crate::dml::segment::Segment, keys: &mut [u64], u: u32) -> () => {
        let rows = unit_rows(seg, u)?;
        if keys.len() < rows {
            return Err(SiftError::invariant("short unit buffer"));
        }
        sift_rs_cseg_unit_keys(seg.raw(), u, keys.as_mut_ptr())
    };
    pub(super) col_track_rechain(relid: u64) -> () => sift_rs_col_track_rechain(relid as u32);
    pub(super) col_key_attr(
        heap: &HostRel => heap.as_ptr(),
        attno: i16,
        schema: &SiftColSchema => ptr::from_ref(schema),
        column: &SiftColDef,
    ) -> bool => {
        sift_pg_base::guard::result_out(false, |output| {
            sift_rs_col_key_attr(heap, attno, schema.cast(), column, output)
        })
    };
    pub(super) cseg_preagg_bytes(seg: &mut crate::dml::segment::Segment) -> u64 => {
        sift_pg_base::guard::result_out(0u64, |out| sift_rs_cseg_preagg_bytes(seg.raw(), out))
    };
    pub(super) cseg_kinds_exact(seg: &mut crate::dml::segment::Segment) -> u64 => cseg_kinds_exact_impl(seg.raw()).map(u64::from);
    pub(super) cseg_decode_unit(
        seg: &mut crate::dml::segment::Segment,
        dst: &mut SiftColBatchC => ptr::from_mut(dst),
        u: u64,
    ) -> () => {
        sift_rs_cseg_decode_unit(seg.raw(), u as u32, dst.cast(), ptr::null(), ptr::null(), ptr::null_mut())
    };
    pub(super) cseg_leaf_stats(
        col: i64,
        seg: &mut crate::dml::segment::Segment,
        acc: &mut crate::seg::SiftColLeafStatsC,
    ) -> () => {
        sift_rs_cseg_leaf_stats(seg.raw(), col as c_int, acc)
    };
    pub(super) src_def_leaf(
        i: usize,
        cols: &[SiftColDef],
        desc: &sift_abi::PgTupleDesc,
        l: &mut SiftSrcLeafC,
    ) -> () => {
        if i >= cols.len() {
            return Err(SiftError::invariant("invalid source leaf"));
        }
        sift_rs_src_def_leaf(cols.as_ptr(), i as c_int, ptr::from_ref(desc).cast_mut(), l)
    };
    pub(super) leaf_stats(
        columns: &[SiftColDef],
        stats: &[crate::seg::SiftColLeafStatsC],
        overflow: &[bool],
        nulls: &[bool],
        result: &mut crate::core::store_card::SiftSrcStatsC,
    ) -> () => {
        let count = columns.len();
        if count > stats.len().min(overflow.len()).min(nulls.len()) {
            return Err(SiftError::invariant("short leaf stats buffers"));
        }
        sift_src_leaf_stats(
            columns.as_ptr(),
            count as c_int,
            stats.as_ptr(),
            overflow.as_ptr(),
            nulls.as_ptr(),
            result,
        );
        Ok(())
    };
    pub(super) init_selection(
        selection: &mut SiftSrcSelC,
        context: &HostMemCtx => context.as_ptr(),
        relid: u64,
    ) -> () => {
        sift_srcsel_init(selection, context, relid as u32);
        Ok(())
    };
    pub(super) srcsel_read_lane(
        col: i64,
        a: &mut SiftSrcSelC,
        cu: &mut SiftColUnitC,
        l: &SiftSrcLeafC,
        buf: &SiftSrcBufC => ptr::from_ref(buf),
        dict: &mut SiftSrcDictC,
        vec: &mut SiftSrcVecC,
    ) -> () => {
        sift_rs_srcsel_read_lane(a, cu, col as c_int, l, buf.cast(), dict, vec)
    };
    pub(super) srcsel_fill(
        a: &mut SiftSrcSelC,
        l: &SiftSrcLeafC,
        v: &SiftColVecC,
        buf: &SiftSrcBufC => ptr::from_ref(buf),
        dict: &mut SiftSrcDictC,
        vec: &mut SiftSrcVecC,
    ) -> () => {
        sift_rs_srcsel_fill(a, l, v, buf.cast(), dict, vec)
    };
    pub(super) col_lane_n(col: i64, unit: &SiftColUnitC) -> u64 => {
        host_out(0u32, |output, err| sift_rs_col_lane_n(unit, col as c_int, output, err)).map(u64::from)
    };
    pub(super) srcsel_vet_needed(cu: &SiftColUnitC) -> u64 => {
        sift_pg_base::guard::result_out(false, |out| sift_rs_srcsel_vet_needed(cu, out)).map(u64::from)
    };
    pub(super) cbatch_reset(b: &mut SiftColBatchC, sb: u64) -> () => {
        sift_cbatch_reset(b, sb as u32);
        Ok(())
    };
    pub(super) cbatch_row(b: &SiftColBatchC, row: &mut crate::core::batch::SiftColRowC, r: u64) -> () => {
        sift_cbatch_row(b, r as u32, row);
        Ok(())
    };
    pub(super) col_drop_batches(src: &Source<'_> => src.as_ptr(), sb_lo: u64, sb_hi: u64) -> () => {
        sift_col_drop_batches(src, sb_lo as u32, sb_hi as u32);
        Ok(())
    };
    pub(super) f1_unit_rows(unit: &mut SiftColUnitC) -> u64 => {
        sift_pg_base::guard::result_out(-1i32, |out| sift_rs_f1_unit_rows(unit, out))
            .map(|out| i64::from(out) as u64)
    };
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
pub(super) fn version_range(seg: &mut crate::dml::segment::Segment) -> Result<VersionRange, SiftError> {
    let (mut lo, mut hi) = (0u32, 0u32);
    // SAFETY: `seg` is a live open segment.
    unsafe { sift_rs_cseg_ver_range(seg.raw(), &mut lo, &mut hi)? };
    Ok(VersionRange { low: u64::from(lo), high: u64::from(hi) })
}

pub(super) fn cube(seg: &mut crate::dml::segment::Segment, u: u64) -> Result<Option<&[u8]>, SiftError> {
    let mut len = 0u32;
    // SAFETY: `seg` is a live open segment; when non-null, `out` points to `len` readable bytes.
    let out = unsafe { cseg_cube_impl(seg.raw(), u as u32, &mut len)? };
    if out.is_null() {
        return Ok(None);
    }
    Ok(Some(unsafe { sift_pg_base::guard::opt_slice(out.cast::<u8>(), len as usize) }))
}

#[derive(Debug, Default)]
pub struct ZonePoint {
    pub found: u64,
    pub bits: u64,
}
pub(super) fn zone_point(c: i64, segs: &[&crate::dml::segment::Segment], units: u64) -> Result<ZonePoint, SiftError> {
    let (mut pt, mut ok) = (0.0f64, false);
    // SAFETY: `&crate::dml::segment::Segment` has the same representation as `*mut SiftColSegmentC` and stays live for this call.
    unsafe {
        sift_rs_col_zone_point(segs.as_ptr().cast(), segs.len() as c_int, c as c_int, units as i64, &mut pt, &mut ok)?;
    }
    Ok(ZonePoint { found: u64::from(ok), bits: pt.to_bits() })
}

#[derive(Debug, Default)]
pub struct SelectionUnit {
    pub found: u64,
    pub rows: u64,
}
pub fn selection_unit(a: &mut SiftSrcSelC, cu: &mut SiftColUnitC) -> Result<SelectionUnit, SiftError> {
    let (mut nrow, mut ok) = (0u32, false);
    // SAFETY: `a` and `cu` are live references.
    unsafe { sift_rs_srcsel_unit(a, cu, &mut nrow, &mut ok)? };
    Ok(SelectionUnit { found: u64::from(ok), rows: u64::from(nrow) })
}
