pub(crate) use crate::leaf::ops::{sift_f2e_pg_decode_keyp, sift_f2e_pg_decode_payloads, sift_f2e_pg_decode_view};
use crate::scan::layout::ScanState;
use crate::source::pred::CColView;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::{SIFT_COL_CMP_KEY_EXISTS, SIFT_COL_CMP_SHAPE};
use sift_host::SiftError;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_pg_table::col::api::SiftColSchema;
use sift_pg_table::types::CSiftF2GranCounts;
pub unsafe fn sift_f2_colview_decoded_bytes(cv: *const CColView, n: c_int, rows: *const u16, nrows: c_int) -> u64 {
    unsafe {
        if cv.is_null() {
            return 0;
        }
        let cvr = &*cv;
        let cnt = if rows.is_null() { n.max(0) as u64 } else { nrows.max(0) as u64 };
        let mut bytes = cnt;
        if cvr.kind == SIFT_CELL_INT {
            bytes += cnt * (size_of::<i64>() as u64);
        } else if cvr.kind == SIFT_CELL_F8 {
            bytes += cnt * (size_of::<f64>() as u64);
        } else if !cvr.dcode.is_null() {
            bytes += cnt * (size_of::<u32>() as u64);
        } else if !cvr.slen.is_null() {
            bytes += cnt * (size_of::<u32>() as u64);
            if !rows.is_null() {
                let rs = sift_pg_base::guard::opt_slice(rows, nrows.max(0) as usize);
                for &r in rs {
                    bytes += u64::from(*cvr.slen.add(usize::from(r)));
                }
            } else {
                let sl = sift_pg_base::guard::opt_slice(cvr.slen, n.max(0) as usize);
                for &l in sl {
                    bytes += u64::from(l);
                }
            }
        }
        bytes
    }
}
#[derive(Debug)]
pub struct SiftF2ScanDecodePredViewsArgs {
    pub s: *const sift_abi::HostF2Scan,
    pub schema: *const SiftColSchema,
    pub v: *const c_void,
    pub decided: *const bool,
    pub n: c_int,
    pub rows: *const u16,
    pub nrows: c_int,
    pub views: *mut CColView,
}
pub unsafe fn sift_f2_scan_decode_pred_views(
    SiftF2ScanDecodePredViewsArgs { s, schema, v, decided, n, rows, nrows, views }: SiftF2ScanDecodePredViewsArgs,
) -> Result<(), SiftError> {
    unsafe {
        if s.is_null() || schema.is_null() || views.is_null() {
            return Ok(());
        }
        let state = ScanState::of(s);
        let cols = (*schema).cols_ptr();
        for k in 0..state.npred.get().max(0) as usize {
            if !decided.is_null() && *decided.add(k) {
                continue;
            }
            let p = &*state.preds.get().add(k);
            let col = p.col as usize;
            if p.op == SIFT_COL_CMP_KEY_EXISTS {
                let vc = &mut *views.add(col);
                if vc.keyp.is_null() {
                    vc.keyp = sift_f2e_pg_decode_keyp(v, p.col, n)?;
                    if let Some(grans) = state.grans.get().as_mut() {
                        grans.bytes_decoded += n.max(0) as u64;
                    }
                }
                continue;
            }
            let nleaves = if p.op == SIFT_COL_CMP_SHAPE { usize::from((*cols.add(col)).lanes) } else { 1 };
            for c in col..(col + nleaves) {
                let vc = views.add(c);
                if (*vc).isnull.is_null() {
                    decode_view_and_count(
                        cols.add(c),
                        v,
                        c as i32,
                        n,
                        false,
                        rows,
                        nrows,
                        vc,
                        state.grans.get().as_mut(),
                    )?;
                }
            }
        }
        Ok(())
    }
}
unsafe fn decode_view_and_count(
    def: *const SiftColDef,
    v: *const c_void,
    leaf: c_int,
    n: c_int,
    as_dict: bool,
    rows: *const u16,
    nrows: c_int,
    vc: *mut CColView,
    grans: Option<&mut CSiftF2GranCounts>,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2e_pg_decode_view(def, v, leaf, n, as_dict, rows, nrows, vc)?;
        if let Some(grans) = grans {
            grans.bytes_decoded += sift_f2_colview_decoded_bytes(vc, n, rows, nrows);
        }
        Ok(())
    }
}
pub unsafe fn sift_f2_scan_decode_payload_views(
    s: *const sift_abi::HostF2Scan,
    schema: &SiftColSchema,
    v: *const c_void,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    views: *mut CColView,
) -> Result<(), SiftError> {
    unsafe {
        if s.is_null() || views.is_null() {
            return Ok(());
        }
        let state = ScanState::of(s);
        let cols = schema.cols_ptr();
        if state.sink.get().is_null() {
            for leaf in state.ret_leaf[..state.nret.get().max(0) as usize].iter().map(Cell::get) {
                let lu = leaf as usize;
                let vl = views.add(lu);
                if (*vl).isnull.is_null() {
                    decode_view_and_count(
                        cols.add(lu),
                        v,
                        leaf,
                        n,
                        false,
                        rows,
                        nrows,
                        vl,
                        state.grans.get().as_mut(),
                    )?;
                }
            }
        }
        if !state.sink_leaves.get().is_null() {
            for (j, &leaf) in
                sift_pg_base::guard::opt_slice(state.sink_leaves.get(), state.nsink_leaves.get().max(0) as usize)
                    .iter()
                    .enumerate()
            {
                let lu = leaf as usize;
                let vl = views.add(lu);
                if (*vl).isnull.is_null() {
                    let as_dict = if state.sink_dict.get().is_null() { false } else { *state.sink_dict.get().add(j) };
                    decode_view_and_count(
                        cols.add(lu),
                        v,
                        leaf,
                        n,
                        as_dict,
                        rows,
                        nrows,
                        vl,
                        state.grans.get().as_mut(),
                    )?;
                }
                let has_path = !(*cols.add(lu)).path_bytes().is_empty();
                if has_path && (*vl).xpay.is_null() {
                    sift_f2e_pg_decode_payloads(v, leaf, vl)?;
                }
            }
        }
        Ok(())
    }
}
