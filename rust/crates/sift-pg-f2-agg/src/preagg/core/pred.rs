use super::abi::{
    CPartBind, CPgNodeView, SIFT_AGG_BQ_RELID, SIFT_AGG_JB_VATT, SIFT_AGG_JINT_VATT,
    SIFT_AGG_JMEMBER_VATT, SIFT_AGG_JTEXT_VATT, SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT,
};
use super::host::{
    offer_leaf_of, pg_alloc_cur, pg_env, pg_list_len, pg_list_nth, pp_expr_array_values,
    pp_expr_btree_strategy, pp_expr_commutator, pp_expr_element_type, pp_expr_pred_key_value,
    pp_rel_attno, sift_f2e_pg_gran_hdr_chunk_no_overflow,
};
pub(crate) use super::pred_vqual::{
    sift_agg_preagg_vqual_compile, sift_agg_preagg_vqual_implied, sift_agg_preagg_vqual_month,
    sift_agg_preagg_vqual_zone,
};
use super::{sift_agg_preagg_path_count, sift_agg_preagg_row_dim};
use crate::common::call_eb;
pub(super) use crate::consts::PQ_OR;
use crate::consts::PREAGG_QUAL_MAX_LEAVES;
pub(super) use crate::consts::{PQ_AND, PQ_PRED};
use crate::preagg::elem::preds::{sift_agg_preagg_dim_passes, sift_agg_preagg_pred_on_dim};
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::preagg::time::{CSiftPreaggQual, sift_agg_preagg_time_bound_qual};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTIN,
    SIFT_COL_CMP_NOTNULL, SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLT_TEXT,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
