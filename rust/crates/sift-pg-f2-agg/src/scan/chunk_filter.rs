pub(crate) use crate::leaf::ops::{
    SiftF2ePgDecodeViewArgs, sift_f2e_pg_decode_keyp, sift_f2e_pg_decode_payloads,
    sift_f2e_pg_decode_view, sift_f2e_pg_f2scan_decode_view,
};
use crate::source::pred::CColView;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::slice;
use sift_abi::SiftErrBuf;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::{SIFT_COL_CMP_KEY_EXISTS, SIFT_COL_CMP_SHAPE};
use sift_pg_f2_storage::consts::{SIFT_CFILT_ALL_FALSE, SIFT_CFILT_BITS, SIFT_CFILT_UNSUPPORTED};
use sift_pg_f2_storage::storage::abi::consts::SIFT_CFILT_WORDS;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColPred};
use sift_pg_table::col::api::SiftColSchema;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2ScanDecodeView {
    pub preds: *const SiftColPred,
    pub npreds: c_int,
    pub has_sink: bool,
    pub nret: c_int,
    pub ret_leaf: *const c_int,
    pub sink_leaves: *const c_int,
    pub nsink_leaves: c_int,
    pub sink_dict: *const bool,
    pub bytes_decoded: *mut u64,
}
#[derive(Debug)]
pub struct SiftF2CfiltApplyResArgs {
    pub res: u32,
    pub mask: *mut u64,
    pub recheck: *const u64,
    pub has_recheck: bool,
    pub nrows: u32,
    pub active: *mut u64,
    pub nactive: *mut u32,
    pub decided: *mut bool,
}
pub unsafe fn sift_f2_cfilt_apply_res(
    SiftF2CfiltApplyResArgs {
        res,
        mask,
        recheck,
        has_recheck,
        nrows,
        active,
        nactive,
        decided,
    }: SiftF2CfiltApplyResArgs,
) -> bool {
    unsafe {
        if res == SIFT_CFILT_UNSUPPORTED as u32 {
            return false;
        }
        if res == SIFT_CFILT_ALL_FALSE as u32 {
            core::ptr::write_bytes(active, 0, SIFT_CFILT_WORDS);
            *nactive = 0;
            *decided = true;
            return true;
        }
        if res == SIFT_CFILT_BITS as u32 {
            let nw = (nrows as usize).div_ceil(64);
            let (act_sl, msk_sl) = (
                slice::from_raw_parts_mut(active, nw),
                slice::from_raw_parts_mut(mask, nw),
            );
            let mut count = 0u32;
            if has_recheck && !recheck.is_null() {
                let rc_sl = slice::from_raw_parts(recheck, nw);
                let mut any_rc = 0u64;
                for w in 0..nw {
                    msk_sl[w] |= rc_sl[w];
                    act_sl[w] &= msk_sl[w];
                    if w + 1 == nw && (nrows & 63) != 0 {
                        act_sl[w] &= (1u64 << (nrows & 63)) - 1;
                    }
                    count += act_sl[w].count_ones();
                    any_rc |= act_sl[w] & rc_sl[w];
                }
                *nactive = count;
                *decided = count == 0 || any_rc == 0;
            } else {
                for w in 0..nw {
                    act_sl[w] &= msk_sl[w];
                    if w + 1 == nw && (nrows & 63) != 0 {
                        act_sl[w] &= (1u64 << (nrows & 63)) - 1;
                    }
                    count += act_sl[w].count_ones();
                }
                *nactive = count;
                *decided = true;
            }
            return true;
        }
        *decided = true;
        true
    }
}
pub unsafe fn sift_f2_colview_decoded_bytes(
    cv: *const CColView,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
) -> u64 {
    unsafe {
        if cv.is_null() {
            return 0;
        }
        let cvr = &*cv;
        let cnt = if rows.is_null() {
            n.max(0) as u64
        } else {
            nrows.max(0) as u64
        };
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
                let rs = slice::from_raw_parts(rows, nrows.max(0) as usize);
                for &r in rs {
                    bytes += u64::from(*cvr.slen.add(usize::from(r)));
                }
            } else {
                let sl = slice::from_raw_parts(cvr.slen, n.max(0) as usize);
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
    SiftF2ScanDecodePredViewsArgs {
        s,
        schema,
        v,
        decided,
        n,
        rows,
        nrows,
        views,
    }: SiftF2ScanDecodePredViewsArgs,
) {
    unsafe {
        if s.is_null() || schema.is_null() || views.is_null() {
            return;
        }
        let dv = load_decode_view(s);
        let cols = (*schema).cols;
        for k in 0..dv.npreds.max(0) as usize {
            if !decided.is_null() && *decided.add(k) {
                continue;
            }
            let p = &*dv.preds.add(k);
            let col = p.col as usize;
            if p.op == SIFT_COL_CMP_KEY_EXISTS {
                let vc = &mut *views.add(col);
                if vc.keyp.is_null() {
                    vc.keyp = sift_f2e_pg_decode_keyp(
                        v,
                        p.col,
                        n,
                        SiftErrBuf::uninit_header().as_mut_ptr(),
                    );
                    if !dv.bytes_decoded.is_null() {
                        *dv.bytes_decoded += n.max(0) as u64;
                    }
                }
                continue;
            }
            let nleaves = if p.op == SIFT_COL_CMP_SHAPE {
                usize::from((*cols.add(col)).lanes)
            } else {
                1
            };
            for c in col..(col + nleaves) {
                let vc = views.add(c);
                if (*vc).isnull.is_null() {
                    decode_view_and_count(DecodeViewAndCountArgs {
                        def: cols.add(c),
                        v,
                        leaf: c as i32,
                        n,
                        as_dict: false,
                        rows,
                        nrows,
                        vc,
                        bytes_decoded: dv.bytes_decoded,
                    });
                }
            }
        }
    }
}
struct DecodeViewAndCountArgs {
    def: *const SiftColDef,
    v: *const c_void,
    leaf: c_int,
    n: c_int,
    as_dict: bool,
    rows: *const u16,
    nrows: c_int,
    vc: *mut CColView,
    bytes_decoded: *mut u64,
}
unsafe fn decode_view_and_count(
    DecodeViewAndCountArgs {
        def,
        v,
        leaf,
        n,
        as_dict,
        rows,
        nrows,
        vc,
        bytes_decoded,
    }: DecodeViewAndCountArgs,
) {
    unsafe {
        let mut eb = SiftErrBuf::uninit_header();
        sift_f2e_pg_decode_view(SiftF2ePgDecodeViewArgs {
            def,
            v,
            col: leaf,
            n,
            as_dict,
            rows,
            nrows,
            out: vc,
            err: eb.as_mut_ptr(),
        });
        if !bytes_decoded.is_null() {
            let b = sift_f2_colview_decoded_bytes(vc, n, rows, nrows);
            *bytes_decoded += b;
        }
    }
}
unsafe fn load_decode_view(s: *const sift_abi::HostF2Scan) -> CF2ScanDecodeView {
    let mut dv = CF2ScanDecodeView {
        preds: core::ptr::null(),
        npreds: 0,
        has_sink: false,
        nret: 0,
        ret_leaf: core::ptr::null(),
        sink_leaves: core::ptr::null(),
        nsink_leaves: 0,
        sink_dict: core::ptr::null(),
        bytes_decoded: core::ptr::null_mut(),
    };
    unsafe { sift_f2e_pg_f2scan_decode_view(s, &mut dv) };
    dv
}
pub unsafe fn sift_f2_scan_decode_payload_views(
    s: *const sift_abi::HostF2Scan,
    schema: *const SiftColSchema,
    v: *const c_void,
    n: c_int,
    rows: *const u16,
    nrows: c_int,
    views: *mut CColView,
) {
    unsafe {
        if s.is_null() || schema.is_null() || views.is_null() {
            return;
        }
        let dv = load_decode_view(s);
        let cols = (*schema).cols;
        if !dv.has_sink && !dv.ret_leaf.is_null() {
            for &leaf in sift_pg_base::guard::opt_slice(dv.ret_leaf, dv.nret.max(0) as usize) {
                let lu = leaf as usize;
                let vl = views.add(lu);
                if (*vl).isnull.is_null() {
                    decode_view_and_count(DecodeViewAndCountArgs {
                        def: cols.add(lu),
                        v,
                        leaf,
                        n,
                        as_dict: false,
                        rows,
                        nrows,
                        vc: vl,
                        bytes_decoded: dv.bytes_decoded,
                    });
                }
            }
        }
        if !dv.sink_leaves.is_null() {
            for (j, &leaf) in
                sift_pg_base::guard::opt_slice(dv.sink_leaves, dv.nsink_leaves.max(0) as usize)
                    .iter()
                    .enumerate()
            {
                let lu = leaf as usize;
                let vl = views.add(lu);
                if (*vl).isnull.is_null() {
                    let as_dict = if dv.sink_dict.is_null() {
                        false
                    } else {
                        *dv.sink_dict.add(j)
                    };
                    decode_view_and_count(DecodeViewAndCountArgs {
                        def: cols.add(lu),
                        v,
                        leaf,
                        n,
                        as_dict,
                        rows,
                        nrows,
                        vc: vl,
                        bytes_decoded: dv.bytes_decoded,
                    });
                }
                let path = (*cols.add(lu)).path;
                let has_path = if path.is_null() { false } else { *path != 0 };
                if has_path && (*vl).xpay.is_null() {
                    sift_f2e_pg_decode_payloads(
                        v,
                        leaf,
                        vl,
                        SiftErrBuf::uninit_header().as_mut_ptr(),
                    );
                }
            }
        }
    }
}
