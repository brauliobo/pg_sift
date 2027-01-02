use crate::abi::spec::{
    CSiftAggCall, CSiftAggExt, CSiftAggSpec, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS,
};
use crate::abi::vec::CSiftBatchSel;
use crate::common::{agg_class_of_oid, opt_slice};
use crate::consts::SIFT_AGG_MAX_DERIVE;
use crate::host::{sift_rs_un_bs_set_all, sift_rs_un_emit_row_numbers};
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::scan::gather::{gather_rows, sift_vec_gather_nan};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::sweep::state::SDB_OK;
use crate::unnest::emit::sift_rs_un_derive_clear;
use crate::unnest::tail::SVD_PG_EXPR;
use core::ffi::{c_int, c_void};
use sift_abi::agg::DERIVE_ARITH as SVD_ARITH;
use sift_abi::agg::{SAGG_MAX, SAGG_MIN};
use sift_abi::pg::{FLOAT8OID, TEXTOID};
use sift_agg_exec::unnest::emit::unnest_slot_holds;
use sift_agg_exec::unnest::plan_exec::{
    cells_spec_header_ok, cells_vqual_array_oid_ok, exec_has_count_rows, exec_path_avg_bounds_ok,
    exec_path_avg_needs_check, exec_rewrite_count_rows, unnest_bin_type_ok, unnest_col_pred, unnest_fn_late,
    unnest_match_type, unnest_native_map_cost, unnest_pairs_cost, unnest_reread_cost,
};
use sift_pg_base::abi::consts::SAGG_SRC_ELEM;
use sift_pg_base::guard::opt_slice_mut;
use sift_vec::VEC_WORDS;
const SAGG_E_MEMBERS: u32 = 6;
const SAGG_E_EACH: u32 = 7;
use sift_abi::agg::{SAGG_V_INT2, SAGG_V_RAW};
const SAGG_V_INT4: u32 = 7;
use crate::consts::SIFT_AGG_ORD_LEAF;
/// C-ABI mirror of `SiftUnDeriveIns` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnDeriveIns {
    pub ncols: c_int,
    pub nel: c_int,
    pub nderive: c_int,
    pub late_elem: *const crate::abi::spec::CSiftAggXElem,
    pub nin: [c_int; SIFT_AGG_MAX_DERIVE],
    pub r#in: [*const c_int; SIFT_AGG_MAX_DERIVE],
}
/// C-ABI mirror of `SiftUnEmit` (`src/agg/two/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftUnEmit {
    pub spec: *const CSiftAggSpec,
    pub x: *const CSiftAggExt,
    pub pipe: *mut c_void,
    pub rows: *mut c_void,
    pub obs: *mut CSiftBatchSel,
    pub ncols: c_int,
    pub nel: c_int,
    pub row_slot: c_int,
    pub tid_slot: c_int,
    pub ntests: c_int,
    pub tidv: *const CSiftVec,
    pub eused: *mut bool,
    pub flag_used: *mut bool,
    pub flagv: *const CSiftVec,
    pub nan_refused: *mut bool,
    pub arith: *mut sift_plan_ir::abi_unnest_abi_types::CSiftUnArith,
    pub pg: *mut *mut c_void,
    pub pgslot: *mut *mut c_int,
    pub months: *mut c_void,
    pub pgout: *mut c_void,
    pub out: *mut *mut CSiftVec,
    pub out_valid: *mut *mut u64,
    pub out_nan: *mut *mut u64,
    pub out_data: *mut *mut c_void,
    pub outv: *mut CSiftVec,
    pub pidx: *mut u32,
    pub eidx: *mut u32,
    pub probe: *mut c_void,
    pub econtext: *mut sift_abi::PgExprContext,
}
sift_pg_base::from_zeros!(CSiftUnEmit);
/* ---- Direct C-ABI exports for src/agg/unnest/pairs_host.c (0 C lines!) ---- */
pub fn sift_un_fn_late(xe: &CSiftAggExt) -> bool {
    let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
    let modes: [u32; SIFT_STAR_MAX_DIMS] = core::array::from_fn(|i| xe.dim[i].mode);
    unnest_fn_late(xe.elem.semi, &modes[..nd])
}
pub fn sift_un_emit_row_numbers(e: &CSiftUnEmit, m: u32) {
    let rs = e.row_slot as usize;
    unsafe {
        sift_rs_un_emit_row_numbers(
            opt_slice(e.pidx, m as usize),
            sift_pg_base::pg::borrow::PgRef::from_raw((*e.out_data.add(rs)).cast()),
            &mut *(*e.out_valid.add(rs)).cast::<[u64; sift_abi::agg::SIFT_VEC_WORDS]>(),
            &mut *e.outv.add(rs),
        );
    }
}
fn gather_fact(e: &CSiftUnEmit, facts: &[CSiftVec], m: u32) -> Result<(), sift_host::SiftError> {
    let nc = e.ncols.max(0) as usize;
    unsafe {
        sift_rs_un_bs_set_all(&mut *e.obs, m);
        let (outs, valids, datas, nans, refused) = (
            opt_slice(e.out, nc),
            opt_slice(e.out_valid, nc),
            opt_slice(e.out_data, nc),
            opt_slice(e.out_nan, nc),
            opt_slice(e.nan_refused, nc),
        );
        let rows = opt_slice(e.pidx, m as usize);
        for i in 0..nc {
            gather_rows(
                outs[i].cast::<core::mem::MaybeUninit<_>>().as_mut(),
                valids[i].cast::<[_; _]>().as_mut(),
                sift_pg_base::pg::borrow::PgRef::from_raw(datas[i].cast()),
                Some(&facts[i]),
                opt_slice(e.pidx, crate::scan::gather::gather_len(m)?),
                m,
            )?;
            sift_vec_gather_nan(outs[i].as_mut(), nans[i].cast::<[u64; VEC_WORDS]>().as_mut(), &facts[i], rows)?;
            if refused[i] {
                crate::host::sift_agg_refuse_nan(outs[i], e.obs);
            }
        }
    }
    Ok(())
}
#[inline]
fn elem_int_bits(el: &crate::abi::spec::CSiftAggXElem, c: c_int) -> c_int {
    if el.r#fn != SAGG_E_EACH || c != 1 || el.vread < SAGG_V_INT2 {
        0
    } else if el.vread == SAGG_V_INT2 {
        16
    } else if el.vread == SAGG_V_INT4 {
        32
    } else {
        64
    }
}
#[inline]
fn elem_late(el: &crate::abi::spec::CSiftAggXElem, slot: c_int) -> bool {
    if slot < 0 || (slot as usize) >= 16 {
        return false;
    }
    let su = slot as usize;
    el.col_leaf[su] != SIFT_AGG_ORD_LEAF
        && if el.r#fn >= SAGG_E_EACH {
            slot == 1 && el.vread != SAGG_V_RAW
        } else {
            el.r#fn == SAGG_E_MEMBERS && el.col_type[su] != TEXTOID
        }
}
pub unsafe fn sift_agg_elem_int_bits(e: *const crate::abi::spec::CSiftAggXElem, c: c_int) -> c_int {
    unsafe { e.as_ref() }.map_or(0, |el| elem_int_bits(el, c))
}
pub fn sift_agg_elem_read_type(e: &crate::abi::spec::CSiftAggXElem, c: c_int) -> u32 {
    if c < 0 || (c as usize) >= 16 {
        return 0;
    }
    let cu = c as usize;
    if e.col_valid_type[cu] != 0 {
        e.col_valid_type[cu]
    } else if elem_int_bits(e, c) > 0 {
        FLOAT8OID
    } else {
        e.col_type[cu]
    }
}
pub fn sift_agg_elem_late(el: &crate::abi::spec::CSiftAggXElem, slot: c_int) -> bool {
    elem_late(el, slot)
}
pub unsafe fn sift_un_derive_clear(di: *const CSiftUnDeriveIns, read: *const *const c_void, on: *mut bool) {
    if di.is_null() {
        return;
    }
    unsafe {
        let d = &*di;
        let late_mask = d.late_elem.as_ref().map_or(0u64, |el| {
            (0..el.ncols.clamp(0, 16)).filter(|&i| elem_late(el, i)).fold(0u64, |m, i| m | (1u64 << (i as u32)))
        });
        sift_rs_un_derive_clear(
            d,
            late_mask,
            opt_slice(read, d.ncols.max(0) as usize + 1),
            opt_slice_mut(on, d.nderive.max(0) as usize),
        );
    }
}
pub fn sift_rs_un_gather_pair_vecs(
    e: &CSiftUnEmit,
    fact: Option<&[CSiftVec]>,
    elems: &[CSiftVec],
    m: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (ncols, nel, nderive, ntests) = (
            e.ncols.max(0) as usize,
            e.nel.max(0) as usize,
            (*e.spec).nderive.max(0) as usize,
            e.ntests.max(0) as usize,
        );
        let flag_base = ncols + nel + nderive;
        let total = flag_base + ntests;
        let (outs, valids, datas) =
            (opt_slice(e.out, total), opt_slice(e.out_valid, total), opt_slice(e.out_data, total));
        if let Some(fact) = fact {
            gather_fact(e, fact, m)?;
        }
        for (c, (&used, ev)) in opt_slice(e.eused, nel).iter().zip(elems).enumerate() {
            if used {
                let s = ncols + c;
                gather_rows(
                    outs[s].cast::<core::mem::MaybeUninit<_>>().as_mut(),
                    valids[s].cast::<[_; _]>().as_mut(),
                    sift_pg_base::pg::borrow::PgRef::from_raw(datas[s].cast()),
                    Some(ev),
                    opt_slice(e.eidx, crate::scan::gather::gather_len(m)?),
                    m,
                )?;
            }
        }
        for (k, (&used, fv)) in opt_slice(e.flag_used, ntests).iter().zip(opt_slice(e.flagv, ntests)).enumerate() {
            if used {
                let s = flag_base + k;
                gather_rows(
                    outs[s].cast::<core::mem::MaybeUninit<_>>().as_mut(),
                    valids[s].cast::<[_; _]>().as_mut(),
                    sift_pg_base::pg::borrow::PgRef::from_raw(datas[s].cast()),
                    Some(fv),
                    opt_slice(e.pidx, crate::scan::gather::gather_len(m)?),
                    m,
                )?;
            }
        }
    }
    Ok(())
}
pub fn sift_rs_un_gather_pair_tail(e: &CSiftUnEmit, m: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        if e.row_slot >= 0 {
            sift_un_emit_row_numbers(e, m);
        }
        if e.tid_slot >= 0 {
            let s = e.tid_slot as usize;
            gather_rows(
                (*e.out.add(s)).cast::<core::mem::MaybeUninit<_>>().as_mut(),
                (*e.out_valid.add(s)).cast::<[_; _]>().as_mut(),
                sift_pg_base::pg::borrow::PgRef::from_raw((*e.out_data.add(s)).cast()),
                e.tidv.as_ref(),
                opt_slice(e.pidx, crate::scan::gather::gather_len(m)?),
                m,
            )?;
        }
    }
    Ok(())
}
pub unsafe fn sift_rs_un_late_pair_derive_on(
    di: &CSiftUnDeriveIns,
    late_elem_mask: u64,
    outer_on: *const bool,
    on_out: *mut bool,
) {
    if on_out.is_null() {
        return;
    }
    unsafe {
        let d = &*di;
        let nd = d.nderive.clamp(0, SIFT_AGG_MAX_DERIVE as i32) as usize;
        let on = crate::guard::opt_slice_mut(on_out, nd);
        for idx in 0..nd {
            let mut ok = true;
            let nin = d.nin[idx].max(0) as usize;
            let ins = opt_slice(d.r#in[idx], nin);
            for &slot in ins {
                if !unnest_slot_holds(
                    d.ncols.max(0) as usize,
                    d.nel.max(0) as usize,
                    late_elem_mask,
                    on,
                    slot,
                    idx as i32,
                ) {
                    ok = false;
                    break;
                }
            }
            on[idx] = ok;
        }
        if !outer_on.is_null() {
            let oo = crate::guard::opt_slice(outer_on, nd);
            for idx in 0..nd {
                on[idx] &= oo[idx];
            }
        }
    }
}
/* ---- src/agg/unnest/plan.c bridges ---- */
pub fn sift_rs_un_computes_only_months(s: &CSiftAggSpec) -> bool {
    let bins = &s.bin[..s.nbins.clamp(0, 32) as usize];
    let keys = &*s.keys;
    let derives = &s.derive[..s.nderive.clamp(0, 64) as usize];
    for b in bins {
        let kidx = b.key as usize;
        if kidx >= keys.len() {
            return false;
        }
        if b.status != SDB_OK
            || b.origin != 0
            || !matches!(b.stride_us, 86_400_000_000 | -1 | -2 | -3 | -4)
            || !unnest_bin_type_ok(keys[kidx].typid)
        {
            return false;
        }
    }
    for d in derives {
        if d.kind != SVD_ARITH && d.kind != SVD_PG_EXPR {
            return false;
        }
    }
    for k in keys {
        if k.derive != 0 {
            let di = (k.derive - 1) as usize;
            if di >= derives.len() || derives[di].kind != SVD_PG_EXPR {
                return false;
            }
        }
    }
    true
}
pub fn sift_rs_un_col_pred(pred_kind: u32, col: &CSiftAggCol, col_class: u32, exact_unnest_keys: bool) -> bool {
    let c = col;
    unnest_col_pred(
        pred_kind,
        c.src,
        c.derive,
        c.attno as i16,
        c.typid,
        c.scale as i16,
        c.jleaf,
        c.jtype,
        c.jmember as u8,
        col_class,
        agg_class_of_oid(c.typid),
        exact_unnest_keys,
    )
}
pub fn sift_rs_un_rows_from_heap(xe: &mut CSiftAggExt) {
    xe.elem.group_leaf = -1;
    let ns = xe.nstreams.clamp(0, xe.streams.len() as i32) as usize;
    for s in 0..ns {
        xe.streams[s].group_leaf = -1;
    }
}
pub fn sift_rs_un_match_type(typid: u32, base_typid: u32) -> bool {
    unnest_match_type(typid, base_typid, agg_class_of_oid(typid))
}
pub use sift_agg_exec::unnest_plan_wire_types::{SiftRsUnPairsCostArgs, SiftRsUnRereadCostArgs};
pub fn sift_rs_un_pairs_cost(
    SiftRsUnPairsCostArgs {
        has_elem_rel,
        elem_tuples,
        input_rows,
        has_dims,
        rel_rows,
        rel_tuples,
        guess,
        unnest_rows,
        read_share,
        res_qual,
        heavy,
        cpu_operator_cost,
        reread_cost_val,
    }: SiftRsUnPairsCostArgs,
) -> f64 {
    unnest_pairs_cost(
        has_elem_rel,
        elem_tuples,
        input_rows,
        has_dims,
        rel_rows,
        rel_tuples,
        guess,
        unnest_rows,
        read_share,
        res_qual,
        heavy,
        cpu_operator_cost,
        reread_cost_val,
    )
}
pub fn sift_rs_un_reread_cost(
    SiftRsUnRereadCostArgs {
        group_leaf,
        unheld_rows,
        heap_rows,
        rel_tuples,
        rel_rows,
        fetch_cost,
        fn_total_cost,
        elem_rows,
        cpu_tuple_cost,
    }: SiftRsUnRereadCostArgs,
) -> f64 {
    unnest_reread_cost(
        group_leaf,
        unheld_rows,
        heap_rows,
        rel_tuples,
        rel_rows,
        fetch_cost,
        fn_total_cost,
        elem_rows,
        cpu_tuple_cost,
    )
}
pub fn sift_rs_un_native_map_cost(
    native_read_cost: f64,
    fact_rows: f64,
    elem_total_cost: f64,
    per_row: f64,
    cpu_tuple_cost: f64,
    cpu_operator_cost: f64,
) -> f64 {
    unnest_native_map_cost(native_read_cost, fact_rows, elem_total_cost, per_row, cpu_tuple_cost, cpu_operator_cost)
}
/* ---- src/agg/unnest/cells.c bridges ---- */
pub fn sift_rs_un_cells_vqual_oid_ok(vartype: u32, elem_type: u32) -> bool {
    cells_vqual_array_oid_ok(vartype, elem_type, agg_class_of_oid(vartype), agg_class_of_oid(elem_type))
}
pub fn sift_rs_un_cells_spec_header_ok(
    ext: &CSiftAggExt,
    sp: &CSiftAggSpec,
    allow_vqual: bool,
    allow_month: bool,
    kdim: c_int,
    jexpr_len: c_int,
    resid_len: c_int,
    null_cast_raises: bool,
) -> bool {
    let nc = ext.elem.ncols.clamp(0, 16) as usize;
    let mut lf = [0i32; 16];
    let mut kd = [false; 16];
    let mut ib = [0u32; 16];
    for c in 0..nc {
        lf[c] = ext.elem.col_leaf[c];
        kd[c] = ext.elem.col_kind[c];
        ib[c] = elem_int_bits(&ext.elem, c as i32) as u32;
    }
    cells_spec_header_ok(
        allow_vqual,
        allow_month,
        sp.nbins,
        sp.funcs.count(),
        !sp.text_queries.is_null(),
        !sp.jsonqual.is_null(),
        !sp.vqual.is_null(),
        !sp.genref.is_null(),
        sp.constant_groups,
        sp.lock_k,
        sp.rows,
        sp.affine,
        sp.tid_range,
        !sp.indexqual.is_null(),
        sp.calls.count(),
        sp.keys.count(),
        true,
        ext.unnest,
        ext.elem.group_leaf,
        ext.ntests,
        !ext.resid.is_null(),
        ext.elem.left,
        ext.elem.semi,
        null_cast_raises,
        ext.elem.r#fn,
        kdim,
        !ext.jexpr.is_null(),
        ext.nrcol,
        jexpr_len,
        resid_len,
        SIFT_AGG_MAX_KEYS as i32,
        &lf[..nc],
        &kd[..nc],
        &ib[..nc],
    )
}
/* ---- src/agg/exec/scan.c bridges ---- */
pub fn sift_rs_exec_has_count_rows(spec: &CSiftAggSpec) -> bool {
    let kinds: Vec<u32> = spec.calls.iter().map(|a| a.kind).collect();
    exec_has_count_rows(&kinds)
}
pub fn sift_rs_exec_rewrite_count_rows(aggs: &mut [CSiftAggCall]) {
    let mut kinds: Vec<u32> = aggs.iter().map(|a| a.kind).collect();
    exec_rewrite_count_rows(&mut kinds);
    for (a, k) in aggs.iter_mut().zip(kinds) {
        a.kind = k;
    }
}
/// The scan that finds the bounds of the path averages: a minimum and a maximum of each, which the caller puts in it.
pub fn sift_rs_exec_path_avg_probe(spec: &CSiftAggSpec) -> (CSiftAggSpec, Vec<CSiftAggCall>) {
    let mut calls = Vec::new();
    for a in &*spec.calls {
        if exec_path_avg_needs_check(a.arg.jleaf, a.arg.typid, a.kind) {
            let base = CSiftAggCall { restype: FLOAT8OID, nxcols: 0, ..*a };
            calls.push(CSiftAggCall { kind: SAGG_MIN, ..base });
            calls.push(CSiftAggCall { kind: SAGG_MAX, ..base });
        }
    }
    let mut p = CSiftAggSpec { keys: Default::default(), calls: Default::default(), ..*spec };
    p.nbins = 0;
    p.sets = sift_pg_base::abi::counted::CountedArray::default();
    p.ntopk = 0;
    p.nord = 0;
    p.topk = 0;
    p.lock_k = 0;
    p.par_strategy = 0;
    p.par_workers = 0;
    p.constant_groups = false;
    p.affine = false;
    p.funcs = sift_pg_base::abi::counted::CountedArray::default();
    p.genref = core::ptr::null_mut();
    (p, calls)
}
pub fn sift_rs_exec_path_avg_bounds_ok(n: c_int, nulls: &[bool], vals: &[f64]) -> bool {
    let _len = n.max(0) as usize;
    let (ns, vs) = (nulls, vals);
    exec_path_avg_bounds_ok(ns, vs)
}
pub fn sift_rs_un_matches_native(xe: &CSiftAggExt, br: &[u32], bd: &[u32]) -> bool {
    let nr = xe.nrcol.max(0) as usize;
    for (i, &bt) in br.iter().take(nr).enumerate() {
        if xe.rcol[i].src == SAGG_SRC_ATTR
            && !unnest_match_type(xe.rcol[i].typid, bt, agg_class_of_oid(xe.rcol[i].typid))
        {
            return false;
        }
    }
    let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
    for d in 0..nd {
        let dim = &xe.dim[d];
        let nk = dim.nkeys.clamp(0, SIFT_STAR_MAX_KEYS as i32) as usize;
        for k in 0..nk {
            if dim.kx[k] == 0
                && dim.fsrc[k] == SAGG_SRC_ATTR
                && !unnest_match_type(dim.ftype[k], bd[d * SIFT_STAR_MAX_KEYS + k], agg_class_of_oid(dim.ftype[k]))
            {
                return false;
            }
        }
    }
    true
}
pub fn sift_rs_un_key_leaf(k: &CSiftAggCol, elem: &crate::abi::spec::CSiftAggXElem, index_card_leaf: c_int) -> c_int {
    let c = k;
    if c.derive > 0 || c.jmember > 0 || c.jtype {
        return -1;
    }
    if c.jleaf > 0 {
        return c.jleaf - 1;
    }
    if c.src == SAGG_SRC_ELEM {
        let e = elem;
        if c.slot >= 0 && c.slot < e.ncols && e.image == 0 {
            return e.col_leaf[c.slot as usize];
        }
        return -1;
    }
    if c.src == SAGG_SRC_ATTR {
        return index_card_leaf;
    }
    -1
}