use sift_f2_agg::map_preagg::contract_emit::{SAGG_C_TEXT, agg_class_for_oid};
use sift_f2_agg::preagg_pred::{zone_all_float, zone_all_int};
use sift_host::SiftError;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
pub(super) use sift_pg_base::abi::consts::{BTEQUAL_STRAT, COL_STRAT_NE};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::storage::l0::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue, SiftZone,
};
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
#[inline]
const fn int_pair(a: u32, b: u32) -> bool {
    matches!(a, INT2OID | INT4OID | INT8OID) && matches!(b, INT2OID | INT4OID | INT8OID)
}
#[inline]
pub(crate) const fn vatt_is_json(att: c_int) -> bool {
    att >= SIFT_AGG_JVIRT_VATT
}
#[inline]
pub(crate) const fn vatt_is_member(att: c_int) -> bool {
    att >= SIFT_AGG_JMEMBER_VATT
}
#[inline]
pub(crate) const fn vatt_leaf(att: c_int) -> c_int {
    (att - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN
}
#[inline]
const fn col_has_kinds(d: &SiftColDef) -> bool {
    d.lanes > 1
}
#[inline]
pub(super) fn col_has_path(d: &SiftColDef) -> bool {
    !d.path.is_null() && unsafe { *d.path != 0 }
}
pub(super) use crate::preagg::core::cost_memo::nv as node_view;
fn qual_var(n: *const c_void) -> Option<(CPgNodeView, c_int, bool)> {
    let v = node_view(n, true);
    if v.kind != 5 || v.varlevelsup != 0 {
        return None;
    }
    let att = v.subkind;
    if !vatt_is_json(att) {
        if v.varno != SIFT_AGG_BQ_RELID as i32 || att <= 0 {
            return None;
        }
        return matches!(
            v.typid,
            INT2OID
                | INT4OID
                | INT8OID
                | DATEOID
                | TIMESTAMPOID
                | TIMESTAMPTZOID
                | BOOLOID
                | TEXTOID
                | VARCHAROID
        )
        .then_some((v, att, false));
    }
    if vatt_is_member(att) {
        return None;
    }
    let base = att - vatt_leaf(att);
    if (base == SIFT_AGG_JTEXT_VATT && v.typid == TEXTOID)
        || (base == SIFT_AGG_JB_VATT && v.typid == BOOLOID)
    {
        return Some((v, 0, false));
    }
    if base == SIFT_AGG_JINT_VATT && int_pair(v.typid, v.typid) {
        return Some((v, 0, true));
    }
    None
}
#[inline]
fn types_compat(vtype: u32, ctype: u32) -> bool {
    ctype == vtype
        || int_pair(vtype, ctype)
        || (agg_class_for_oid(vtype) == SAGG_C_TEXT && agg_class_for_oid(ctype) == SAGG_C_TEXT)
}
unsafe fn compare_qual(op: &CPgNodeView, q: &mut CSiftPreaggQual) -> Result<bool, SiftError> {
    use sift_pg_f2_storage::consts::OPS;
    unsafe {
        if pg_list_len(op.args.cast()) != 2 {
            return Ok(false);
        }
        let a0 = pg_list_nth(op.args.cast(), 0);
        let a1 = pg_list_nth(op.args.cast(), 1);
        let mut opno = op.opno;
        let (v, attno, is_jint, knode) = if let Some((v, a, j)) = qual_var(a0) {
            (v, a, j, a1)
        } else if let Some((v, a, j)) = qual_var(a1) {
            opno = call_eb(|eb| pp_expr_commutator(opno, eb))?.unwrap_or(0);
            (v, a, j, a0)
        } else {
            return Ok(false);
        };
        if opno == 0 {
            return Ok(false);
        }
        let kv = node_view(knode, false);
        if kv.kind != 6 || kv.flag || !types_compat(v.typid, kv.typid) {
            return Ok(false);
        }
        let Some(strat) = call_eb(|eb| pp_expr_btree_strategy(opno, v.typid, true, false, eb))?
        else {
            return Ok(false);
        };
        if strat <= 0 || (strat as usize) >= OPS.len() {
            return Ok(false);
        }
        let _ = call_eb(|eb| {
            pp_expr_pred_key_value(kv.typid, kv.constval, ptr::addr_of_mut!(q.val), eb)
        })?;
        q.r#type = v.typid;
        q.attno = attno;
        q.is_jint = is_jint;
        q.pred = SiftColPred {
            col: if attno > 0 { 0 } else { vatt_leaf(v.subkind) },
            op: OPS[strat as usize],
            nvals: 1,
            vals: ptr::addr_of!(q.val),
            collid: op.collid,
            exc_pass: false,
        };
        Ok(true)
    }
}
pub(super) unsafe fn in_list_qual(
    sa: &CPgNodeView,
    q: &mut CSiftPreaggQual,
) -> Result<bool, SiftError> {
    unsafe {
        if pg_list_len(sa.args.cast()) != 2 {
            return Ok(false);
        }
        let Some((v, attno, is_jint)) = qual_var(pg_list_nth(sa.args.cast(), 0)) else {
            return Ok(false);
        };
        let kv = node_view(pg_list_nth(sa.args.cast(), 1), false);
        if kv.kind != 6 || kv.flag {
            return Ok(false);
        }
        let elem_type = call_eb(|eb| pp_expr_element_type(kv.typid, eb))?.unwrap_or(0);
        if elem_type == 0 || !types_compat(v.typid, elem_type) {
            return Ok(false);
        }
        let Some(strat) =
            call_eb(|eb| pp_expr_btree_strategy(sa.opno, v.typid, false, sa.flag, eb))?
        else {
            return Ok(false);
        };
        if strat != if sa.flag { BTEQUAL_STRAT } else { COL_STRAT_NE } {
            return Ok(false);
        }
        let lim = if sa.flag { 0 } else { pg_env().point_max_vals };
        let Some((vals, nv)) = call_eb(|eb| pp_expr_array_values(elem_type, kv.constval, lim, eb))?
        else {
            return Ok(false);
        };
        q.vals = vals;
        q.r#type = v.typid;
        q.attno = attno;
        q.is_jint = is_jint;
        q.pred = SiftColPred {
            col: if attno > 0 { 0 } else { vatt_leaf(v.subkind) },
            op: if sa.flag {
                SIFT_COL_CMP_IN
            } else {
                SIFT_COL_CMP_NOTIN
            },
            nvals: nv,
            vals: q.vals,
            collid: sa.collid,
            exc_pass: false,
        };
        Ok(true)
    }
}
pub(crate) unsafe fn compile_qual_inner(
    clause: *const sift_abi::PgNode,
    q: *mut CSiftPreaggQual,
    nleaves: *mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::guard::opt_slice_mut(q.cast::<u8>(), size_of::<CSiftPreaggQual>()).fill(0);
        let nv = node_view(clause.cast(), false);
        if nv.kind == 4 {
            let n = pg_list_len(nv.args.cast());
            if n <= 0 {
                return Ok(false);
            }
            (*q).kind = if nv.subkind == 1 { PQ_OR } else { PQ_AND };
            (*q).nkids = n;
            (*q).kids = pg_alloc_cur((n as usize) * size_of::<CSiftPreaggQual>(), true).cast();
            for i in 0..n {
                if !compile_qual_inner(
                    pg_list_nth(nv.args.cast(), i).cast(),
                    (*q).kids.add(i as usize),
                    nleaves,
                )? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        if *nleaves >= PREAGG_QUAL_MAX_LEAVES {
            return Ok(false);
        }
        let qr = &mut *q;
        qr.kind = PQ_PRED;
        qr.leaf_id = *nleaves;
        if nv.kind == 1 {
            if compare_qual(&nv, qr)? {
                *nleaves += 1;
                return Ok(true);
            }
            return Ok(sift_agg_preagg_time_bound_qual(clause, q, nleaves));
        }
        if nv.kind == 2 {
            if !in_list_qual(&nv, qr)? {
                return Ok(false);
            }
            *nleaves += 1;
            return Ok(true);
        }
        if nv.kind == 3 {
            if nv.flag {
                return Ok(false);
            }
            let Some((v, attno, is_jint)) = qual_var(nv.inner) else {
                return Ok(false);
            };
            qr.r#type = v.typid;
            qr.attno = attno;
            qr.is_jint = is_jint;
            qr.pred = SiftColPred {
                col: if attno > 0 { 0 } else { vatt_leaf(v.subkind) },
                op: if nv.subkind == 0 {
                    SIFT_COL_CMP_ISNULL
                } else {
                    SIFT_COL_CMP_NOTNULL
                },
                nvals: 0,
                vals: ptr::null(),
                collid: 0,
                exc_pass: false,
            };
            *nleaves += 1;
            return Ok(true);
        }
        let negate = nv.kind == 8;
        let target = if negate { nv.inner } else { clause.cast() };
        let Some((v, attno, is_jint)) = qual_var(target) else {
            return Ok(false);
        };
        if v.typid != BOOLOID {
            return Ok(false);
        }
        qr.val = SiftColValue {
            v: SiftColValUnion {
                i: i64::from(!negate),
            },
            len: 0,
            lo: 0,
            isnull: false,
            overflow: false,
            xp: ptr::null(),
            xplen: 0,
            tag: 0,
        };
        qr.r#type = BOOLOID;
        qr.attno = attno;
        qr.is_jint = is_jint;
        qr.pred = SiftColPred {
            col: if attno > 0 { 0 } else { vatt_leaf(v.subkind) },
            op: SIFT_COL_CMP_EQ,
            nvals: 1,
            vals: ptr::addr_of!(qr.val),
            collid: 0,
            exc_pass: false,
        };
        *nleaves += 1;
        Ok(true)
    }
}
pub(crate) unsafe fn compile_qual_eb(
    clause: *const sift_abi::PgNode,
    q: *mut CSiftPreaggQual,
    nleaves: *mut c_int,
    err: *mut sift_abi::SiftErrBuf,
) -> bool {
    match unsafe { compile_qual_inner(clause, q, nleaves) } {
        Ok(v) => v,
        Err(e) => {
            let _ = unsafe { crate::common::result_to_status(err, Err(e)) };
            false
        }
    }
}
pub unsafe fn sift_agg_preagg_compile_qual(
    clause: *const sift_abi::PgNode,
    q: *mut CSiftPreaggQual,
    nleaves: *mut c_int,
) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = compile_qual_inner(clause.cast(), q, nleaves)?;
            Ok(())
        })
    }
}
unsafe fn pred_dim(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    p: *const SiftColPred,
    col: c_int,
) -> c_int {
    unsafe {
        let or = &*o;
        let leaf = offer_leaf_of(or, col);
        let d = (*or.schema).cols.add(col as usize);
        let cdr = &*cd;
        for i in 0..usize::from(cdr.ndims) {
            if c_int::from(cdr.dim_leaf[i]) == leaf
                && sift_agg_preagg_pred_on_dim(d, p, u32::from(cdr.dim_kind[i]))
            {
                return i as i32;
            }
        }
        -1
    }
}
pub(crate) unsafe fn sift_agg_preagg_qual_col(
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
    q: *const CSiftPreaggQual,
) -> c_int {
    unsafe {
        let (or, qr) = (&*o, &*q);
        let ncols = (*or.schema).ncols;
        if qr.attno <= 0 {
            return if qr.pred.col >= 0 && qr.pred.col < ncols {
                qr.pred.col
            } else {
                -1
            };
        }
        let attno = pp_rel_attno(or.rel, qr.attno, ptr::null_mut()) as isize as i32;
        if attno < 0 {
            return -1;
        }
        let pbr = &*pb;
        let col = *pbr.first.add(attno as usize);
        if col >= 0 && col < ncols { col } else { -1 }
    }
}
unsafe fn bind_qual_node(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CPartBind,
    q: *const CSiftPreaggQual,
) -> bool {
    unsafe {
        let qr = &*q;
        if qr.kind == PQ_PRED {
            let col = sift_agg_preagg_qual_col(pb.cast(), o, q);
            if col < 0 {
                return false;
            }
            let d = (*(*o).schema).cols.add(col as usize);
            if qr.attno <= 0 {
                let arg = CSiftAggCol {
                    typid: qr.r#type,
                    jint: qr.is_jint,
                    ..Default::default()
                };
                if !sift_agg_preagg_path_count(&arg, d) {
                    return false;
                }
            } else if !sift_agg_preagg_row_dim(d)
                || if agg_class_for_oid(qr.r#type) == SAGG_C_TEXT {
                    (*d).col_type != SIFT_COLT_TEXT
                } else {
                    (*d).store != SIFT_COLS_INT
                }
            {
                return false;
            }
            let dim = pred_dim(o, cd, &qr.pred, col);
            *(*pb).qual_dim.add(qr.leaf_id as usize) = dim;
            return dim >= 0;
        }
        for i in 0..(qr.nkids.max(0) as usize) {
            if !bind_qual_node(o, cd, pb, qr.kids.add(i)) {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_agg_preagg_bind_preds(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut CPartBind,
) -> c_int {
    unsafe {
        let or = &*o;
        let pbr = &mut *pb;
        let mut score: c_int = 0;
        for k in 0..(or.npreds.max(0) as usize) {
            let p = or.preds.add(k);
            let d = pred_dim(o, cd, p, (*p).col);
            *pbr.pred_dim.add(k) = d;
            if d < 0 {
                score += 1000;
            }
        }
        for k in 0..(pbr.nquals.max(0) as usize) {
            if !bind_qual_node(o, cd, pb.cast(), pbr.quals.add(k)) {
                return -1;
            }
        }
        score
    }
}
pub(super) unsafe fn zone_all(
    d: &SiftColDef,
    p: &SiftColPred,
    z: *const SiftZone,
    exceptions: bool,
) -> bool {
    unsafe {
        if z.is_null() || exceptions || !sift_agg_preagg_row_dim(d) || col_has_kinds(d) {
            return false;
        }
        {
            let zr = &*z;
            if zr.nnull != 0 {
                return false;
            }
            for j in 0..(p.nvals.max(0) as usize) {
                let v = &*p.vals.add(j);
                if v.isnull || v.overflow {
                    return false;
                }
            }
            if d.store == SIFT_COLS_F4 || d.store == SIFT_COLS_F8 {
                return p.nvals == 1
                    && zone_all_float(
                        p.op,
                        (*p.vals).v.f,
                        f64::from_bits(zr.min_bits),
                        f64::from_bits(zr.max_bits),
                        zr.flags,
                        zr.nnull,
                    );
            }
            if d.store != SIFT_COLS_INT || p.nvals <= 0 {
                return false;
            }
            let n = p.nvals as usize;
            let mut stack = [0i64; 32];
            let mut heap = Vec::new();
            let vals = if n <= stack.len() {
                &mut stack[..n]
            } else {
                heap.resize(n, 0);
                &mut heap[..n]
            };
            for (j, slot) in vals.iter_mut().enumerate() {
                *slot = (*p.vals.add(j)).v.i;
            }
            zone_all_int(
                p.op,
                vals,
                zr.min_bits as i64,
                zr.max_bits as i64,
                zr.flags,
                zr.nnull,
            )
        }
    }
}
pub(crate) unsafe fn sift_agg_preagg_leaf_exact(
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
    leaf: c_int,
    hdr: &mut *const c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let offer = crate::views::OfferView::from_ref(&*o);
        let pbr = &*pb;
        let phys = offer_leaf_of(offer.raw(), leaf);
        let d = &*(*offer.raw().schema).cols.add(leaf as usize);
        if !col_has_kinds(d) || !sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, offer.raw().g, phys) {
            return Ok(true);
        }
        let mut rec = ptr::null_mut();
        call_eb(|eb| sift_f2e_pg_gran_hdr_chunk_no_overflow(o, phys, hdr, &mut rec, eb))
    }
}
pub(crate) unsafe fn sift_agg_preagg_preds_answerable(
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
) -> bool {
    unsafe {
        let pbr = &*pb;
        let offer = crate::views::OfferView::from_ref(&*o);
        let or = offer.raw();
        for (k, p) in offer.preds().iter().enumerate() {
            if *pbr.pred_dim.add(k) < 0 {
                if or.decided.is_null() {
                    return false;
                }
                if !*or.decided.add(k) {
                    let d = &*(*or.schema).cols.add(p.col as usize);
                    let z = *or.zones.add(k);
                    let exc = *or.exceptions.add(k);
                    if !zone_all(d, p, z, exc) {
                        return false;
                    }
                }
            }
        }
        true
    }
}
unsafe fn qual_exact_node(
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
    q: *const CSiftPreaggQual,
    hdr: &mut *const c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let qr = &*q;
        if qr.kind == PQ_PRED {
            let col = sift_agg_preagg_qual_col(pb.cast(), o, q);
            return sift_agg_preagg_leaf_exact(pb, o, col, hdr);
        }
        for i in 0..(qr.nkids.max(0) as usize) {
            if !qual_exact_node(pb, o, qr.kids.add(i), hdr)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_agg_preagg_quals_exact(
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
    hdr: &mut *const c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let pbr = &*pb;
        for k in 0..(pbr.nquals.max(0) as usize) {
            if !qual_exact_node(pb, o, pbr.quals.add(k), hdr)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
unsafe fn qual_patched_node(
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
    q: *const CSiftPreaggQual,
) -> bool {
    unsafe {
        let qr = &*q;
        if qr.kind == PQ_PRED {
            let leaf = sift_agg_preagg_qual_col(pb.cast(), o, q);
            let or = &*o;
            if or.patch.is_null() || leaf < 0 {
                return false;
            }
            if or.patch_attno.is_null() {
                return true;
            }
            let bloom = (*or.patch.cast::<crate::preagg::live::CLiveGranMap>()).attnum_bloom;
            let att = *or.patch_attno.add(leaf as usize);
            return (bloom & (1u64 << ((att as i32 as u32) & 63))) != 0;
        }
        for i in 0..(qr.nkids.max(0) as usize) {
            if qual_patched_node(pb, o, qr.kids.add(i)) {
                return true;
            }
        }
        false
    }
}
pub(crate) unsafe fn sift_agg_preagg_quals_patched(
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
) -> bool {
    unsafe {
        let pbr = &*pb;
        for k in 0..(pbr.nquals.max(0) as usize) {
            if qual_patched_node(pbr, o, pbr.quals.add(k)) {
                return false;
            }
        }
        true
    }
}
unsafe fn qual_passes(
    pb: &CPartBind,
    cd: *const CSiftPreaggCubeDesc,
    grp: *const CSiftPreaggGroupHdr,
    qr: &CSiftPreaggQual,
) -> bool {
    unsafe {
        if qr.kind == PQ_PRED {
            return sift_agg_preagg_dim_passes(
                cd,
                pb.dict.as_ptr(),
                grp,
                *pb.qual_dim.add(qr.leaf_id as usize),
                &qr.pred,
                ptr::null_mut(),
            );
        }
        if qr.kind == PQ_AND {
            for i in 0..(qr.nkids.max(0) as usize) {
                if !qual_passes(pb, cd, grp, &*qr.kids.add(i)) {
                    return false;
                }
            }
            return true;
        }
        for i in 0..(qr.nkids.max(0) as usize) {
            if qual_passes(pb, cd, grp, &*qr.kids.add(i)) {
                return true;
            }
        }
        false
    }
}
pub(crate) unsafe fn sift_agg_preagg_cell_passes(
    pb: *const sift_abi::HostPreaggBlock,
    cd: *const CSiftPreaggCubeDesc,
    or: &CSiftF2GranOffer,
    grp: *const CSiftPreaggGroupHdr,
) -> bool {
    unsafe {
        let pbr = &*pb.cast::<CPartBind>();
        for k in 0..(or.npreds.max(0) as usize) {
            let dim = *pbr.pred_dim.add(k);
            if dim >= 0
                && (or.decided.is_null() || !*or.decided.add(k))
                && !sift_agg_preagg_dim_passes(
                    cd,
                    pbr.dict.as_ptr(),
                    grp,
                    dim,
                    or.preds.add(k),
                    crate::preagg::source_preds::offer_pred_set(or, k),
                )
            {
                return false;
            }
        }
        for k in 0..(pbr.nquals.max(0) as usize) {
            if !qual_passes(pbr, cd, grp, &*pbr.quals.add(k)) {
                return false;
            }
        }
        true
    }
}
