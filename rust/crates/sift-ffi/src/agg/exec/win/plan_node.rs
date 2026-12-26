//! Window planner hooks & CustomScan executor (`sift_agg_window_upper_paths`,
//! `sift_rs_pwt_win_*`) (replaces `src/host_pg/agg_exec_win_node.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;

use sift_host::SiftError;

use crate::agg::exec::abi::vec::{SVEC_DATUM, SVEC_I32, SVEC_I64};
use crate::agg::exec::consts::INT4OID;
use crate::agg::exec::unnest::leaf::{
    CSiftAggWindowSpec, CSiftAggWinx, sift_rs_win_decode_frame_bits,
};
use crate::agg::exec::win::frame::sift_win_needs_frame_buf;
use crate::agg::exec::win::partsort::{CSiftWinPsKey, sift_win_ps_type_ok};
use crate::agg::exec::win::stream_abi::{
    CSiftWinTopK, SIFT_WIN_NO_LIMIT, SWIN_DENSE_RANK, SWIN_MODE_WINDOW, SWIN_RANK, SWIN_ROW_NUMBER,
};

use crate::agg::exec::abi::{
    par::PWT_TAG_CONST,
    win_topn::{CSiftAggInCol, CSiftAggInput, CSiftWinFrameSpec},
};
use crate::agg::exec::win::func::sift_agg_win_func_spec;
use crate::agg::exec::win::winx_glue::{sift_agg_winx_spec, sift_agg_winx_wanted};
use crate::{
    agg::{
        exec::abi::pg_leaves::{
            c_try, getBaseType, list_len, list_nth_i32, list_nth_ptr, node_fields, node_tag, p_u64,
            palloc0, plan_op,
        },
        plan::pb::exports::part3::sift_agg_window_alloc,
    },
    r3_apv_ffi::{
        core_a::ht_pg::sift_genkey_supported,
        vexpr_plan_ffi::{
            sift_agg_input_add_text, sift_agg_input_add_value, sift_agg_input_add_var,
        },
    },
};

const PRIV_INTS: i32 = 0;
pub(crate) const PRIV_PART: i32 = 2;
pub(crate) const PRIV_ORD: i32 = 3;
pub(crate) const PRIV_FUNCS: i32 = 4;
pub(crate) const PRIV_BOUND: i32 = 5;
pub(crate) const PRIV_FRAME: i32 = 6;
pub(crate) const PRIV_QUALS: i32 = 7;
const PRIV_ROLLING: i32 = 8;

pub(crate) const WIN_EXACT: i32 = 0;
pub(crate) const WIN_PARTSORT: i32 = 1;
pub(crate) const WIN_REGROUP: i32 = 2;

#[inline]
pub(crate) fn is_key_type(c: &CSiftAggInCol) -> bool {
    c.r#type == SVEC_I32 || c.r#type == SVEC_I64
}

