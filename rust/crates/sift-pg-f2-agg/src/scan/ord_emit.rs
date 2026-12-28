use super::layout::{OrderedCursor, OrderedScan, ScanState};
use crate::common::{err_failed, host_alloc_in, sift_host_pg_mcxt_reset};
use crate::consts::OFF_ORDROW_RET;
use crate::leaf::pg::{
    SiftF2asPgOrdFormTupleArgs, sift_f2as_pg_cdi_map_patch, sift_f2as_pg_lazy_gran_load,
    sift_f2as_pg_lazy_gran_open, sift_f2as_pg_ord_form_tuple, sift_f2as_pg_scan_emit_tid,
    sift_f2as_pg_scan_sort_drain_begin, sift_f2as_pg_scan_sort_end_pg,
    sift_f2as_pg_scan_sort_put_row, sift_f2as_pg_view_datum_idx, sift_r3_pg_mcxt_switch,
};
use crate::scan::layout::IndexScanPrefix;
use crate::scan::ord_cursor::{COrdRow, ord_cur_granule};
use crate::scan::ord_exec::ord_end_slabs_impl;
use crate::source::pred::CColView;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostF2Scan, SiftErrBuf};
use sift_pg_f2_storage::storage::root::view::{sift_f2_decode_payloads, sift_f2_decode_view};
pub(crate) unsafe fn ord_emit_row_impl(
    scan: *mut HostF2Scan,
    os: *mut c_void,
    c: *mut c_void,
    o_raw: *const c_void,
    tid: u64,
    maybe: bool,
    err: *mut SiftErrBuf,
) {
    let index_scan = scan.cast::<IndexScanPrefix>();
    let cursor = c.cast::<OrderedCursor>();
    let ordered = os.cast::<OrderedScan>();
    unsafe {
        let want_itup = (*index_scan).want_itup;
        if !want_itup {
            sift_f2as_pg_ord_form_tuple(SiftF2asPgOrdFormTupleArgs {
                scan: scan.cast(),
                os,
                c,
                vals_in: ptr::null(),
                nulls_in: ptr::null(),
                tid,
                maybe,
                from_slab: false,
                err: &mut *err,
            });
            return;
        }
        let s = (*ordered).s;
        let state = s.cast::<ScanState>();
        let nret = (*state).nret.max(0) as usize;
        let mut vals = [0u64; 32];
        let mut nulls = [true; 32];
        let slab_sort = (*cursor).slab_sort;
        if !slab_sort.is_null() {
            sift_f2as_pg_ord_form_tuple(SiftF2asPgOrdFormTupleArgs {
                scan: scan.cast(),
                os,
                c,
                vals_in: vals.as_mut_ptr(),
                nulls_in: nulls.as_mut_ptr(),
                tid,
                maybe,
                from_slab: true,
                err: &mut *err,
            });
            return;
        }
        let o = &*o_raw.cast::<COrdRow>();
        let ret_arr = o_raw.cast::<u8>().add(OFF_ORDROW_RET).cast::<u64>();
        for j in 0..nret {
            let slot = (*ordered).ret_slot[j];
            if slot >= 0 {
                let att = (((*state).ret_att[j]) - 1) as usize;
                vals[att] = *ret_arr.add(slot as usize);
                nulls[att] = ((o.retnull >> j) & 1) != 0;
            }
        }
        let itup_ok = (*ordered).itup_ok;
        if !itup_ok {
            let pin = { &*(*cursor).pin };
            let g = ord_cur_granule(&*cursor, (*cursor).win.gi);
            let (pgen, rel, mat_valid, mat_pgen) = (
                (*pin.part).hdr.part_gen,
                (*ordered).rel,
                (*ordered).mat_valid,
                (*ordered).mat_part_gen,
            );
            let mat_g = (*ordered).mat_g;
            let nbyref = (*ordered).nbyref_leaves.max(0) as usize;
            let (byref, mat_lg, mat_v) = (
                (&raw mut (*ordered).byref_leaves).cast::<c_int>(),
                (&raw mut (*ordered).mat_lg),
                (&raw mut (*ordered).mat_v).cast(),
            );
            if !mat_valid || mat_pgen != pgen || mat_g != g {
                let mcx = (*ordered).mat_cx;
                sift_host_pg_mcxt_reset(mcx, err);
                return_on_error!(err);
                let old = sift_r3_pg_mcxt_switch(mcx);
                sift_f2as_pg_lazy_gran_open(
                    rel.cast(),
                    pin.part,
                    g,
                    pin.gdir.add(g as usize),
                    mat_lg,
                    mat_v,
                    err,
                );
                let mut chunks = [0i32; 32];
                for k in 0..nbyref {
                    chunks[k] = (*byref.add(k)) + 1;
                }
                if !err_failed(err) {
                    sift_f2as_pg_lazy_gran_load(
                        rel.cast(),
                        mat_lg,
                        chunks.as_ptr(),
                        nbyref as c_int,
                        err,
                    );
                }
                sift_r3_pg_mcxt_switch(old);
                return_on_error!(err);
                (*ordered).mat_part_gen = pgen;
                (*ordered).mat_g = g;
                (*ordered).mat_valid = true;
            }
            let rowcx = (*ordered).rowcx;
            let old = sift_r3_pg_mcxt_switch(rowcx);
            let schema = { &*(*ordered).schema };
            let views = host_alloc_in(
                rowcx,
                (schema.ncols.max(1) as usize) * size_of::<CColView>(),
                8,
                true,
            )
            .cast::<CColView>();
            let r16 = o.row_idx as u16;
            let nrows = c_int::from((*mat_lg).gd.nrows);
            for &lf in sift_pg_base::guard::opt_slice(byref, nbyref) {
                let col = schema.cols.add(lf as usize);
                let v = sift_f2_decode_view(col.cast(), mat_v.cast(), lf, nrows, false, &r16, 1);
                *views.add(lf as usize) = v;
                let path = (*col).path;
                if !path.is_null() && *path != 0 && (*views.add(lf as usize)).xpay.is_null() {
                    sift_f2_decode_payloads(mat_v.cast(), lf, views.add(lf as usize));
                }
            }
            let cd_map = (*cursor).pcx_pp.cd_map;
            if !cd_map.is_null() {
                sift_f2as_pg_cdi_map_patch(
                    cd_map,
                    ptr::from_ref(schema).cast(),
                    g,
                    views,
                    nrows,
                    rowcx,
                    &mut *err,
                );
            }
            let itupdesc = (*state).itupdesc;
            for j in 0..nret {
                if err_failed(err) {
                    break;
                }
                if (*ordered).ret_slot[j] >= 0 {
                    continue;
                }
                let lf = ((*state).ret_leaf[j]) as usize;
                let att = (((*state).ret_att[j]) - 1) as usize;
                let ok = sift_f2as_pg_view_datum_idx(
                    schema.cols.add(lf).cast(),
                    views.add(lf),
                    o.row_idx as c_int,
                    &mut vals[att],
                    itupdesc.cast(),
                    att as c_int,
                    &mut *err,
                );
                nulls[att] = !ok;
            }
            sift_r3_pg_mcxt_switch(old);
            return_on_error!(err);
        }
        sift_f2as_pg_ord_form_tuple(SiftF2asPgOrdFormTupleArgs {
            scan: scan.cast(),
            os,
            c,
            vals_in: vals.as_ptr(),
            nulls_in: nulls.as_ptr(),
            tid,
            maybe,
            from_slab: false,
            err: &mut *err,
        });
    }
}
pub(crate) unsafe fn scan_sort_end_impl(s: *mut c_void, err: *mut SiftErrBuf) {
    unsafe {
        let state = s.cast::<ScanState>();
        let os = (*state).ord;
        if !os.is_null() {
            ord_end_slabs_impl(os, err);
        }
        return_on_error!(err);
        let sort_ptr = (*state).sort;
        if !sort_ptr.is_null() {
            let put = (*state).put;
            let get = (*state).get;
            sift_f2as_pg_scan_sort_end_pg(sort_ptr, put, get, &mut *err);
        }
    }
}
pub(crate) unsafe fn scan_sort_put_impl(
    s: *mut c_void,
    schema: *const sift_abi::handles::SiftColSchema,
    tid: u64,
    maybe: bool,
    views: *const c_void,
    r: c_int,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let state = s.cast::<ScanState>();
        let key = (tid << 1) | u64::from(maybe);
        let sort_ptr = (*state).sort;
        let nret = (*state).nret;
        if sort_ptr.is_null()
            && nret == 0
            && sift_pg_agg_exec::f2_bridge_stream::sift_f2_stream_put(s.cast(), key)
        {
            return;
        }
        if sort_ptr.is_null() {
            sift_f2as_pg_scan_sort_drain_begin(s, &mut *err);
            return_on_error!(err);
        }
        sift_f2as_pg_scan_sort_put_row(s, schema, key, views, r, &mut *err);
    }
}
pub(crate) unsafe fn ord_sorted_gettuple_impl(
    scan: *mut HostF2Scan,
    dir: c_int,
    err: &mut SiftErrBuf,
) -> bool {
    let index_scan = scan.cast::<IndexScanPrefix>();
    let s = unsafe { (*index_scan).opaque };
    let state = s.cast::<ScanState>();
    let os = unsafe { (*state).ord };
    let sort_fwd = unsafe { (*os.cast::<OrderedScan>()).sort_forward };
    let fwd = (dir > 0) == sort_fwd;
    let sort_ptr = unsafe { (*state).sort };
    let get = unsafe { (*state).get };
    let mut t = 0u64;
    if !unsafe { crate::leaf::pg::sift_f2as_pg_tuplesort_get_tid(sort_ptr, get, fwd, &mut t, err) }
        || err_failed(err)
    {
        return false;
    }
    unsafe { sift_f2as_pg_scan_emit_tid(scan.cast(), s, t, err) };
    !err_failed(err)
}
