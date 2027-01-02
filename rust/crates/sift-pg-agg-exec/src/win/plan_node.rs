use crate::abi::par::PWT_TAG_CONST;
use crate::abi::pg_leaves::{
    c_try, getBaseType, list_iter_int, list_nth_i32, node_fields, node_tag, palloc0, plan_param,
};
use crate::abi::vec::{SVEC_DATUM, SVEC_I32, SVEC_I64};
use crate::abi::win_topn::CSiftWinFrameSpec;
use crate::consts::INT4OID;
use crate::host::{
    sift_agg_input_add_text, sift_agg_input_add_value, sift_agg_input_add_var, sift_agg_window_alloc,
    sift_genkey_supported,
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
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::planner::live;
use sift_pg_base::sys::pg::ParamListInfoData;
use sift_pg_base::zero::FromZeros;
const WIN_PRIV_INTS: usize = 0;
pub const PRIV_PART: usize = 2;
pub const PRIV_ORD: usize = 3;
pub const PRIV_FUNCS: usize = 4;
pub const PRIV_BOUND: usize = 5;
pub const PRIV_FRAME: usize = 6;
pub const WIN_PRIV_QUALS: usize = 7;
const PRIV_ROLLING: usize = 8;
pub const WIN_EXACT: i32 = 0;
pub const WIN_PARTSORT: i32 = 1;
pub const WIN_REGROUP: i32 = 2;
#[inline]
pub fn is_key_type(c: &CSiftAggInCol) -> bool {
    c.r#type == SVEC_I32 || c.r#type == SVEC_I64
}
#[inline]
pub fn window_keep(spec: &CSiftAggWindowSpec) -> u64 {
    if spec.win.topk.active {
        let k = unsafe { (*spec.win.funcs.add(spec.win.topk.func as usize)).kind };
        if k == SWIN_ROW_NUMBER {
            return spec.win.topk.k as u64;
        }
    }
    0
}
fn key_slot(inp: &mut CSiftAggInput, v: PgRef<'_, c_void>, partsort: bool) -> Result<i32, SiftError> {
    let inp_p = ptr::from_mut(inp);
    unsafe {
        if partsort {
            let text = c_try(|| sift_agg_input_add_text(inp_p, v.as_ptr().cast()))?;
            if text >= 0 {
                return Ok(text);
            }
            c_try(|| sift_agg_input_add_value(inp_p, v.as_ptr().cast()))
        } else {
            c_try(|| sift_agg_input_add_var(inp_p, v.as_ptr().cast()))
        }
    }
}
fn add_keys(
    inp: &mut CSiftAggInput,
    vars: PgListRef<'_, c_void>,
    slots: &mut [c_int],
    n: &mut c_int,
    mut collids: Option<&mut [u32]>,
    partsort: bool,
    regroup_part: bool,
) -> Result<bool, SiftError> {
    *n = 0;
    for v in vars.iter().flatten() {
        let slot = key_slot(inp, v, partsort)?;
        if slot < 0 {
            return Ok(false);
        }
        let col = &inp.col[slot as usize];
        let ok_t = if partsort { sift_win_ps_type_ok(col.r#type) } else { is_key_type(col) };
        if !ok_t {
            return Ok(false);
        }
        let vf = unsafe {
            let vf = node_fields::var(live(v.as_ptr())?);
            if regroup_part && col.r#type == SVEC_DATUM {
                let bt = c_try(|| getBaseType(vf[3] as u32))?;
                if !c_try(|| sift_genkey_supported(bt))? {
                    return Ok(false);
                }
            }
            vf
        };
        let idx = *n as usize;
        if let Some(cs) = collids.as_deref_mut() {
            cs[idx] = vf[5] as u32;
        }
        slots[idx] = slot;
        *n += 1;
    }
    Ok(true)
}
fn cond_value(
    n: PgRef<'_, c_void>,
    strict: bool,
    params: Option<PgRef<'_, ParamListInfoData>>,
) -> Result<i64, SiftError> {
    let mut k = 1i64;
    unsafe {
        if node_tag(PgRef::from_raw(n.as_ptr().cast())) == PWT_TAG_CONST {
            let cf = node_fields::constant(live(n.as_ptr())?);
            k = if (cf[0] as u32) == INT4OID { i64::from(cf[2] as i32) } else { cf[2] as i64 };
        } else if let Some(params) = params {
            let pf = node_fields::param(live(n.as_ptr())?);
            let prm = plan_param(params.as_ptr().as_ref(), pf[1] as i32)?;
            k = if prm[1] != 0 {
                0
            } else if (prm[2] as u32) == INT4OID {
                i64::from(prm[0] as i32)
            } else {
                prm[0] as i64
            };
        }
    }
    Ok(k.max(0) - i64::from(strict))
}
fn bound_value(bound: PgListRef<'_, c_void>, params: Option<PgRef<'_, ParamListInfoData>>) -> Result<i64, SiftError> {
    let mut k = i64::MAX;
    let mut it = bound.iter();
    while let (Some(Some(cnode)), Some(Some(snode))) = (it.next(), it.next()) {
        let sf = node_fields::constant(unsafe { live(snode.as_ptr())? });
        k = k.min(cond_value(cnode, (sf[2] as i64) != 0, params)?);
    }
    Ok(k)
}
fn ps_order(ints: PgRef<'_, c_void>, out: &mut CSiftAggWindowSpec) {
    if !out.partsort {
        return;
    }
    unsafe {
        for (j, fl) in list_iter_int(ints.as_ptr().cast()).skip(8).take(out.win.n_ord as usize).enumerate() {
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
pub fn build_window_spec(
    priv_: PgListRef<'_, c_void>,
    inp: &mut CSiftAggInput,
    params: Option<PgRef<'_, ParamListInfoData>>,
    out_r: &mut CSiftAggWindowSpec,
) -> Result<bool, SiftError> {
    let Some(ints) = priv_.get(WIN_PRIV_INTS) else {
        return Ok(false);
    };
    unsafe {
        let [funcs, part, ord, bound, flist] = [PRIV_FUNCS, PRIV_PART, PRIV_ORD, PRIV_BOUND, PRIV_FRAME]
            .map(|index| priv_.get(index).map_or(PgListRef::<c_void>::NIL, |p| PgListRef::from_raw(p.as_ptr().cast())));
        let frames = priv_.get(PRIV_ROLLING);
        let topk_func = list_nth_i32(ints.as_ptr().cast::<sift_abi::PgList>().as_ref(), 3);
        let mode = list_nth_i32(ints.as_ptr().cast::<sift_abi::PgList>().as_ref(), 5);
        let fbits = list_nth_i32(ints.as_ptr().cast::<sift_abi::PgList>().as_ref(), 7);
        let ps = mode != WIN_EXACT;
        let rg = mode == WIN_REGROUP;
        *out_r = FromZeros::new_zeroed();
        out_r.indexoid = list_nth_i32(ints.as_ptr().cast::<sift_abi::PgList>().as_ref(), 0) as u32;
        out_r.rti = list_nth_i32(ints.as_ptr().cast::<sift_abi::PgList>().as_ref(), 1) as u32;
        out_r.partsort = ps;
        out_r.regroup = rg;
        out_r.win.mode = list_nth_i32(ints.as_ptr().cast::<sift_abi::PgList>().as_ref(), 2) as u32;
        out_r.win.limit = SIFT_WIN_NO_LIMIT;
        let (so, eo) = if let (Some(n0), Some(n1)) = (flist.get(0), flist.get(1)) {
            let f0 = node_fields::constant(live(n0.as_ptr())?);
            let f1 = node_fields::constant(live(n1.as_ptr())?);
            (f0[2] as i64, f1[2] as i64)
        } else {
            (0, 0)
        };
        out_r.win.has_frame = sift_rs_win_decode_frame_bits(fbits, so, eo, &mut out_r.win.frame);
        if sift_agg_winx_wanted(funcs, out_r.win.has_frame || frames.is_some()) {
            out_r.winx = palloc0(size_of::<CSiftAggWinx>())?.cast();
        }
        let npart = part.len() as c_int;
        let nord = ord.len() as c_int;
        let nfuncs = funcs.len() as c_int;
        c_try(|| sift_agg_window_alloc(PgRef::from_raw(ptr::from_mut(out_r).cast()), npart, nord, nfuncs))?;
        let p_slots = opt_slice_mut(out_r.part_slot, npart as usize);
        let p_colls = (!out_r.part_collid.is_null()).then(|| opt_slice_mut(out_r.part_collid, npart as usize));
        if !add_keys(inp, part, p_slots, &mut out_r.win.n_part, p_colls, ps, rg)? {
            return Ok(false);
        }
        let o_slots = opt_slice_mut(out_r.ord_slot, nord as usize);
        let o_colls = (!out_r.ord_collid.is_null()).then(|| opt_slice_mut(out_r.ord_collid, nord as usize));
        if !add_keys(inp, ord, o_slots, &mut out_r.win.n_ord, o_colls, ps, false)? {
            return Ok(false);
        }
        if let Some(wx) = out_r.winx.as_mut() {
            if out_r.win.mode != SWIN_MODE_WINDOW
                || topk_func >= 0
                || !sift_agg_winx_spec(
                    funcs,
                    list_nth_i32(ints.as_ptr().cast::<sift_abi::PgList>().as_ref(), 4) != 0,
                    inp,
                    wx,
                )
            {
                return Ok(false);
            }
            out_r.win.n_funcs = wx.spec.funcs.count();
            wx.spec.n_part = out_r.win.n_part;
            wx.spec.n_ord = out_r.win.n_ord;
            ps_order(ints, out_r);
            return Ok(true);
        }
        ps_order(ints, out_r);
        let default_range = list_nth_i32(ints.as_ptr().cast::<sift_abi::PgList>().as_ref(), 4) != 0;
        let mut fr_it = list_iter_int(frames.map_or(ptr::null(), |f| f.as_ptr().cast()));
        for (f, wf) in funcs.iter().take(nfuncs as usize).enumerate() {
            let Some(wf) = wf else { return Ok(false) };
            let mut fr = CSiftWinFrameSpec { range: default_range, ..Default::default() };
            if let (Some(r), Some(rf), Some(fs), Some(fe)) = (fr_it.next(), fr_it.next(), fr_it.next(), fr_it.next()) {
                fr.range = r != 0;
                fr.rows_frame = rf != 0;
                fr.frame_start = fs;
                fr.frame_end = fe;
            }
            if !sift_agg_win_func_spec(inp, wf, &fr, out_r, f as i32) {
                return Ok(false);
            }
        }
        out_r.win.n_funcs = nfuncs;
        if topk_func >= 0 {
            let k = (*out_r.win.funcs.add(topk_func as usize)).kind;
            if bound.is_empty()
                || frames.is_some()
                || sift_win_needs_frame_buf(&out_r.win)
                || !matches!(k, SWIN_ROW_NUMBER | SWIN_RANK | SWIN_DENSE_RANK)
            {
                return Ok(false);
            }
            let bv = bound_value(bound, params)?;
            out_r.win.topk = CSiftWinTopK { active: true, _pad: [0; 3], func: topk_func, k: bv.max(1) };
            out_r.empty = bv < 1;
        }
        Ok(true)
    }
}
