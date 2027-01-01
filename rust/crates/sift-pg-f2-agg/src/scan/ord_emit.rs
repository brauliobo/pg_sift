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
pub(crate) unsafe fn ord_emit_row_impl(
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
            return sift_f2as_pg_ord_form_tuple(
                &*scan.as_ptr().cast(),
                ordered,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                tid,
                maybe,
                false,
            );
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
                slab_get.cast(),
                vals.as_mut_ptr(),
                nulls.as_mut_ptr(),
                tid,
                maybe,
                true,
            );
        }
        let o = o_raw;
        let ret_arr = core::ptr::from_ref(o_raw).cast::<u8>().add(OFF_ORDROW_RET).cast::<u64>();
        for j in 0..nret {
            let slot = ordered.ret_slot[j];
            if slot >= 0 {
                let att = (state.ret_att[j].get() - 1) as usize;
                vals[att] = *ret_arr.add(slot as usize);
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
            let byref = ordered.byref_leaves.as_ptr();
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
                for k in 0..nbyref {
                    chunks[k] = (*byref.add(k)) + 1;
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
            let views = alloc_typed_in::<CColView>(ordered.rowcx, schema.ncols_raw().max(1) as usize, true)?;
            let r16 = o.row_idx as u16;
            let nrows = c_int::from((*mat_lg).gd.nrows);
            for &lf in sift_pg_base::guard::opt_slice(byref, nbyref) {
                let col = schema.cols_ptr().add(lf as usize);
                *views.add(lf as usize) =
                    decode_column(&*col.cast(), &*mat_v.cast(), lf, nrows, false, Some(core::slice::from_ref(&r16)));
                let path = (*col).path;
                if !path.is_null() && *path != 0 && (*views.add(lf as usize)).xpay.is_null() {
                    sift_f2_decode_payloads(&*mat_v.cast(), lf, &mut *views.add(lf as usize));
                }
            }
            if !cd_map.is_null() {
                call_eb(|eb| {
                    sift_f2as_pg_cdi_map_patch(
                        cd_map,
                        ptr::from_ref(schema).cast(),
                        g,
                        views,
                        nrows,
                        ordered.rowcx,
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
                        schema.cols_ptr().add(lf).cast(),
                        views.add(lf),
                        o.row_idx as c_int,
                        &mut vals[att],
                        state.itupdesc.get().cast(),
                        att as c_int,
                        eb,
                    )
                })?;
                nulls[att] = !ok;
            }
        }
        sift_f2as_pg_ord_form_tuple(
            &*scan.as_ptr().cast(),
            ordered,
            ptr::null_mut(),
            vals.as_ptr(),
            nulls.as_ptr(),
            tid,
            maybe,
            false,
        )
    }
}
pub(crate) unsafe fn scan_sort_end_impl(state: &ScanState) -> Result<(), SiftError> {
    unsafe {
        if let Some(ordered) = state.ord.get().cast::<OrderedScan>().as_mut() {
            ord_end_slabs_impl(ordered)?;
        }
        if !state.sort.get().is_null() {
            call_eb(|eb| sift_f2as_pg_scan_sort_end_pg(state.sort.get(), state.put.get(), state.get.get(), eb))?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn scan_sort_put_impl(
    state: &ScanState,
    schema: &sift_pg_f2_storage::storage::abi::structs::CSiftColSchema,
    tid: u64,
    maybe: bool,
    views: Option<&[CColView]>,
    r: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let key = (tid << 1) | u64::from(maybe);
        if state.sort.get().is_null()
            && state.nret.get() == 0
            && sift_pg_agg_exec::f2_bridge_stream::sift_f2_stream_put(state.host().as_ptr().cast(), key)
        {
            return Ok(());
        }
        if state.sort.get().is_null() {
            call_eb(|eb| sift_f2as_pg_scan_sort_drain_begin(state.host().as_ptr().cast(), eb))?;
        }
        sift_f2as_pg_scan_sort_put_row(state, schema, key, views.map_or(ptr::null(), <[_]>::as_ptr), r)
    }
}
pub(crate) unsafe fn ord_sorted_gettuple_impl(scan: &HostF2Scan, dir: c_int) -> Result<bool, SiftError> {
    unsafe {
        let state = scan_state(&*scan.as_ptr().cast());
        let fwd = (dir > 0) == (*state.ord.get().cast::<OrderedScan>()).sort_forward;
        let mut t = 0u64;
        if !call_eb(|eb| {
            crate::leaf::pg::sift_f2as_pg_tuplesort_get_tid(state.sort.get(), state.get.get().cast(), fwd, &mut t, eb)
        })? {
            return Ok(false);
        }
        call_eb(|eb| sift_f2as_pg_scan_emit_tid(scan.as_ptr().cast(), state.host().as_ptr().cast(), t, eb))?;
        Ok(true)
    }
}
