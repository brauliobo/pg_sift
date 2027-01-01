use crate::abi::spec::{CSiftAggExt, CSiftAggScanStats, CSiftAggSpec, CSiftAggXElem, SIFT_STAR_MAX_DIMS};
use crate::common::{agg_class_of_oid, opt_slice};
use crate::consts::{SIFT_AGG_MAX_DERIVE, SIFT_AGG_XFLAG_VATT, SIFT_AGG_XTESTS};
use crate::host::{sift_rs_un_bs_set_all, sift_rs_un_gather_dict_strview};
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::scan::gather::gather_rows;
use crate::scan::stats::CSiftAggParWorkerStats;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::plan::abi_star::CSiftStarDim;
use crate::shared::plan::consts::SSC_INT;
use crate::unnest::leaf::CPgInterval;
use crate::unnest::plan::{CSiftUnDeriveIns, CSiftUnEmit, sift_agg_elem_late};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SVEC_DICT32, SVEC_STRVIEW};
use sift_agg_exec::agg_tail::{
    array_elem_type_ok, cells_f2_classify_key, exists_types_compatible, filter_dist_only_notnull, is_plain_date_col,
    rdim_iv_pay_ok, recfn_col_vec_type, recfn_value_cast_fn, test_dim_rcol_attr_ok,
};
pub use sift_pg_base::abi::consts::SVD_PG_EXPR;
use sift_pg_base::abi::consts::{SAGG_SRC_ELEM, SIFT_STAR_MAX_PAY};
/// Prefix of `SiftAggPgExpr` (`src/agg/expr/pg.h`) through `nin` (offset 64).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftAggPgExprHead {
    pub cx: *mut sift_abi::HostMemCtx,
    pub result_cx: *mut sift_abi::HostMemCtx,
    pub restype: u32,
    pub res_of: u32,
    pub res_native: bool,
    pub eval_typlen: i16,
    pub eval_byval: bool,
    pub res_typlen: i16,
    pub res_typbyval: bool,
    pub state: *mut c_void,
    pub econtext: *mut sift_abi::PgExprContext,
    pub slot: *mut sift_abi::HostSlot,
    pub nin: c_int,
}
/* ---- 1. Direct C-ABI exports for month_shift.c & pairs_host.c (0 C lines!) ---- */
pub unsafe fn sift_agg_ldim_keys_unique(d: &CSiftStarDim) -> bool {
    if d.shape.nkeys == 0 {
        return d.nrows <= 1;
    }
    if d.dense || d.unique_keys {
        return true;
    }
    unsafe {
        let nrows = d.nrows as usize;
        let head = opt_slice(d.head, d.ht_cap as usize);
        let next = opt_slice(d.next, nrows);
        let null0 = opt_slice(d.null[0], nrows);
        let col0 = opt_slice(d.col[0], nrows);
        for &h in head {
            if h == 0 || next[(h - 1) as usize] == 0 {
                continue;
            }
            let mut ra = h;
            while ra != 0 {
                let a = (ra - 1) as usize;
                if null0[a] == 0 {
                    let mut rb = next[a];
                    while rb != 0 {
                        let b = (rb - 1) as usize;
                        if null0[b] == 0 && col0[a] == col0[b] {
                            return false;
                        }
                        rb = next[b];
                    }
                }
                ra = next[a];
            }
        }
        true
    }
}
pub unsafe extern "C" fn sift_agg_rdim_shift_interval(
    dim: *const CSiftStarDim,
    pay: c_int,
    row: u32,
    out: *mut CPgInterval,
) -> bool {
    if dim.is_null() || out.is_null() || pay < 0 || (pay as usize) >= SIFT_STAR_MAX_PAY {
        return false;
    }
    unsafe {
        let d = &*dim;
        let (p, r) = (pay as usize, row as usize);
        if d.rows().pay_null(p, r) {
            return false;
        }
        let bits = d.rows().pay_bits(p, r);
        if d.shape.pcls[p] == SSC_INT {
            *out = CPgInterval { time: 0, day: bits as i32, month: 0 };
        } else {
            sift_pg_base::guard::copy_opt(
                d.arena.add(bits as usize).cast::<u8>(),
                out.cast::<u8>(),
                core::mem::size_of::<CPgInterval>(),
            );
        }
        true
    }
}
pub unsafe fn sift_un_emit_derive_ins(em: *const CSiftUnEmit) -> CSiftUnDeriveIns {
    let mut di = CSiftUnDeriveIns {
        ncols: 0,
        nel: 0,
        nderive: 0,
        late_elem: ptr::null(),
        nin: [0; SIFT_AGG_MAX_DERIVE],
        r#in: [ptr::null(); SIFT_AGG_MAX_DERIVE],
    };
    if em.is_null() {
        return di;
    }
    unsafe {
        let e = &*em;
        let sp = &*e.spec;
        let nd = sp.nderive.clamp(0, SIFT_AGG_MAX_DERIVE as i32) as usize;
        di.ncols = e.ncols;
        di.nel = e.nel;
        di.nderive = sp.nderive;
        let (pgs, pgslots, ariths) = (opt_slice(e.pg, nd), opt_slice(e.pgslot, nd), opt_slice(e.arith, nd));
        for k in 0..nd {
            if sp.derive[k].kind == SVD_PG_EXPR {
                let pge = &*pgs[k].cast::<CSiftAggPgExprHead>();
                di.nin[k] = pge.nin;
                di.r#in[k] = pgslots[k];
            } else {
                di.nin[k] = ariths[k].nin;
                di.r#in[k] = ariths[k].r#in.as_ptr();
            }
        }
    }
    di
}
/* ---- 2. Bridges for month_shift.c, cells.c, recordset.c, exists_lookup.c, array_test.c, test_dim.c ---- */
#[inline]
fn col_is_plain_date(c: &CSiftAggCol) -> bool {
    is_plain_date_col(c.derive, c.src, c.attno, c.scale, c.jleaf, c.jtype, c.jsonb_cast, c.jmember, c.jint, c.typid)
}
pub fn sift_rs_un_is_plain_date_col(dc: &CSiftAggCol) -> bool {
    col_is_plain_date(dc)
}
pub fn sift_rs_un_single_date_col(cols: &[CSiftAggCol]) -> c_int {
    let mut found: c_int = 0;
    for (i, c) in cols.iter().enumerate() {
        if col_is_plain_date(c) {
            if found != 0 {
                return 0;
            }
            found = (i as i32) + 1;
        }
    }
    found
}
pub fn sift_rs_un_rdim_iv_pay(xe: &CSiftAggExt, rdim: c_int, attno: c_int) -> c_int {
    if rdim < 0 || rdim >= xe.ndims || attno < 1 || attno > xe.nrcol || (attno as usize) > xe.rcol.len() {
        return -1;
    }
    let ic = &xe.rcol[(attno - 1) as usize];
    let rd = &xe.dim[rdim as usize];
    let ptype = if ic.slot >= 0 && (ic.slot as usize) < SIFT_STAR_MAX_PAY { rd.ptype[ic.slot as usize] } else { 0 };
    if rdim_iv_pay_ok(ic.derive, ic.src, ic.dim, rdim, ic.slot, ic.typid, ic.scale, rd.mode, rd.npay, ptype) {
        ic.slot
    } else {
        -1
    }
}
pub fn sift_rs_un_filter_dist_only_notnull(spec: &CSiftAggSpec, fclause_1based: c_int) -> bool {
    let fcs: Vec<c_int> = spec.calls.iter().map(|a| a.fclause).collect();
    let ks: Vec<u32> = spec.calls.iter().map(|a| a.kind).collect();
    filter_dist_only_notnull(fclause_1based, &fcs, &ks)
}
pub fn sift_rs_un_ext_elem_slots(xe: &CSiftAggExt) -> u64 {
    let mut mask = 0u64;
    let nr = xe.nrcol.clamp(0, xe.rcol.len() as i32) as usize;
    for rc in &xe.rcol[..nr] {
        if rc.src == SAGG_SRC_ELEM && rc.derive == 0 && rc.slot >= 0 && rc.slot < 64 {
            mask |= 1u64 << (rc.slot as u32);
        }
    }
    let nd = xe.ndims.clamp(0, SIFT_STAR_MAX_DIMS as i32) as usize;
    for d in 0..nd {
        let dim = &xe.dim[d];
        let nk = dim.nkeys.clamp(0, 8) as usize;
        for k in 0..nk {
            if dim.fsrc[k] == SAGG_SRC_ELEM && dim.fslot[k] >= 0 && dim.fslot[k] < 64 {
                mask |= 1u64 << (dim.fslot[k] as u32);
            }
        }
    }
    mask
}
#[derive(Debug)]
pub struct SiftRsUnCellsClassifyKeyArgs<'a0> {
    pub k: &'a0 CSiftAggCol,
    pub allow_month: bool,
    pub rdim: c_int,
    pub ldim: c_int,
    pub kdim: c_int,
    pub is_native: bool,
    pub is_generic: bool,
    pub has_bin: bool,
    pub attr_key_ok: bool,
}
pub fn sift_rs_un_cells_classify_key(
    SiftRsUnCellsClassifyKeyArgs {
        k,
        allow_month,
        rdim,
        ldim,
        kdim,
        is_native,
        is_generic,
        has_bin,
        attr_key_ok,
    }: SiftRsUnCellsClassifyKeyArgs<'_>,
) -> u32 {
    let col = k;
    cells_f2_classify_key(
        allow_month,
        rdim,
        ldim,
        kdim,
        col.derive,
        col.src,
        col.dim,
        col.scale,
        is_native,
        is_generic,
        has_bin,
        attr_key_ok,
    ) as u32
}
pub fn sift_rs_un_recfn_cast_fn(vread: u32, typid: u32) -> u32 {
    recfn_value_cast_fn(vread, typid)
}
pub fn sift_rs_un_recfn_col_type(typid: u32) -> u32 {
    recfn_col_vec_type(typid, agg_class_of_oid(typid))
}
pub fn sift_rs_un_exists_types_compat(fn_type: u32, fn_base: u32, lk_type: u32, lk_base: u32) -> bool {
    exists_types_compatible(fn_type, fn_base, lk_type, lk_base)
}
pub fn sift_rs_un_array_elem_type_ok(typid: u32) -> bool {
    array_elem_type_ok(typid)
}
pub fn sift_rs_un_test_dim_rcol_attr_ok(rc: &CSiftAggCol, is_json_vatt: bool) -> bool {
    let c = rc;
    test_dim_rcol_attr_ok(c.src, c.jmember, c.jint, c.jleaf, c.jtype, is_json_vatt, c.typid)
}
/* ---- 3. Pairs gather / late mask helpers (`pairs_host.c`) ---- */
pub unsafe fn sift_rs_un_late_elem_mask(e: *const CSiftAggXElem) -> u64 {
    unsafe {
        if e.is_null() {
            return 0;
        }
        let el = &*e;
        let nc = el.ncols.clamp(0, 64);
        let mut mask = 0u64;
        for i in 0..nc {
            if sift_agg_elem_late(el, i) {
                mask |= 1u64 << (i as u32);
            }
        }
        mask
    }
}
#[derive(Debug)]
pub struct SiftRsUnPairsGatherArgs {
    pub ncols: c_int,
    pub nel: c_int,
    pub eused: u32,
    pub pipe_types: *const u32,
    pub out: *const *mut CSiftVec,
    pub out_valid: *const *mut u64,
    pub out_data: *const *mut c_void,
    pub fact: *const CSiftVec,
    pub elems: *const CSiftVec,
    pub pidx: *const u32,
    pub eidx: *const u32,
    pub bs: *mut crate::abi::vec::CSiftBatchSel,
    pub m: u32,
}
pub unsafe fn sift_rs_un_pairs_gather(
    SiftRsUnPairsGatherArgs {
        ncols,
        nel,
        eused,
        pipe_types,
        out,
        out_valid,
        out_data,
        fact,
        elems,
        pidx,
        eidx,
        bs,
        m,
    }: SiftRsUnPairsGatherArgs,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (nc, ne) = (ncols.max(0) as usize, nel.max(0) as usize);
        let total = nc + ne;
        let (outs, out_valids, out_datas, facts, elem_s, ptypes) = (
            opt_slice(out, total),
            opt_slice(out_valid, total),
            opt_slice(out_data, total),
            opt_slice(fact, nc),
            opt_slice(elems, ne),
            opt_slice(pipe_types, total),
        );
        for i in 0..nc {
            gather_rows(
                outs[i].cast::<core::mem::MaybeUninit<_>>().as_mut(),
                out_valids[i].cast::<[_; _]>().as_mut(),
                sift_pg_base::pg::borrow::PgRef::from_raw(out_datas[i].cast()),
                Some(&facts[i]),
                opt_slice(pidx, crate::scan::gather::gather_len(m)?),
                m,
            )?;
        }
        for (c, ev) in elem_s.iter().enumerate() {
            if ((eused >> (c as u32)) & 1) == 0 {
                continue;
            }
            let s = nc + c;
            if ev.ty() == SVEC_DICT32 && !ev.dict_ptr().is_null() && ptypes[s] == SVEC_STRVIEW {
                sift_rs_un_gather_dict_strview(outs[s], out_valids[s], out_datas[s], ev, eidx, m);
            } else {
                gather_rows(
                    outs[s].cast::<core::mem::MaybeUninit<_>>().as_mut(),
                    out_valids[s].cast::<[_; _]>().as_mut(),
                    sift_pg_base::pg::borrow::PgRef::from_raw(out_datas[s].cast()),
                    Some(ev),
                    opt_slice(eidx, crate::scan::gather::gather_len(m)?),
                    m,
                )?;
            }
        }
        sift_rs_un_bs_set_all(bs, m);
    }
    Ok(())
}
pub fn sift_rs_un_non_attr_slot(
    col: &CSiftAggCol,
    ncols: c_int,
    nel: c_int,
    nderive: c_int,
    flag_used: Option<&mut [bool]>,
    eused: Option<&mut [bool]>,
) -> c_int {
    if col.src == SAGG_SRC_ATTR
        && col.derive == 0
        && col.jleaf == 0
        && col.attno >= SIFT_AGG_XFLAG_VATT
        && col.attno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS as i32
    {
        let k = col.attno - SIFT_AGG_XFLAG_VATT;
        if let Some(fu) = flag_used {
            fu[k as usize] = true;
        }
        return ncols + nel + nderive + k;
    }
    if col.derive > 0 {
        return ncols + nel + col.derive - 1;
    }
    if col.src == SAGG_SRC_ELEM {
        if let Some(eu) = eused
            && col.slot >= 0
        {
            eu[col.slot as usize] = true;
        }
        return ncols + col.slot;
    }
    -1
}
/* ---- 5. Parallel scan stats & engine init (`par/node_pg.c`, `par/exec_pg_ext.c`) ---- */
pub fn sift_rs_par_accum_worker_to_scan_stats(st: &mut CSiftAggScanStats, s: &CSiftAggParWorkerStats) {
    st.heap_reread_rows = st.heap_reread_rows.wrapping_add(s.heap_reread_rows);
    st.heap_vet_rows = st.heap_vet_rows.wrapping_add(s.heap_vet_rows);
    st.heap_rows_dead = st.heap_rows_dead.wrapping_add(s.heap_rows_dead);
    st.heap_vet_blocks = st.heap_vet_blocks.wrapping_add(s.heap_vet_blocks);
    st.rows = st.rows.wrapping_add(s.rows_scanned);
    st.grans = st.grans.wrapping_add(s.grans_scanned);
    st.grans_pruned_zone = st.grans_pruned_zone.wrapping_add(s.grans_pruned_zone);
    st.grans_pruned_skip = st.grans_pruned_skip.wrapping_add(s.grans_pruned_skip);
    st.grans_pruned_dict = st.grans_pruned_dict.wrapping_add(s.grans_pruned_dict);
    for (dst, &src) in st.heap_vet_why.iter_mut().zip(s.heap_vet_why.iter()) {
        *dst = dst.wrapping_add(src);
    }
}