#[inline]
pub(crate) unsafe fn window_keep(spec: &CSiftAggWindowSpec) -> u64 {
    if spec.win.topk.active {
        // SAFETY: `spec.win.topk.func` is a valid index into `spec.win.funcs`.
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
    // SAFETY: delegates to `sift_agg_input_add_*` under `c_try`.
    unsafe {
        if partsort {
            let text = c_try(|| sift_agg_input_add_text(inp, v))?;
            if text >= 0 {
                return Ok(text);
            }
            c_try(|| sift_agg_input_add_value(inp, v))
        } else {
            c_try(|| sift_agg_input_add_var(inp, v))
        }
    }
}

unsafe fn add_keys(
    inp: *mut CSiftAggInput,
    vars: *const c_void,
    slots: *mut c_int,
    n: *mut c_int,
    collids: *mut u32,
    partsort: bool,
    regroup_part: bool,
) -> Result<bool, SiftError> {
    // SAFETY: adds all `Var` keys to `inp` and records slot/collid arrays.
    unsafe {
        *n = 0;
        let len = list_len(vars);
        for i in 0..len {
            let v = list_nth_ptr(vars, i);
            let slot = key_slot(inp, v, partsort)?;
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
    n: *const c_void,
    strict: bool,
    params: *mut c_void,
) -> Result<i64, SiftError> {
    let mut k = 1i64;
    if node_tag(n) == PWT_TAG_CONST {
        let cf = node_fields(1, n)?;
        k = if (cf[0] as u32) == INT4OID {
            i64::from(cf[2] as i32)
        } else {
            cf[2] as i64
        };
    } else if !params.is_null() {
        let pf = node_fields(2, n)?;
        let prm = plan_op(1, &[p_u64(params), pf[1]])?;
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

unsafe fn bound_value(bound: *const c_void, params: *mut c_void) -> Result<i64, SiftError> {
    let mut k = i64::MAX;
    let len = list_len(bound);
    let mut i = 0;
    while i < len {
        let cnode = list_nth_ptr(bound, i);
        let snode = list_nth_ptr(bound, i + 1);
        let sf = node_fields(1, snode)?;
        // SAFETY: evaluates bound node under `cond_value`.
        k = k.min(unsafe { cond_value(cnode, (sf[2] as i64) != 0, params)? });
        i += 2;
    }
    Ok(k)
}

unsafe fn ps_order(ints: *const c_void, out: *mut CSiftAggWindowSpec) {
    // SAFETY: populates `out->ps.ord` from `ints[8 + j]`.
    unsafe {
        if !(*out).partsort {
            return;
        }
        for j in 0..((*out).win.n_ord as usize) {
            let fl = list_nth_i32(ints, 8 + (j as i32));
            *(*out).ps.ord.cast_mut().add(j) = CSiftWinPsKey {
                slot: *(*out).ord_slot.add(j),
                desc: (fl & 1) != 0,
                nulls_first: ((fl >> 1) & 1) != 0,
                _pad: [0; 2],
                typid: 0,
                collid: 0,
            };
        }
    }
}

pub(crate) unsafe fn build_window_spec(
    priv_: *const c_void,
    inp: *mut CSiftAggInput,
    params: *mut c_void,
    out: *mut CSiftAggWindowSpec,
) -> Result<bool, SiftError> {
    // SAFETY: decodes private plan list into `out`.
    unsafe {
        let ints = list_nth_ptr(priv_, PRIV_INTS);
        let funcs = list_nth_ptr(priv_, PRIV_FUNCS);
        let part = list_nth_ptr(priv_, PRIV_PART);
        let ord = list_nth_ptr(priv_, PRIV_ORD);
        let bound = list_nth_ptr(priv_, PRIV_BOUND);
        let flist = list_nth_ptr(priv_, PRIV_FRAME);
        let frames = list_nth_ptr(priv_, PRIV_ROLLING);
        let topk_func = list_nth_i32(ints, 3);
        let mode = list_nth_i32(ints, 5);
        let fbits = list_nth_i32(ints, 7);
        let ps = mode != WIN_EXACT;
        let rg = mode == WIN_REGROUP;
        *out = core::mem::zeroed();
        (*out).indexoid = list_nth_i32(ints, 0) as u32;
        (*out).rti = list_nth_i32(ints, 1) as u32;
        (*out).partsort = ps;
        (*out).regroup = rg;
        (*out).win.mode = list_nth_i32(ints, 2) as u32;
        (*out).win.limit = SIFT_WIN_NO_LIMIT;
        let (so, eo) = if !flist.is_null() {
            let f0 = node_fields(1, list_nth_ptr(flist, 0))?;
            let f1 = node_fields(1, list_nth_ptr(flist, 1))?;
            (f0[2] as i64, f1[2] as i64)
        } else {
            (0, 0)
        };
        (*out).win.has_frame =
            sift_rs_win_decode_frame_bits(fbits, so, eo, &raw mut (*out).win.frame);
        if sift_agg_winx_wanted(funcs, (*out).win.has_frame || !frames.is_null()) {
            (*out).winx = palloc0(size_of::<CSiftAggWinx>())?.cast();
        }
        let npart = list_len(part);
        let nord = list_len(ord);
        let nfuncs = list_len(funcs);
        c_try(|| sift_agg_window_alloc(out.cast(), npart, nord, nfuncs))?;
        if !add_keys(
            inp,
            part,
            (*out).part_slot,
            &raw mut (*out).win.n_part,
            (*out).part_collid,
            ps,
            rg,
        )? || !add_keys(
            inp,
            ord,
            (*out).ord_slot,
            &raw mut (*out).win.n_ord,
            (*out).ord_collid,
            ps,
            false,
        )? {
            return Ok(false);
        }
        if !(*out).winx.is_null() {
            if (*out).win.mode != SWIN_MODE_WINDOW
                || topk_func >= 0
                || !sift_agg_winx_spec(funcs, list_nth_i32(ints, 4) != 0, inp, (*out).winx)
            {
                return Ok(false);
            }
            let wx = &mut *(*out).winx;
            (*out).win.n_funcs = wx.spec.nfuncs;
            wx.spec.n_part = (*out).win.n_part;
            wx.spec.n_ord = (*out).win.n_ord;
            ps_order(ints, out);
            return Ok(true);
        }
        ps_order(ints, out);
        let nfr = list_len(frames);
        for f in 0..nfuncs {
            let wf = list_nth_ptr(funcs, f);
            let mut fr = CSiftWinFrameSpec {
                range: list_nth_i32(ints, 4) != 0,
                ..Default::default()
            };
            if 4 * f + 3 < nfr {
                fr.range = list_nth_i32(frames, 4 * f) != 0;
                fr.rows_frame = list_nth_i32(frames, 4 * f + 1) != 0;
                fr.frame_start = list_nth_i32(frames, 4 * f + 2);
                fr.frame_end = list_nth_i32(frames, 4 * f + 3);
            }
            if !sift_agg_win_func_spec(inp, wf, &raw const fr, out, f) {
                return Ok(false);
            }
        }
        (*out).win.n_funcs = nfuncs;
        if topk_func >= 0 {
            let k = (*(*out).win.funcs.add(topk_func as usize)).kind;
            if bound.is_null()
                || !frames.is_null()
                || sift_win_needs_frame_buf(&raw const (*out).win)
                || !matches!(k, SWIN_ROW_NUMBER | SWIN_RANK | SWIN_DENSE_RANK)
            {
                return Ok(false);
            }
            let bv = bound_value(bound, params)?;
            (*out).win.topk = CSiftWinTopK {
                active: true,
                _pad: [0; 3],
                func: topk_func,
                k: bv.max(1),
            };
            (*out).empty = bv < 1;
        }
        Ok(true)
    }
}
