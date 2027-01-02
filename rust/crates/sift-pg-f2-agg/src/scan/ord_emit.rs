use super::layout::{OrderedScan, ScanState, scan_state};
use crate::common::call_eb;
use crate::consts::OFF_ORDROW_RET;
use crate::leaf::pg::{
    sift_f2as_pg_cdi_map_patch, sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open, sift_f2as_pg_ord_form_tuple,
    sift_f2as_pg_scan_emit_tid, sift_f2as_pg_scan_sort_drain_begin, sift_f2as_pg_scan_sort_end_pg,
    sift_f2as_pg_scan_sort_put_row, sift_f2as_pg_view_datum_idx,
};
use crate::scan::ord_cursor::{COrdRow, ord_cur_granule};
use crate::scan::ord_exec::ord_end_slabs_impl;
use crate::source::pred::CColView;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostF2Scan;
use sift_host::SiftError;
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_pg_f2_storage::storage::root::view::{decode_column, sift_f2_decode_payloads};
use sift_pg_sys::pg::IndexScanDescData;
pub(crate) fn ord_emit_row_impl(
    scan: &HostF2Scan,
    ordered: &mut OrderedScan,
    idx: usize,
    o_raw: &COrdRow,
    tid: u64,
    maybe: bool,
) -> Result<(), SiftError> {
    unsafe {
        let index_scan = &*scan.as_ptr().cast::<IndexScanDescData>();
        if !index_scan.xs_want_itup {
            return sift_f2as_pg_ord_form_tuple(&*scan.as_ptr().cast(), ordered, None, &[], &[], tid, maybe, false);
        }
        let state = ScanState::of(&*ordered.s.cast());
        let nret = state.nret.get().max(0) as usize;
        let mut vals = [0u64; 32];
        let mut nulls = [true; 32];
        let (slab_sort, slab_get) = {
            let cursor = &ordered.cursors()[idx];
            (cursor.slab_sort, cursor.slab_get)
        };
        if !slab_sort.is_null() {
            return sift_f2as_pg_ord_form_tuple(
                &*scan.as_ptr().cast(),
                ordered,
                slab_get.cast::<sift_abi::HostSlot>().as_ref(),
                &vals,
                &nulls,
                tid,
                maybe,
                true,
            );
        }
        let o = o_raw;
        let ret_off = OFF_ORDROW_RET / core::mem::size_of::<u64>();
        let row_u64 =
            sift_pg_base::guard::opt_slice(core::ptr::from_ref(o_raw).cast::<u64>(), ret_off + ordered.ret_slot.len());
        for j in 0..nret {
            let slot = ordered.ret_slot[j];
            if slot >= 0 {
                let att = (state.ret_att[j].get() - 1) as usize;
                vals[att] = row_u64[ret_off + slot as usize];
                nulls[att] = ((o.retnull >> j) & 1) != 0;
            }
        }
        if !ordered.itup_ok {
            let (pin_ptr, g, cd_map) = {
                let cursor = &ordered.cursors()[idx];
                (cursor.pin, ord_cur_granule(cursor, cursor.win.gi), cursor.pcx_pp.cd_map)
            };
            let pin = &*pin_ptr;
            let pgen = (*pin.part_ptr()).hdr().part_gen;
            let nbyref = ordered.nbyref_leaves.max(0) as usize;
            let byref = &ordered.byref_leaves[..nbyref];
            let mat_lg = &raw mut ordered.mat_lg;
            let mat_v = (&raw mut ordered.mat_v).cast();
            if !ordered.mat_valid || ordered.mat_part_gen != pgen || ordered.mat_g != g {
                host_mcxt_reset(ordered.mat_cx)?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ordered.mat_cx);
                call_eb(|eb| {
                    sift_f2as_pg_lazy_gran_open(
                        ordered.rel.cast(),
                        pin.part_ptr(),
                        g,
                        &pin.granules()[g as usize],
                        mat_lg,
                        mat_v,
                        eb,
                    );
                })?;
                let mut chunks = [0i32; 32];
                for (dst, &lf) in chunks.iter_mut().zip(byref) {
                    *dst = lf + 1;
                }
                call_eb(|eb| {
                    sift_f2as_pg_lazy_gran_load(ordered.rel.cast(), mat_lg, chunks.as_ptr(), nbyref as c_int, eb);
                })?;
                ordered.mat_part_gen = pgen;
                ordered.mat_g = g;
                ordered.mat_valid = true;
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ordered.rowcx);
            let schema = &*ordered.schema;
            let cols = schema.cols();
            let views = alloc_typed_in::<CColView>(ordered.rowcx, cols.len().max(1), true)?;
            let views_sl = sift_pg_base::guard::opt_slice_mut(views, cols.len());
            let r16 = o.row_idx as u16;
            let nrows = c_int::from((*mat_lg).gd.nrows);
            for &lf in byref {
                let col = &cols[lf as usize];
                let view = &mut views_sl[lf as usize];
                *view = decode_column(
                    &*ptr::from_ref(col).cast(),
                    &*mat_v.cast(),
                    lf,
                    nrows,
                    false,
                    Some(core::slice::from_ref(&r16)),
                );
                if !col.path.is_null() && *col.path != 0 && view.xpay.is_null() {
                    sift_f2_decode_payloads(&*mat_v.cast(), lf, view);
                }
            }
            if !cd_map.is_null() {
                call_eb(|eb| {
                    sift_f2as_pg_cdi_map_patch(
                        &*cd_map,
                        &*ptr::from_ref(schema).cast(),
                        g,
                        sift_pg_base::guard::opt_slice_mut(views, schema.ncols_raw().max(0) as usize),
                        nrows,
                        ordered.rowcx.as_mut(),
                        eb,
                    );
                })?;
            }
            for j in 0..nret {
                if ordered.ret_slot[j] >= 0 {
                    continue;
                }
                let lf = state.ret_leaf[j].get() as usize;
                let att = (state.ret_att[j].get() - 1) as usize;
                let ok = call_eb(|eb| {
                    sift_f2as_pg_view_datum_idx(
                        &cols[lf],
                        &views_sl[lf],
                        o.row_idx as c_int,
                        &mut vals[att],
                        &*state.itupdesc.get().cast(),
                        att as c_int,
                        eb,
                    )
                })?;
                nulls[att] = !ok;
            }
        }
        sift_f2as_pg_ord_form_tuple(&*scan.as_ptr().cast(), ordered, None, &vals, &nulls, tid, maybe, false)
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) scan_sort_end_impl(state: &ScanState) -> Result<(), SiftError> => {
        if let Some(ordered) = state.ord.get().cast::<OrderedScan>().as_mut() {
            ord_end_slabs_impl(ordered)?;
        }
        if !state.sort.get().is_null() {
            call_eb(|eb| sift_f2as_pg_scan_sort_end_pg(&mut *state.sort.get(), state.put.get().cast::<u8>().as_mut(), state.get.get().cast::<u8>().as_mut(), eb))?;
        }
        Ok(())
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) scan_sort_put_impl(state: &ScanState, schema: &sift_pg_f2_storage::storage::abi::structs::CSiftColSchema, tid: u64, maybe: bool, views: Option<&[CColView]>, r: c_int,) -> Result<(), SiftError> => {
        let key = (tid << 1) | u64::from(maybe);
        if state.sort.get().is_null()
            && state.nret.get() == 0
            && sift_pg_agg_exec::f2_bridge_stream::sift_f2_stream_put(state.host().as_ptr().cast(), key)?
        {
            return Ok(());
        }
        if state.sort.get().is_null() {
            call_eb(|eb| sift_f2as_pg_scan_sort_drain_begin(&mut *state.host().as_ptr(), eb))?;
        }
        sift_f2as_pg_scan_sort_put_row(state, schema, key, views.unwrap_or(&[]), r)
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) ord_sorted_gettuple_impl(scan: &HostF2Scan, dir: c_int) -> Result<bool, SiftError> => {
        let state = scan_state(&*scan.as_ptr().cast());
        let fwd = (dir > 0) == (*state.ord.get().cast::<OrderedScan>()).sort_forward;
        let mut t = 0u64;
        if !call_eb(|eb| {
            crate::leaf::pg::sift_f2as_pg_tuplesort_get_tid(&mut *state.sort.get(), &mut *state.get.get().cast(), fwd, &mut t, eb)
        })? {
            return Ok(false);
        }
        call_eb(|eb| sift_f2as_pg_scan_emit_tid(&*scan.as_ptr().cast(), &mut *state.host().as_ptr(), t, eb))?;
        Ok(true)
    };
}
