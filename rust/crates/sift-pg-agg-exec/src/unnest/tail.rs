use crate::abi::spec::{
    CSiftAggExt, CSiftAggScanStats, CSiftAggSpec, CSiftAggXElem, SIFT_STAR_MAX_DIMS,
};
use crate::common::{agg_class_of_oid, opt_slice};
use crate::consts::{SIFT_AGG_MAX_DERIVE, SIFT_AGG_XFLAG_VATT, SIFT_AGG_XTESTS, SIFT_TOURN_MAX_K};
use crate::host::{sift_rs_un_bs_set_all, sift_rs_un_gather_dict_strview};
use crate::par::wordsink::SAGG_SRC_ATTR;
use crate::scan::gather::sift_vec_gather;
use crate::scan::stats::CSiftAggParWorkerStats;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::shared::exec_vexpr_expr_str::CSiftAggCol;
use crate::shared::plan::abi_star::CSiftStarDim;
use crate::shared::plan::consts::SSC_INT;
use crate::unnest::leaf::CPgInterval;
use crate::unnest::plan::{CSiftUnDeriveIns, CSiftUnEmit, sift_agg_elem_late};
use core::ffi::{c_int, c_void};
use core::{ptr, slice};
use sift_abi::agg::{SVEC_DICT32, SVEC_STRVIEW};
use sift_agg_exec::agg_tail::{
    CellsF2ClassifyKeyArgs, IsPlainDateColArgs, RdimIvPayOkArgs, array_elem_type_ok,
    cells_f2_classify_key, exists_types_compatible, filter_dist_only_notnull, is_plain_date_col,
    par_groups_est_split, rdim_iv_pay_ok, recfn_col_vec_type, recfn_value_cast_fn,
    test_dim_rcol_attr_ok, topn_partition_payload, topn_tournament_rows, two_key_input_dim_ok,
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
/// Mirror of `SiftUnArith` (`src/agg/two/ffi.h`, `SIFT_AGG_MAX_CASE + 1 == 5`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CSiftUnArithHdr {
    pub nin: c_int,
    pub r#in: [c_int; 5],
    pub f64_flags: [bool; 5],
}
#[inline]
fn star_pay_null(d: &CSiftStarDim, pay: usize, row: usize) -> bool {
    unsafe {
        if d.dense {
            ((*d.dnull[pay].add(row >> 6) >> (row & 63)) & 1) != 0
        } else {
            *d.null[d.shape.nkeys as usize + pay].add(row) != 0
        }
    }
}
#[inline]
fn star_pay_bits(d: &CSiftStarDim, pay: usize, row: usize) -> u64 {
    unsafe {
        if !d.dense {
            return *d.col[d.shape.nkeys as usize + pay].add(row);
        }
        let width = if d.shape.pcls[pay] == SSC_INT && d.shape.pwidth[pay] != 0 {
            d.shape.pwidth[pay]
        } else {
            8
        };
        let p = d.dpay[pay];
        match width {
            1 => (*p.cast::<i8>().add(row)) as i64 as u64,
            2 => (*p.cast::<i16>().add(row)) as i64 as u64,
            4 => (*p.cast::<i32>().add(row)) as i64 as u64,
            _ => *p.cast::<u64>().add(row),
        }
    }
}
/* ---- 1. Direct C-ABI exports for month_shift.c & pairs_host.c (0 C lines!) ---- */
pub unsafe fn sift_agg_ldim_keys_unique(dim: *const CSiftStarDim) -> bool {
    if dim.is_null() {
        return true;
    }
    unsafe {
        let d = &*dim;
        if d.shape.nkeys == 0 {
            return d.nrows <= 1;
        }
        if d.dense || d.unique_keys {
            return true;
        }
        let head = opt_slice(d.head, d.ht_cap as usize);
        let next = d.next;
        let null0 = d.null[0];
        let col0 = d.col[0];
        for &h in head {
            if h == 0 || *next.add((h - 1) as usize) == 0 {
                continue;
            }
            let mut ra = h;
            while ra != 0 {
                let a = (ra - 1) as usize;
                if *null0.add(a) == 0 {
                    let mut rb = *next.add(a);
                    while rb != 0 {
                        let b = (rb - 1) as usize;
                        if *null0.add(b) == 0 && *col0.add(a) == *col0.add(b) {
                            return false;
                        }
                        rb = *next.add(b);
                    }
                }
                ra = *next.add(a);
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
        if star_pay_null(d, p, r) {
            return false;
        }
        let bits = star_pay_bits(d, p, r);
        if d.shape.pcls[p] == SSC_INT {
            *out = CPgInterval {
                time: 0,
                day: bits as i32,
                month: 0,
            };
        } else {
            ptr::copy_nonoverlapping(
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
        for k in 0..nd {
            let pg = sp.derive[k].kind == SVD_PG_EXPR;
            if pg {
                let pge = (*e.pg.add(k)).cast::<CSiftAggPgExprHead>();
                di.nin[k] = (*pge).nin;
                di.r#in[k] = *e.pgslot.add(k);
            } else {
                let ar = e.arith.cast::<CSiftUnArithHdr>().add(k);
                di.nin[k] = (*ar).nin;
                di.r#in[k] = (*ar).r#in.as_ptr();
            }
        }
    }
    di
}
/* ---- 2. Bridges for month_shift.c, cells.c, recordset.c, exists_lookup.c, array_test.c, test_dim.c ---- */
#[inline]
fn col_is_plain_date(c: &CSiftAggCol) -> bool {
    is_plain_date_col(IsPlainDateColArgs {
        derive: c.derive,
        src: c.src,
        attno: c.attno,
        scale: c.scale,
        jleaf: c.jleaf,
        jtype: c.jtype,
        jsonb_cast: c.jsonb_cast,
        jmember: c.jmember,
        jint: c.jint,
        typid: c.typid,
    })
}
pub unsafe fn sift_rs_un_is_plain_date_col(dc: *const CSiftAggCol) -> bool {
    unsafe { dc.as_ref().is_some_and(col_is_plain_date) }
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
pub unsafe fn sift_rs_un_rdim_iv_pay(x: *const CSiftAggExt, rdim: c_int, attno: c_int) -> c_int {
    if x.is_null() {
        return -1;
    }
    unsafe {
        let xe = &*x;
        if rdim < 0
            || rdim >= xe.ndims
            || attno < 1
            || attno > xe.nrcol
            || (attno as usize) > xe.rcol.len()
        {
            return -1;
        }
        let ic = &xe.rcol[(attno - 1) as usize];
        let rd = &xe.dim[rdim as usize];
        let ptype = if ic.slot >= 0 && (ic.slot as usize) < SIFT_STAR_MAX_PAY {
            rd.ptype[ic.slot as usize]
        } else {
            0
        };
        if rdim_iv_pay_ok(RdimIvPayOkArgs {
            derive: ic.derive,
            src: ic.src,
            dim: ic.dim,
            rdim,
            slot: ic.slot,
            typid: ic.typid,
            scale: ic.scale,
            rdim_mode: rd.mode,
            rdim_npay: rd.npay,
            rdim_ptype: ptype,
        }) {
            ic.slot
        } else {
            -1
        }
    }
}
pub unsafe fn sift_rs_un_two_key_dim_input(
    col: *const CSiftAggCol,
    lookup_dims: u32,
    key_lookup_dims: *mut u32,
) -> bool {
    if col.is_null() || key_lookup_dims.is_null() {
        return false;
    }
    unsafe {
        let c = &*col;
        if two_key_input_dim_ok(
            c.derive,
            c.src,
            c.dim,
            lookup_dims,
            c.slot,
            SIFT_STAR_MAX_PAY as i32,
        ) {
            *key_lookup_dims |= 1u32 << (c.dim as u32);
            return true;
        }
        false
    }
}
pub unsafe fn sift_rs_un_filter_dist_only_notnull(
    spec: *const CSiftAggSpec,
    fclause_1based: c_int,
) -> bool {
    if spec.is_null() {
        return false;
    }
    let aggs = unsafe {
        let sp = &*spec;
        opt_slice(sp.agg, sp.naggs.max(0) as usize)
    };
    let fcs: Vec<c_int> = aggs.iter().map(|a| a.fclause).collect();
    let ks: Vec<u32> = aggs.iter().map(|a| a.kind).collect();
    filter_dist_only_notnull(fclause_1based, &fcs, &ks)
}
pub unsafe fn sift_rs_un_ext_elem_slots(x: *const CSiftAggExt) -> u64 {
    if x.is_null() {
        return 0;
    }
    let xe = unsafe { &*x };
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
    cells_f2_classify_key(CellsF2ClassifyKeyArgs {
        allow_month,
        rdim,
        ldim,
        kdim,
        derive: col.derive,
        src: col.src,
        dim: col.dim,
        scale: col.scale,
        is_native,
        is_generic,
        has_bin,
        attr_key_ok,
    }) as u32
}
pub fn sift_rs_un_recfn_cast_fn(vread: u32, typid: u32) -> u32 {
    recfn_value_cast_fn(vread, typid)
}
pub fn sift_rs_un_recfn_col_type(typid: u32) -> u32 {
    recfn_col_vec_type(typid, agg_class_of_oid(typid))
}
pub fn sift_rs_un_exists_types_compat(
    fn_type: u32,
    fn_base: u32,
    lk_type: u32,
    lk_base: u32,
) -> bool {
    exists_types_compatible(fn_type, fn_base, lk_type, lk_base)
}
pub fn sift_rs_un_array_elem_type_ok(typid: u32) -> bool {
    array_elem_type_ok(typid)
}
pub fn sift_rs_un_test_dim_rcol_attr_ok(rc: &CSiftAggCol, is_json_vatt: bool) -> bool {
    let c = rc;
    test_dim_rcol_attr_ok(
        c.src,
        c.jmember,
        c.jint,
        c.jleaf,
        c.jtype,
        is_json_vatt,
        c.typid,
    )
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
            if sift_agg_elem_late(e, i) {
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
) {
    unsafe {
        let nc = ncols.max(0) as usize;
        let ne = nel.max(0) as usize;
        for i in 0..nc {
            sift_vec_gather(
                *out.add(i),
                *out_valid.add(i),
                *out_data.add(i),
                fact.add(i),
                pidx,
                m,
            );
        }
        for c in 0..ne {
            if ((eused >> (c as u32)) & 1) == 0 {
                continue;
            }
            let s = nc + c;
            let ev = &*elems.add(c);
            if ev.r#type == SVEC_DICT32 && !ev.dict.is_null() && *pipe_types.add(s) == SVEC_STRVIEW
            {
                sift_rs_un_gather_dict_strview(
                    *out.add(s),
                    *out_valid.add(s),
                    *out_data.add(s),
                    ev,
                    eidx,
                    m,
                );
            } else {
                sift_vec_gather(
                    *out.add(s),
                    *out_valid.add(s),
                    *out_data.add(s),
                    ev,
                    eidx,
                    m,
                );
            }
        }
        sift_rs_un_bs_set_all(bs, m);
    }
}
pub unsafe fn sift_rs_un_non_attr_slot(
    c: *const CSiftAggCol,
    ncols: c_int,
    nel: c_int,
    nderive: c_int,
    flag_used: *mut bool,
    eused: *mut bool,
) -> c_int {
    if c.is_null() {
        return -1;
    }
    unsafe {
        let col = &*c;
        if col.src == SAGG_SRC_ATTR
            && col.derive == 0
            && col.jleaf == 0
            && col.attno >= SIFT_AGG_XFLAG_VATT
            && col.attno < SIFT_AGG_XFLAG_VATT + SIFT_AGG_XTESTS as i32
        {
            let k = col.attno - SIFT_AGG_XFLAG_VATT;
            if !flag_used.is_null() {
                *flag_used.add(k as usize) = true;
            }
            return ncols + nel + nderive + k;
        }
        if col.derive > 0 {
            return ncols + nel + col.derive - 1;
        }
        if col.src == SAGG_SRC_ELEM {
            if !eused.is_null() && col.slot >= 0 {
                *eused.add(col.slot as usize) = true;
            }
            return ncols + col.slot;
        }
        -1
    }
}
/* ---- 4. Top-N helpers (`topn/node.c`, `topn/tbl_src.c`) ---- */
pub unsafe fn sift_rs_topn_tournament_rows(limit: i64, offset: i64, rows_out: *mut u64) -> bool {
    let Some(r) = topn_tournament_rows(limit, offset, SIFT_TOURN_MAX_K as i64) else {
        return false;
    };
    unsafe { sift_pg_base::guard::write_opt(rows_out, r) };
    true
}
pub unsafe fn sift_rs_topn_partition_payload(
    attnos: *const i16,
    nattrs: c_int,
    key_att: &[i16],
    nkeys: c_int,
    keycol_out: *mut c_int,
    payload_out: *mut i16,
    payload_pos_out: *mut c_int,
) -> c_int {
    let na = nattrs.max(0) as usize;
    let _nk = nkeys.max(0) as usize;
    if na == 0 {
        return 0;
    }
    unsafe {
        let at = slice::from_raw_parts(attnos, na);
        let ka = key_att;
        let kc = slice::from_raw_parts_mut(keycol_out, na);
        let po = slice::from_raw_parts_mut(payload_out, na);
        let pp = slice::from_raw_parts_mut(payload_pos_out, na);
        topn_partition_payload(at, ka, kc, po, pp) as i32
    }
}
/* ---- 5. Parallel scan stats & engine init (`par/node_pg.c`, `par/exec_pg_ext.c`) ---- */
pub unsafe fn sift_rs_par_accum_worker_to_scan_stats(
    stats: *mut CSiftAggScanStats,
    ws: *const CSiftAggParWorkerStats,
) {
    if stats.is_null() || ws.is_null() {
        return;
    }
    unsafe {
        let st = &mut *stats;
        let s = &*ws;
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
}
pub unsafe fn sift_rs_par_groups_est_split(
    groups_est: u64,
    radix_nparts: u32,
    share: u64,
    scan_group_bytes: u64,
    part_out: *mut u32,
    scan_out: *mut u32,
) {
    let (p, s) = par_groups_est_split(groups_est, radix_nparts, share, scan_group_bytes);
    unsafe {
        sift_pg_base::guard::write_opt(part_out, p as u32);
        sift_pg_base::guard::write_opt(scan_out, s as u32);
    }
}
