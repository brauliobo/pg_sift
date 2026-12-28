use crate::abi::spec::{
    CSiftAggCall, CSiftAggExt, CSiftAggSpec, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_DIMS,
    SIFT_STAR_MAX_KEYS,
};
use crate::abi::vec::CSiftBatchSel;
use crate::common::{agg_class_of_oid, opt_slice};
use crate::consts::SIFT_AGG_MAX_DERIVE;
use crate::host::{sift_rs_un_bs_set_all, sift_rs_un_emit_row_numbers};
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::scan::gather::{sift_vec_gather, sift_vec_gather_nan};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::sweep::state::SDB_OK;
use crate::unnest::emit::{SiftRsUnDeriveClearArgs, sift_rs_un_derive_clear};
use crate::unnest::tail::SVD_PG_EXPR;
use core::ffi::{c_int, c_void};
use core::slice;
use sift_abi::agg::DERIVE_ARITH as SVD_ARITH;
use sift_abi::agg::{SAGG_MAX, SAGG_MIN};
use sift_abi::pg::{FLOAT8OID, TEXTOID};
use sift_agg_exec::unnest::emit::unnest_slot_holds;
use sift_agg_exec::unnest::plan_exec::{
    CellsF2InputOkArgs, CellsSpecHeaderOkArgs, UnnestColPredArgs, UnnestPairsCostArgs,
    UnnestRereadCostArgs, cells_f2_input_ok, cells_spec_header_ok, cells_vqual_array_oid_ok,
    exec_has_count_rows, exec_path_avg_bounds_ok, exec_path_avg_needs_check,
    exec_rewrite_count_rows, unnest_bin_type_ok, unnest_col_pred, unnest_fn_late,
    unnest_match_type, unnest_native_map_cost, unnest_pairs_cost, unnest_reread_cost,
};
use sift_pg_base::abi::consts::SAGG_SRC_ELEM;
use sift_pg_base::guard::opt_slice_mut;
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
    pub arith: *mut c_void,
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
#[inline]
unsafe fn sift_agg_refuse_nan(v: *const CSiftVec, bs: *mut CSiftBatchSel) {
    unsafe { crate::host::sift_agg_refuse_nan(v, bs) };
}
/* ---- Direct C-ABI exports for src/agg/unnest/pairs_host.c (0 C lines!) ---- */
pub unsafe fn sift_un_fn_late(x: *const CSiftAggExt) -> bool {
    if x.is_null() {
        return false;
    }
    let xe = unsafe { &*x };
    let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
    let modes: [u32; SIFT_STAR_MAX_DIMS] = core::array::from_fn(|i| xe.dim[i].mode);
    unnest_fn_late(xe.elem.semi, &modes[..nd])
}
pub unsafe fn sift_un_emit_row_numbers(em: *const CSiftUnEmit, m: u32) {
    if em.is_null() {
        return;
    }
    unsafe {
        let e = &*em;
        let rs = e.row_slot as usize;
        sift_rs_un_emit_row_numbers(
            e.pidx,
            *e.out_data.add(rs),
            *e.out_valid.add(rs),
            e.outv.add(rs),
            m,
        );
    }
}
pub unsafe fn sift_un_emit_gather_fact(em: *const CSiftUnEmit, fact: *const CSiftVec, m: u32) {
    if em.is_null() || fact.is_null() {
        return;
    }
    unsafe {
        let e = &*em;
        sift_rs_un_bs_set_all(e.obs, m);
        for i in 0..(e.ncols.max(0) as usize) {
            let out_i = *e.out.add(i);
            sift_vec_gather(
                out_i,
                *e.out_valid.add(i),
                *e.out_data.add(i),
                fact.add(i),
                e.pidx,
                m,
            );
            sift_vec_gather_nan(out_i, *e.out_nan.add(i), fact.add(i), e.pidx, m);
            if *e.nan_refused.add(i) {
                sift_agg_refuse_nan(out_i, e.obs);
            }
        }
    }
}
pub unsafe fn sift_agg_elem_int_bits(e: *const crate::abi::spec::CSiftAggXElem, c: c_int) -> c_int {
    if e.is_null() {
        return 0;
    }
    let el = unsafe { &*e };
    if el.r#fn != SAGG_E_EACH || c != 1 || el.vread < SAGG_V_INT2 {
        return 0;
    }
    if el.vread == SAGG_V_INT2 {
        16
    } else if el.vread == SAGG_V_INT4 {
        32
    } else {
        64
    }
}
pub unsafe fn sift_agg_elem_read_type(e: &crate::abi::spec::CSiftAggXElem, c: c_int) -> u32 {
    unsafe {
        if c < 0 || (c as usize) >= 16 {
            return 0;
        }
        let (el, cu) = (e, c as usize);
        if el.col_valid_type[cu] != 0 {
            el.col_valid_type[cu]
        } else {
            if sift_agg_elem_int_bits(e, c) > 0 {
                FLOAT8OID
            } else {
                el.col_type[cu]
            }
        }
    }
}
pub unsafe fn sift_agg_elem_late(e: *const crate::abi::spec::CSiftAggXElem, slot: c_int) -> bool {
    if e.is_null() || slot < 0 || (slot as usize) >= 16 {
        return false;
    }
    let el = unsafe { &*e };
    let su = slot as usize;
    el.col_leaf[su] != SIFT_AGG_ORD_LEAF
        && if el.r#fn >= SAGG_E_EACH {
            slot == 1 && el.vread != SAGG_V_RAW
        } else {
            el.r#fn == SAGG_E_MEMBERS && el.col_type[su] != TEXTOID
        }
}
pub unsafe fn sift_un_derive_clear(
    di: *const CSiftUnDeriveIns,
    read: *const *const c_void,
    on: *mut bool,
) {
    if di.is_null() {
        return;
    }
    unsafe {
        let d = &*di;
        let late_mask = if d.late_elem.is_null() {
            0u64
        } else {
            let (el, mut mask) = (&*d.late_elem, 0u64);
            for i in 0..(el.ncols.clamp(0, 16)) {
                if sift_agg_elem_late(d.late_elem, i) {
                    mask |= 1u64 << (i as u32);
                }
            }
            mask
        };
        sift_rs_un_derive_clear(SiftRsUnDeriveClearArgs {
            ncols: d.ncols,
            nel: d.nel,
            nderive: d.nderive,
            late_elem_mask: late_mask,
            has_late_elem: !d.late_elem.is_null(),
            nin: opt_slice(d.nin.as_ptr(), d.nderive.max(0) as usize),
            ins: opt_slice(d.r#in.as_ptr(), d.nderive.max(0) as usize),
            read_ptrs: read,
            on: opt_slice_mut(on, d.nderive.max(0) as usize),
        });
    }
}
pub unsafe fn sift_rs_un_gather_pair_vecs(
    em: *const CSiftUnEmit,
    fact: *const CSiftVec,
    elems: *const CSiftVec,
    m: u32,
) {
    if em.is_null() {
        return;
    }
    unsafe {
        let e = &*em;
        let ncols = e.ncols.max(0) as usize;
        let nel = e.nel.max(0) as usize;
        let nderive = (*e.spec).nderive.max(0) as usize;
        let flag_base = ncols + nel + nderive;
        sift_un_emit_gather_fact(em, fact, m);
        for c in 0..nel {
            if *e.eused.add(c) {
                let s = ncols + c;
                sift_vec_gather(
                    *e.out.add(s),
                    *e.out_valid.add(s),
                    *e.out_data.add(s),
                    elems.add(c),
                    e.eidx,
                    m,
                );
            }
        }
        for k in 0..(e.ntests.max(0) as usize) {
            if *e.flag_used.add(k) {
                let s = flag_base + k;
                sift_vec_gather(
                    *e.out.add(s),
                    *e.out_valid.add(s),
                    *e.out_data.add(s),
                    e.flagv.add(k),
                    e.pidx,
                    m,
                );
            }
        }
    }
}
pub unsafe fn sift_rs_un_gather_pair_tail(em: *const CSiftUnEmit, m: u32) {
    if em.is_null() {
        return;
    }
    unsafe {
        let e = &*em;
        if e.row_slot >= 0 {
            sift_un_emit_row_numbers(em, m);
        }
        if e.tid_slot >= 0 {
            let s = e.tid_slot as usize;
            sift_vec_gather(
                *e.out.add(s),
                *e.out_valid.add(s),
                *e.out_data.add(s),
                e.tidv,
                e.pidx,
                m,
            );
        }
    }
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
        let on = slice::from_raw_parts_mut(on_out, nd);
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
            let oo = slice::from_raw_parts(outer_on, nd);
            for idx in 0..nd {
                on[idx] &= oo[idx];
            }
        }
    }
}
/* ---- src/agg/unnest/plan.c bridges ---- */
pub unsafe fn sift_rs_un_computes_only_months(spec: *const CSiftAggSpec) -> bool {
    if spec.is_null() {
        return false;
    }
    unsafe {
        let s = &*spec;
        let bins = &s.bin[..s.nbins.clamp(0, 32) as usize];
        let keys = opt_slice(s.key, s.nkeys.max(0) as usize);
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
}
pub fn sift_rs_un_col_pred(
    pred_kind: u32,
    col: &CSiftAggCol,
    col_class: u32,
    exact_unnest_keys: bool,
) -> bool {
    let c = col;
    unnest_col_pred(UnnestColPredArgs {
        pred_kind,
        src: c.src,
        derive: c.derive,
        attno: c.attno as i16,
        typid: c.typid,
        scale: c.scale as i16,
        jleaf: c.jleaf,
        jtype: c.jtype,
        jmember: c.jmember as u8,
        col_class,
        agg_class: agg_class_of_oid(c.typid),
        exact_unnest_keys,
    })
}
pub unsafe fn sift_rs_un_rows_from_heap(x: *mut CSiftAggExt) {
    if x.is_null() {
        return;
    }
    unsafe {
        let xe = &mut *x;
        xe.elem.group_leaf = -1;
        let ns = xe.nstreams.clamp(0, xe.streams.len() as i32) as usize;
        for s in 0..ns {
            xe.streams[s].group_leaf = -1;
        }
    }
}
pub fn sift_rs_un_match_type(typid: u32, base_typid: u32) -> bool {
    unnest_match_type(typid, base_typid, agg_class_of_oid(typid))
}
#[derive(Debug)]
pub struct SiftRsUnPairsCostArgs {
    pub has_elem_rel: bool,
    pub elem_tuples: f64,
    pub input_rows: f64,
    pub has_dims: bool,
    pub rel_rows: f64,
    pub rel_tuples: f64,
    pub guess: f64,
    pub unnest_rows: f64,
    pub read_share: f64,
    pub res_qual: f64,
    pub heavy: c_int,
    pub cpu_operator_cost: f64,
    pub reread_cost_val: f64,
}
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
    unnest_pairs_cost(UnnestPairsCostArgs {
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
    })
}
#[derive(Debug)]
pub struct SiftRsUnRereadCostArgs {
    pub group_leaf: c_int,
    pub unheld_rows: f64,
    pub heap_rows: bool,
    pub rel_tuples: f64,
    pub rel_rows: f64,
    pub fetch_cost: f64,
    pub fn_total_cost: f64,
    pub elem_rows: f64,
    pub cpu_tuple_cost: f64,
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
    unnest_reread_cost(UnnestRereadCostArgs {
        group_leaf,
        unheld_rows,
        heap_rows,
        rel_tuples,
        rel_rows,
        fetch_cost,
        fn_total_cost,
        elem_rows,
        cpu_tuple_cost,
    })
}
pub fn sift_rs_un_native_map_cost(
    native_read_cost: f64,
    fact_rows: f64,
    elem_total_cost: f64,
    per_row: f64,
    cpu_tuple_cost: f64,
    cpu_operator_cost: f64,
) -> f64 {
    unnest_native_map_cost(
        native_read_cost,
        fact_rows,
        elem_total_cost,
        per_row,
        cpu_tuple_cost,
        cpu_operator_cost,
    )
}
/* ---- src/agg/unnest/cells.c bridges ---- */
pub fn sift_rs_un_cells_vqual_oid_ok(vartype: u32, elem_type: u32) -> bool {
    cells_vqual_array_oid_ok(
        vartype,
        elem_type,
        agg_class_of_oid(vartype),
        agg_class_of_oid(elem_type),
    )
}
pub unsafe fn sift_rs_un_cells_f2_input_ok(
    rc: *const CSiftAggCol,
    ldim: c_int,
    kdim: c_int,
    base_typid: u32,
    max_pay: c_int,
    attr_input_ok: bool,
    dims_io: &mut u64,
) -> bool {
    if rc.is_null() {
        return false;
    }
    let (c, dims_opt) = unsafe { (&*rc, { Some(&mut *dims_io) }) };
    cells_f2_input_ok(CellsF2InputOkArgs {
        src: c.src,
        derive: c.derive,
        dim: c.dim as i16,
        slot: c.slot as i16,
        base_typid,
        ldim,
        kdim,
        max_pay: max_pay as i16,
        attr_input_ok,
        dims: dims_opt,
    })
}
pub unsafe fn sift_rs_un_cells_spec_header_ok(
    spec: *const CSiftAggSpec,
    allow_vqual: bool,
    allow_month: bool,
    kdim: c_int,
    jexpr_len: c_int,
    resid_len: c_int,
    null_cast_raises: bool,
) -> bool {
    if spec.is_null() {
        return false;
    }
    unsafe {
        let sp = &*spec;
        let has_ext = !sp.ext.is_null();
        let (
            unnest,
            group_leaf,
            ntests,
            has_resid,
            elem_left,
            elem_semi,
            elem_fn,
            has_jexpr,
            nrcol,
            ncols,
            leaves,
            kinds,
            int_bits,
        ) = if has_ext {
            let x = &*sp.ext;
            let nc = x.elem.ncols.clamp(0, 16) as usize;
            let mut lf = [0i32; 16];
            let mut kd = [false; 16];
            let mut ib = [0u32; 16];
            for c in 0..nc {
                lf[c] = x.elem.col_leaf[c];
                kd[c] = x.elem.col_kind[c];
                ib[c] = sift_agg_elem_int_bits(&x.elem, c as i32) as u32;
            }
            (
                x.unnest,
                x.elem.group_leaf,
                x.ntests,
                !x.resid.is_null(),
                x.elem.left,
                x.elem.semi,
                x.elem.r#fn,
                !x.jexpr.is_null(),
                x.nrcol,
                nc,
                lf,
                kd,
                ib,
            )
        } else {
            (
                false,
                -1,
                0,
                false,
                false,
                false,
                0,
                false,
                0,
                0,
                [0; 16],
                [false; 16],
                [0; 16],
            )
        };
        cells_spec_header_ok(CellsSpecHeaderOkArgs {
            allow_vqual,
            allow_month,
            nbins: sp.nbins,
            nfuncs: sp.nfuncs,
            has_text_queries: !sp.text_queries.is_null(),
            has_jsonqual: !sp.jsonqual.is_null(),
            has_vqual: !sp.vqual.is_null(),
            has_genref: !sp.genref.is_null(),
            constant_groups: sp.constant_groups,
            lock_k: sp.lock_k,
            rows: sp.rows,
            affine: sp.affine,
            tid_range: sp.tid_range,
            has_indexqual: !sp.indexqual.is_null(),
            naggs: sp.naggs,
            nkeys: sp.nkeys,
            has_ext,
            unnest,
            group_leaf,
            ntests,
            has_resid,
            elem_left,
            elem_semi,
            null_cast_raises,
            elem_fn,
            kdim,
            has_jexpr,
            nrcol,
            jexpr_len,
            resid_len,
            max_keys: SIFT_AGG_MAX_KEYS as i32,
            col_leaves: &leaves[..ncols],
            col_kinds: &kinds[..ncols],
            col_int_bits: &int_bits[..ncols],
        })
    }
}
/* ---- src/agg/exec/scan.c bridges ---- */
pub unsafe fn sift_rs_exec_has_count_rows(spec: *const CSiftAggSpec) -> bool {
    if spec.is_null() {
        return false;
    }
    unsafe {
        let sp = &*spec;
        let aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        let kinds: Vec<u32> = aggs.iter().map(|a| a.kind).collect();
        exec_has_count_rows(&kinds)
    }
}
pub fn sift_rs_exec_rewrite_count_rows(aggs: &mut [CSiftAggCall], naggs: c_int) {
    let n = naggs.max(0) as usize;
    if aggs.is_empty() || n == 0 {
        return;
    }
    let slice = aggs;
    let mut kinds: Vec<u32> = slice.iter().map(|a| a.kind).collect();
    exec_rewrite_count_rows(&mut kinds);
    for (a, k) in slice.iter_mut().zip(kinds) {
        a.kind = k;
    }
}
pub unsafe fn sift_rs_exec_init_path_avg_probe(
    src: *const CSiftAggSpec,
    probe_out: *mut CSiftAggSpec,
    aggs_out: *mut CSiftAggCall,
) -> c_int {
    if src.is_null() || probe_out.is_null() || aggs_out.is_null() {
        return 0;
    }
    unsafe {
        let sp = &*src;
        let aggs = opt_slice(sp.agg, sp.naggs.max(0) as usize);
        let mut n = 0usize;
        for a in aggs {
            if exec_path_avg_needs_check(a.arg.jleaf, a.arg.typid, a.kind) {
                let mut base = *a;
                base.restype = FLOAT8OID;
                base.nxcols = 0;
                base.kind = SAGG_MIN;
                *aggs_out.add(n) = base;
                n += 1;
                base.kind = SAGG_MAX;
                *aggs_out.add(n) = base;
                n += 1;
            }
        }
        let mut p = *sp;
        p.agg = aggs_out;
        p.naggs = n as i32;
        p.nkeys = 0;
        p.nbins = 0;
        p.nsets = 0;
        p.ntopk = 0;
        p.nord = 0;
        p.topk = 0;
        p.lock_k = 0;
        p.par_strategy = 0;
        p.par_workers = 0;
        p.constant_groups = false;
        p.affine = false;
        p.nfuncs = 0;
        p.genref = core::ptr::null_mut();
        *probe_out = p;
        n as i32
    }
}
pub fn sift_rs_exec_path_avg_bounds_ok(n: c_int, nulls: &[bool], vals: &[f64]) -> bool {
    let _len = n.max(0) as usize;
    let (ns, vs) = (nulls, vals);
    exec_path_avg_bounds_ok(ns, vs)
}
pub unsafe fn sift_rs_un_matches_native(
    x: &CSiftAggExt,
    base_rcol: *const u32,
    base_dim: *const u32,
) -> bool {
    unsafe {
        let xe = x;
        let nr = xe.nrcol.max(0) as usize;
        let br = opt_slice(base_rcol, nr);
        for (i, &bt) in br.iter().enumerate() {
            if xe.rcol[i].src == SAGG_SRC_ATTR
                && !unnest_match_type(xe.rcol[i].typid, bt, agg_class_of_oid(xe.rcol[i].typid))
            {
                return false;
            }
        }
        let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
        let bd = opt_slice(base_dim, nd * SIFT_STAR_MAX_KEYS);
        for d in 0..nd {
            let dim = &xe.dim[d];
            let nk = dim.nkeys.clamp(0, SIFT_STAR_MAX_KEYS as i32) as usize;
            for k in 0..nk {
                if dim.kx[k] == 0
                    && dim.fsrc[k] == SAGG_SRC_ATTR
                    && !unnest_match_type(
                        dim.ftype[k],
                        bd[d * SIFT_STAR_MAX_KEYS + k],
                        agg_class_of_oid(dim.ftype[k]),
                    )
                {
                    return false;
                }
            }
        }
        true
    }
}
pub fn sift_rs_un_key_leaf(
    k: &CSiftAggCol,
    elem: &crate::abi::spec::CSiftAggXElem,
    index_card_leaf: c_int,
) -> c_int {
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
