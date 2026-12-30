use crate::abi::par::PWT_TAG_CONST;
use crate::abi::pg_leaves::{
    c_try, getBaseType, list_iter_int, list_iter_ptr, list_len, list_nth_i32, list_nth_ptr,
    node_fields, node_tag, palloc0, plan_param,
};
use crate::abi::vec::{SVEC_DATUM, SVEC_I32, SVEC_I64};
use crate::abi::win_topn::CSiftWinFrameSpec;
use crate::consts::INT4OID;
use crate::host::{
    sift_agg_input_add_text, sift_agg_input_add_value, sift_agg_input_add_var,
    sift_agg_window_alloc, sift_genkey_supported,
};
use crate::shared::plan::abi_unnest::CSiftAggInCol;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::unnest::leaf::{CSiftAggWindowSpec, CSiftAggWinx, sift_rs_win_decode_frame_bits};
use crate::win::frame::sift_win_needs_frame_buf;
use crate::win::func::sift_agg_win_func_spec;
use crate::win::partsort::{CSiftWinPsKey, sift_win_ps_type_ok};
use crate::win::stream_abi::{
    CSiftWinTopK, SIFT_WIN_NO_LIMIT, SWIN_DENSE_RANK, SWIN_MODE_WINDOW, SWIN_RANK, SWIN_ROW_NUMBER,
};
use crate::win::winx_glue::{sift_agg_winx_spec, sift_agg_winx_wanted};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
const WIN_PRIV_INTS: i32 = 0;
pub const PRIV_PART: i32 = 2;
pub const PRIV_ORD: i32 = 3;
pub const PRIV_FUNCS: i32 = 4;
pub const PRIV_BOUND: i32 = 5;
pub const PRIV_FRAME: i32 = 6;
pub const WIN_PRIV_QUALS: i32 = 7;
const PRIV_ROLLING: i32 = 8;
pub const WIN_EXACT: i32 = 0;
pub const WIN_PARTSORT: i32 = 1;
pub const WIN_REGROUP: i32 = 2;
#[inline]
pub fn is_key_type(c: &CSiftAggInCol) -> bool {
    c.r#type == SVEC_I32 || c.r#type == SVEC_I64
}
#[inline]
pub unsafe fn window_keep(spec: &CSiftAggWindowSpec) -> u64 {
    if spec.win.topk.active {
        let k = unsafe { (*spec.win.funcs.add(spec.win.topk.func as usize)).kind };
        if k == SWIN_ROW_NUMBER {
            return spec.win.topk.k as u64;
        }
    }
    0
}
unsafe fn key_slot(
    inp: *mut CSiftAggInput,
    v: *const c_void,
    partsort: bool,
) -> Result<i32, SiftError> {
    unsafe {
        if partsort {
            let text = c_try(|| sift_agg_input_add_text(inp, v.cast()))?;
            if text >= 0 {
                return Ok(text);
            }
            c_try(|| sift_agg_input_add_value(inp, v.cast()))
        } else {
            c_try(|| sift_agg_input_add_var(inp, v.cast()))
        }
    }
}
unsafe fn add_keys(
    inp: *mut CSiftAggInput,
    vars: *const sift_abi::PgList,
    slots: *mut c_int,
    n: &mut c_int,
    collids: *mut u32,
    partsort: bool,
    regroup_part: bool,
) -> Result<bool, SiftError> {
    unsafe {
        *n = 0;
        for v in list_iter_ptr::<u8>(vars.cast()) {
            let slot = key_slot(inp, v.cast_const().cast(), partsort)?;
            if slot < 0 {
                return Ok(false);
            }
            let col = &(*inp).col[slot as usize];
            let ok_t = if partsort {
                sift_win_ps_type_ok(col.r#type)
            } else {
                is_key_type(col)
            };
            if !ok_t {
                return Ok(false);
            }
            let vf = node_fields(0, v)?;
            if regroup_part && col.r#type == SVEC_DATUM {
                let bt = c_try(|| getBaseType(vf[3] as u32))?;
                if !c_try(|| sift_genkey_supported(bt))? {
                    return Ok(false);
                }
            }
            let idx = *n as usize;
            if !collids.is_null() {
                *collids.add(idx) = vf[5] as u32;
            }
            *slots.add(idx) = slot;
            *n += 1;
        }
        Ok(true)
    }
}
unsafe fn cond_value(
    n: *const sift_abi::PgNode,
    strict: bool,
    params: *mut sift_abi::handles::ParamListInfoData,
) -> Result<i64, SiftError> {
    let mut k = 1i64;
    if node_tag(n.cast()) == PWT_TAG_CONST {
        let cf = node_fields(1, n.cast())?;
        k = if (cf[0] as u32) == INT4OID {
            i64::from(cf[2] as i32)
        } else {
            cf[2] as i64
        };
    } else if !params.is_null() {
        let pf = node_fields(2, n.cast())?;
        let prm = plan_param(params.cast(), pf[1] as i32)?;
        k = if prm[1] != 0 {
            0
        } else if (prm[2] as u32) == INT4OID {
            i64::from(prm[0] as i32)
        } else {
            prm[0] as i64
        };
    }
    Ok(k.max(0) - i64::from(strict))
}
unsafe fn bound_value(
    bound: *const sift_abi::PgList,
    params: *mut c_void,
) -> Result<i64, SiftError> {
    let mut k = i64::MAX;
    let mut it = unsafe { list_iter_ptr::<u8>(bound.cast()) };
    while let (Some(cnode), Some(snode)) = (it.next(), it.next()) {
        let sf = node_fields(1, snode)?;
        k = k.min(unsafe { cond_value(cnode.cast(), (sf[2] as i64) != 0, params.cast())? });
    }
    Ok(k)
}
unsafe fn ps_order(ints: *const sift_abi::PgList, out: &mut CSiftAggWindowSpec) {
    unsafe {
        if !out.partsort {
            return;
        }
        for (j, fl) in list_iter_int(ints.cast())
            .skip(8)
            .take(out.win.n_ord as usize)
            .enumerate()
        {
            *out.ps.ord.cast_mut().add(j) = CSiftWinPsKey {
                slot: *out.ord_slot.add(j),
                desc: (fl & 1) != 0,
                nulls_first: ((fl >> 1) & 1) != 0,
                _pad: [0; 2],
                typid: 0,
                collid: 0,
            };
        }
    }
}
pub unsafe fn build_window_spec(
    priv_: *const sift_abi::PgList,
    inp: *mut CSiftAggInput,
    params: *mut c_void,
    out: *mut CSiftAggWindowSpec,
) -> Result<bool, SiftError> {
    unsafe {
        let ints = list_nth_ptr(priv_, WIN_PRIV_INTS);
        let funcs = list_nth_ptr(priv_, PRIV_FUNCS);
        let part = list_nth_ptr(priv_, PRIV_PART);
        let ord = list_nth_ptr(priv_, PRIV_ORD);
        let bound = list_nth_ptr(priv_, PRIV_BOUND);
        let flist = list_nth_ptr(priv_, PRIV_FRAME);
        let frames = list_nth_ptr(priv_, PRIV_ROLLING);
        let topk_func = list_nth_i32(ints.cast(), 3);
        let mode = list_nth_i32(ints.cast(), 5);
        let fbits = list_nth_i32(ints.cast(), 7);
        let ps = mode != WIN_EXACT;
        let rg = mode == WIN_REGROUP;
        let out_r = &mut *out;
        *out_r = FromZeros::new_zeroed();
        out_r.indexoid = list_nth_i32(ints.cast(), 0) as u32;
        out_r.rti = list_nth_i32(ints.cast(), 1) as u32;
        out_r.partsort = ps;
        out_r.regroup = rg;
        out_r.win.mode = list_nth_i32(ints.cast(), 2) as u32;
        out_r.win.limit = SIFT_WIN_NO_LIMIT;
        let (so, eo) = if !flist.is_null() {
            let f0 = node_fields(1, list_nth_ptr(flist.cast(), 0))?;
            let f1 = node_fields(1, list_nth_ptr(flist.cast(), 1))?;
            (f0[2] as i64, f1[2] as i64)
        } else {
            (0, 0)
        };
        out_r.win.has_frame = sift_rs_win_decode_frame_bits(fbits, so, eo, &mut out_r.win.frame);
        if sift_agg_winx_wanted(funcs.cast(), out_r.win.has_frame || !frames.is_null()) {
            out_r.winx = palloc0(size_of::<CSiftAggWinx>())?.cast();
        }
        let npart = list_len(part.cast());
        let nord = list_len(ord.cast());
        let nfuncs = list_len(funcs.cast());
        c_try(|| sift_agg_window_alloc(core::ptr::from_mut(out_r).cast(), npart, nord, nfuncs))?;
        if !add_keys(
            inp,
            part.cast(),
            out_r.part_slot,
            &mut out_r.win.n_part,
            out_r.part_collid,
            ps,
            rg,
        )? || !add_keys(
            inp,
            ord.cast(),
            out_r.ord_slot,
            &mut out_r.win.n_ord,
            out_r.ord_collid,
            ps,
            false,
        )? {
            return Ok(false);
        }
        if !out_r.winx.is_null() {
            if out_r.win.mode != SWIN_MODE_WINDOW
                || topk_func >= 0
                || !sift_agg_winx_spec(
                    funcs.cast(),
                    list_nth_i32(ints.cast(), 4) != 0,
                    inp,
                    out_r.winx,
                )
            {
                return Ok(false);
            }
            let wx = &mut *out_r.winx;
            out_r.win.n_funcs = wx.spec.nfuncs;
            wx.spec.n_part = out_r.win.n_part;
            wx.spec.n_ord = out_r.win.n_ord;
            ps_order(ints.cast(), out_r);
            return Ok(true);
        }
        ps_order(ints.cast(), out_r);
        let default_range = list_nth_i32(ints.cast(), 4) != 0;
        let mut fr_it = list_iter_int(frames.cast());
        for (f, wf) in list_iter_ptr::<u8>(funcs.cast())
            .take(nfuncs as usize)
            .enumerate()
        {
            let mut fr = CSiftWinFrameSpec {
                range: default_range,
                ..Default::default()
            };
            if let (Some(r), Some(rf), Some(fs), Some(fe)) =
                (fr_it.next(), fr_it.next(), fr_it.next(), fr_it.next())
            {
                fr.range = r != 0;
                fr.rows_frame = rf != 0;
                fr.frame_start = fs;
                fr.frame_end = fe;
            }
            if !sift_agg_win_func_spec(inp, wf.cast(), &raw const fr, out_r, f as i32) {
                return Ok(false);
            }
        }
        out_r.win.n_funcs = nfuncs;
        if topk_func >= 0 {
            let k = (*out_r.win.funcs.add(topk_func as usize)).kind;
            if bound.is_null()
                || !frames.is_null()
                || sift_win_needs_frame_buf(&raw const out_r.win)
                || !matches!(k, SWIN_ROW_NUMBER | SWIN_RANK | SWIN_DENSE_RANK)
            {
                return Ok(false);
            }
            let bv = bound_value(bound.cast(), params)?;
            out_r.win.topk = CSiftWinTopK {
                active: true,
                _pad: [0; 3],
                func: topk_func,
                k: bv.max(1),
            };
            out_r.empty = bv < 1;
        }
        Ok(true)
    }
}
