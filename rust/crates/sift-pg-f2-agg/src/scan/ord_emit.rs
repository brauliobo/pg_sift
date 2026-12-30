use super::layout::{OrderedCursor, OrderedScan, ScanState};
use crate::common::{call_eb, host_alloc_in, sift_host_pg_mcxt_reset};
use crate::consts::OFF_ORDROW_RET;
use crate::leaf::pg::{
    sift_f2as_pg_cdi_map_patch, sift_f2as_pg_lazy_gran_load, sift_f2as_pg_lazy_gran_open,
    sift_f2as_pg_ord_form_tuple, sift_f2as_pg_scan_emit_tid, sift_f2as_pg_scan_sort_drain_begin,
    sift_f2as_pg_scan_sort_end_pg, sift_f2as_pg_scan_sort_put_row, sift_f2as_pg_view_datum_idx,
};
use crate::scan::layout::IndexScanPrefix;
use crate::scan::ord_cursor::{COrdRow, ord_cur_granule};
use crate::scan::ord_exec::ord_end_slabs_impl;
use crate::source::pred::CColView;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostF2Scan;
use sift_host::SiftError;
use sift_pg_f2_storage::storage::root::view::{sift_f2_decode_payloads, sift_f2_decode_view};
pub(crate) unsafe fn ord_emit_row_impl(
    scan: *mut HostF2Scan,
    os: *mut c_void,
    c: *mut c_void,
    o_raw: *const c_void,
    tid: u64,
    maybe: bool,
) -> Result<(), SiftError> {
    unsafe {
        let index_scan = &*scan.cast::<IndexScanPrefix>();
        if !index_scan.want_itup {
            return call_eb(|eb| {
                sift_f2as_pg_ord_form_tuple(
                    scan.cast(),
                    os,
                    c,
                    ptr::null(),
                    ptr::null(),
                    tid,
                    maybe,
                    false,
                    &mut *eb,
                );
            });
        }
        let cursor = &*c.cast::<OrderedCursor>();
        let ordered = &mut *os.cast::<OrderedScan>();
        let state = &*ordered.s.cast::<ScanState>();
        let nret = state.nret.max(0) as usize;
        let mut vals = [0u64; 32];
        let mut nulls = [true; 32];
        if !cursor.slab_sort.is_null() {
            return call_eb(|eb| {
                sift_f2as_pg_ord_form_tuple(
                    scan.cast(),
                    os,
                    c,
                    vals.as_mut_ptr(),
                    nulls.as_mut_ptr(),
                    tid,
                    maybe,
                    true,
                    &mut *eb,
                );
            });
        }
        let o = &*o_raw.cast::<COrdRow>();
        let ret_arr = o_raw.cast::<u8>().add(OFF_ORDROW_RET).cast::<u64>();
        for j in 0..nret {
            let slot = ordered.ret_slot[j];
            if slot >= 0 {
                let att = (state.ret_att[j] - 1) as usize;
                vals[att] = *ret_arr.add(slot as usize);
                nulls[att] = ((o.retnull >> j) & 1) != 0;
            }
        }
        if !ordered.itup_ok {
            let pin = &*cursor.pin;
            let g = ord_cur_granule(cursor, cursor.win.gi);
            let pgen = (*pin.part).hdr.part_gen;
            let nbyref = ordered.nbyref_leaves.max(0) as usize;
            let byref = ordered.byref_leaves.as_ptr();
            let mat_lg = &raw mut ordered.mat_lg;
            let mat_v = (&raw mut ordered.mat_v).cast();
            if !ordered.mat_valid || ordered.mat_part_gen != pgen || ordered.mat_g != g {
                sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(ordered.mat_cx, eb))?;
                let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ordered.mat_cx);
                call_eb(|eb| {
                    sift_f2as_pg_lazy_gran_open(
                        ordered.rel.cast(),
                        pin.part,
                        g,
                        pin.gdir.add(g as usize),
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
                    sift_f2as_pg_lazy_gran_load(
                        ordered.rel.cast(),
                        mat_lg,
                        chunks.as_ptr(),
                        nbyref as c_int,
                        eb,
                    );
                })?;
                ordered.mat_part_gen = pgen;
                ordered.mat_g = g;
                ordered.mat_valid = true;
            }
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ordered.rowcx);
            let schema = &*ordered.schema;
            let views = host_alloc_in(
                ordered.rowcx,
                (schema.ncols.max(1) as usize) * size_of::<CColView>(),
                8,
                true,
            )
            .cast::<CColView>();
            let r16 = o.row_idx as u16;
            let nrows = c_int::from((*mat_lg).gd.nrows);
            for &lf in sift_pg_base::guard::opt_slice(byref, nbyref) {
                let col = schema.cols.add(lf as usize);
                *views.add(lf as usize) =
                    sift_f2_decode_view(col.cast(), mat_v.cast(), lf, nrows, false, &r16, 1);
                let path = (*col).path;
                if !path.is_null() && *path != 0 && (*views.add(lf as usize)).xpay.is_null() {
                    sift_f2_decode_payloads(mat_v.cast(), lf, views.add(lf as usize));
                }
            }
            let cd_map = cursor.pcx_pp.cd_map;
            if !cd_map.is_null() {
                call_eb(|eb| {
                    sift_f2as_pg_cdi_map_patch(
                        cd_map,
                        ptr::from_ref(schema).cast(),
                        g,
                        views,
                        nrows,
                        ordered.rowcx,
                        &mut *eb,
                    );
                })?;
            }
            for j in 0..nret {
                if ordered.ret_slot[j] >= 0 {
                    continue;
                }
                let lf = state.ret_leaf[j] as usize;
                let att = (state.ret_att[j] - 1) as usize;
                let ok = call_eb(|eb| {
                    sift_f2as_pg_view_datum_idx(
                        schema.cols.add(lf).cast(),
                        views.add(lf),
                        o.row_idx as c_int,
                        &mut vals[att],
                        state.itupdesc.cast(),
                        att as c_int,
                        &mut *eb,
                    )
                })?;
                nulls[att] = !ok;
            }
        }
        call_eb(|eb| {
            sift_f2as_pg_ord_form_tuple(
                scan.cast(),
                os,
                c,
                vals.as_ptr(),
                nulls.as_ptr(),
                tid,
                maybe,
                false,
                &mut *eb,
            );
        })
    }
}
pub(crate) unsafe fn scan_sort_end_impl(s: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let state = &*s.cast::<ScanState>();
        if !state.ord.is_null() {
            ord_end_slabs_impl(state.ord)?;
        }
        if !state.sort.is_null() {
            call_eb(|eb| {
                sift_f2as_pg_scan_sort_end_pg(state.sort, state.put, state.get, &mut *eb)
            })?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn scan_sort_put_impl(
    s: *mut c_void,
    schema: *const sift_abi::handles::SiftColSchema,
    tid: u64,
    maybe: bool,
    views: *const c_void,
    r: c_int,
) -> Result<(), SiftError> {
    unsafe {
        let state = &*s.cast::<ScanState>();
        let key = (tid << 1) | u64::from(maybe);
        if state.sort.is_null()
            && state.nret == 0
            && sift_pg_agg_exec::f2_bridge_stream::sift_f2_stream_put(s.cast(), key)
        {
            return Ok(());
        }
        if state.sort.is_null() {
            call_eb(|eb| sift_f2as_pg_scan_sort_drain_begin(s, &mut *eb))?;
        }
        call_eb(|eb| sift_f2as_pg_scan_sort_put_row(s, schema, key, views, r, &mut *eb))
    }
}
pub(crate) unsafe fn ord_sorted_gettuple_impl(
    scan: *mut HostF2Scan,
    dir: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let s = (*scan.cast::<IndexScanPrefix>()).opaque;
        let state = &*s.cast::<ScanState>();
        let fwd = (dir > 0) == (*state.ord.cast::<OrderedScan>()).sort_forward;
        let mut t = 0u64;
        if !call_eb(|eb| {
            crate::leaf::pg::sift_f2as_pg_tuplesort_get_tid(state.sort, state.get, fwd, &mut t, eb)
        })? {
            return Ok(false);
        }
        call_eb(|eb| sift_f2as_pg_scan_emit_tid(scan.cast(), s, t, eb))?;
        Ok(true)
    }
}
