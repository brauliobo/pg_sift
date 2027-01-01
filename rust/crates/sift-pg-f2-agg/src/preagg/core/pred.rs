use super::abi::{
    CPartBind, CPgNodeView, SIFT_AGG_BQ_RELID, SIFT_AGG_JB_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JMEMBER_VATT,
    SIFT_AGG_JTEXT_VATT, SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT,
};
use super::host::{
    GranuleHeader, pg_alloc_cur, pg_env, pg_list_len, pg_list_nth, pp_expr_array_values, pp_expr_btree_strategy,
    pp_expr_commutator, pp_expr_element_type, pp_expr_pred_key_value, pp_rel_attno,
};
pub(crate) use super::pred_vqual::{
    sift_agg_preagg_vqual_compile, sift_agg_preagg_vqual_implied, sift_agg_preagg_vqual_month,
    sift_agg_preagg_vqual_zone,
};
use super::{sift_agg_preagg_path_count, sift_agg_preagg_row_dim};
pub(super) use crate::consts::PQ_OR;
use crate::consts::PREAGG_QUAL_MAX_LEAVES;
pub(super) use crate::consts::{PQ_AND, PQ_PRED};
use crate::preagg::elem::preds::{sift_agg_preagg_dim_passes, sift_agg_preagg_pred_on_dim};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::filter::sift_cd_att_bit;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::preagg::time::{CSiftPreaggQual, sift_agg_preagg_time_bound_qual};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::{
    SIFT_COL_CMP_EQ, SIFT_COL_CMP_IN, SIFT_COL_CMP_ISNULL, SIFT_COL_CMP_NOTIN, SIFT_COL_CMP_NOTNULL, SIFT_COLS_F4,
    SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLT_TEXT,
};
use sift_abi::pg::{BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID};
use sift_f2_agg::map_preagg::contract_emit::{SAGG_C_TEXT, agg_class_for_oid};
use sift_f2_agg::preagg_pred::{zone_all_float, zone_all_int};
use sift_host::SiftError;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
pub(super) use sift_pg_base::abi::consts::{BTEQUAL_STRAT, COL_STRAT_NE};
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftColPred, SiftColValUnion, SiftColValue, SiftZone};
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
    !unsafe { d.path_bytes() }.is_empty()
}
pub(super) use crate::preagg::core::cost_memo::nv as node_view;
fn qual_var(n: Option<&sift_abi::PgNode>) -> Option<(CPgNodeView, c_int, bool)> {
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
            INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID | BOOLOID | TEXTOID | VARCHAROID
        )
        .then_some((v, att, false));
    }
    if vatt_is_member(att) {
        return None;
    }
    let base = att - vatt_leaf(att);
    if (base == SIFT_AGG_JTEXT_VATT && v.typid == TEXTOID) || (base == SIFT_AGG_JB_VATT && v.typid == BOOLOID) {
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
        if pg_list_len(op.args.cast::<sift_abi::PgList>().as_ref()) != 2 {
            return Ok(false);
        }
        let a0 = pg_list_nth(op.args.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr();
        let a1 = pg_list_nth(op.args.cast::<sift_abi::PgList>().as_ref(), 1).as_ptr();
        let mut opno = op.opno;
        let (v, attno, is_jint, knode) = if let Some((v, a, j)) = qual_var(a0.cast::<sift_abi::PgNode>().as_ref()) {
            (v, a, j, a1)
        } else if let Some((v, a, j)) = qual_var(a1.cast::<sift_abi::PgNode>().as_ref()) {
            opno = pp_expr_commutator(opno)?;
            (v, a, j, a0)
        } else {
            return Ok(false);
        };
        if opno == 0 {
            return Ok(false);
        }
        let kv = node_view(knode.cast::<sift_abi::PgNode>().as_ref(), false);
        if kv.kind != 6 || kv.flag || !types_compat(v.typid, kv.typid) {
            return Ok(false);
        }
        let Some(strat) = pp_expr_btree_strategy(opno, v.typid, true, false)? else {
            return Ok(false);
        };
        if strat <= 0 || (strat as usize) >= OPS.len() {
            return Ok(false);
        }
        pp_expr_pred_key_value(kv.typid, kv.constval, ptr::addr_of_mut!(q.val))?;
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
pub(super) unsafe fn in_list_qual(sa: &CPgNodeView, q: &mut CSiftPreaggQual) -> Result<bool, SiftError> {
    unsafe {
        if pg_list_len(sa.args.cast::<sift_abi::PgList>().as_ref()) != 2 {
            return Ok(false);
        }
        let Some((v, attno, is_jint)) = qual_var(
            pg_list_nth(sa.args.cast::<sift_abi::PgList>().as_ref(), 0).as_ptr().cast::<sift_abi::PgNode>().as_ref(),
        ) else {
            return Ok(false);
        };
        let kv = node_view(
            pg_list_nth(sa.args.cast::<sift_abi::PgList>().as_ref(), 1).as_ptr().cast::<sift_abi::PgNode>().as_ref(),
            false,
        );
        if kv.kind != 6 || kv.flag {
            return Ok(false);
        }
        let elem_type = pp_expr_element_type(kv.typid)?;
        if elem_type == 0 || !types_compat(v.typid, elem_type) {
            return Ok(false);
        }
        let Some(strat) = pp_expr_btree_strategy(sa.opno, v.typid, false, sa.flag)? else {
            return Ok(false);
        };
        if strat != if sa.flag { BTEQUAL_STRAT } else { COL_STRAT_NE } {
            return Ok(false);
        }
        let lim = if sa.flag { 0 } else { pg_env().point_max_vals };
        let Some((vals, nv)) = pp_expr_array_values(elem_type, kv.constval, lim)? else {
            return Ok(false);
        };
        q.vals = vals;
        q.r#type = v.typid;
        q.attno = attno;
        q.is_jint = is_jint;
        q.pred = SiftColPred {
            col: if attno > 0 { 0 } else { vatt_leaf(v.subkind) },
            op: if sa.flag { SIFT_COL_CMP_IN } else { SIFT_COL_CMP_NOTIN },
            nvals: nv,
            vals: q.vals,
            collid: sa.collid,
            exc_pass: false,
        };
        Ok(true)
    }
}
pub unsafe fn compile_qual_inner(
    clause: Option<&sift_abi::PgNode>,
    q: &mut CSiftPreaggQual,
    nleaves: &mut c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let Some(clause) = clause else { return Ok(false) };
        let nv = node_view(Some(clause), false);
        if nv.kind == 4 {
            let args_iter = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(nv.args.cast());
            let n = args_iter.len() as c_int;
            if n <= 0 {
                return Ok(false);
            }
            q.kind = if nv.subkind == 1 { PQ_OR } else { PQ_AND };
            q.nkids = n;
            q.kids = pg_alloc_cur((n as usize) * size_of::<CSiftPreaggQual>(), true)?.cast();
            for (i, arg) in args_iter.enumerate() {
                if !compile_qual_inner(arg.cast::<sift_abi::PgNode>().as_ref(), &mut *q.kids.add(i), nleaves)? {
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
            return sift_agg_preagg_time_bound_qual(clause, q, nleaves);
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
            let Some((v, attno, is_jint)) = qual_var(nv.inner.cast::<sift_abi::PgNode>().as_ref()) else {
                return Ok(false);
            };
            qr.r#type = v.typid;
            qr.attno = attno;
            qr.is_jint = is_jint;
            qr.pred = SiftColPred {
                col: if attno > 0 { 0 } else { vatt_leaf(v.subkind) },
                op: if nv.subkind == 0 { SIFT_COL_CMP_ISNULL } else { SIFT_COL_CMP_NOTNULL },
                nvals: 0,
                vals: ptr::null(),
                collid: 0,
                exc_pass: false,
            };
            *nleaves += 1;
            return Ok(true);
        }
        let negate = nv.kind == 8;
        let target = if negate { nv.inner } else { ptr::from_ref(clause).cast() };
        let Some((v, attno, is_jint)) = qual_var(target.cast::<sift_abi::PgNode>().as_ref()) else {
            return Ok(false);
        };
        if v.typid != BOOLOID {
            return Ok(false);
        }
        qr.val = SiftColValue {
            v: SiftColValUnion { i: i64::from(!negate) },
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
unsafe fn pred_dim(o: &GranuleOffer<'_>, cd: &CSiftPreaggCubeDesc, p: &SiftColPred, col: c_int) -> c_int {
    unsafe {
        let leaf = o.leaf(col);
        let d = &o.columns()[col as usize];

        for i in 0..usize::from(cd.ndims) {
            if c_int::from(cd.dim_leaf[i]) == leaf && sift_agg_preagg_pred_on_dim(d, p, u32::from(cd.dim_kind[i])) {
                return i as i32;
            }
        }
        -1
    }
}
pub(crate) unsafe fn sift_agg_preagg_qual_col(
    pb: &CPartBind,
    o: &GranuleOffer<'_>,
    qr: &CSiftPreaggQual,
) -> Result<c_int, SiftError> {
    unsafe {
        let or = o;
        let ncols = or.columns().len() as c_int;
        if qr.attno <= 0 {
            let col = qr.pred.col;
            return Ok(if col >= 0 && col < ncols { col } else { -1 });
        }
        let attno = pp_rel_attno(or.record().rel, qr.attno)?;
        if attno < 0 {
            return Ok(-1);
        }
        let pbr = pb;
        let col = *pbr.first.add(attno as usize);
        Ok(if col >= 0 && col < ncols { col } else { -1 })
    }
}
pub(crate) unsafe fn all_qual_leaves(
    quals: &[CSiftPreaggQual],
    check: &mut impl FnMut(&CSiftPreaggQual) -> Result<bool, SiftError>,
) -> Result<bool, SiftError> {
    for q in quals {
        let ok = if q.kind == PQ_PRED {
            check(q)?
        } else {
            unsafe { all_qual_leaves(sift_pg_base::guard::opt_slice(q.kids, q.nkids.max(0) as usize), check)? }
        };
        if !ok {
            return Ok(false);
        }
    }
    Ok(true)
}
impl CPartBind {
    pub(crate) unsafe fn qualifiers(&self) -> &[CSiftPreaggQual] {
        unsafe { sift_pg_base::guard::opt_slice(self.quals, self.nquals.max(0) as usize) }
    }
}
pub(crate) unsafe fn sift_agg_preagg_bind_preds(
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    pb: &mut CPartBind,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut score = 0;
        for (k, p) in o.preds().iter().enumerate() {
            let dim = pred_dim(o, cd, p, p.col);
            *pb.pred_dim.add(k) = dim;
            if dim < 0 {
                score += 1000;
            }
        }
        let bound = all_qual_leaves(pb.qualifiers(), &mut |q| {
            let col = sift_agg_preagg_qual_col(pb, o, q)?;
            if col < 0 {
                return Ok(false);
            }
            let d = &o.columns()[col as usize];
            if q.attno <= 0 {
                let arg = CSiftAggCol { typid: q.r#type, jint: q.is_jint, ..Default::default() };
                if !sift_agg_preagg_path_count(&arg, d) {
                    return Ok(false);
                }
            } else if !sift_agg_preagg_row_dim(d)
                || if agg_class_for_oid(q.r#type) == SAGG_C_TEXT {
                    d.col_type != SIFT_COLT_TEXT
                } else {
                    d.store != SIFT_COLS_INT
                }
            {
                return Ok(false);
            }
            let dim = pred_dim(o, cd, &q.pred, col);
            *pb.qual_dim.add(q.leaf_id as usize) = dim;
            Ok(dim >= 0)
        })?;
        Ok(if bound { score } else { -1 })
    }
}
pub(super) unsafe fn zone_all(d: &SiftColDef, p: &SiftColPred, zr: &SiftZone, exceptions: bool) -> bool {
    unsafe {
        if exceptions || !sift_agg_preagg_row_dim(d) || col_has_kinds(d) {
            return false;
        }
        {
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
            zone_all_int(p.op, vals, zr.min_bits as i64, zr.max_bits as i64, zr.flags, zr.nnull)
        }
    }
}
pub(crate) unsafe fn sift_agg_preagg_leaf_exact(
    pb: &CPartBind,
    o: &GranuleOffer<'_>,
    leaf: c_int,
    hdr: &mut GranuleHeader,
) -> Result<bool, SiftError> {
    unsafe {
        let pbr = pb;
        let phys = o.leaf(leaf);
        let d = &o.columns()[leaf as usize];
        if !col_has_kinds(d) || !sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, o.g(), phys) {
            return Ok(true);
        }
        hdr.no_overflow(o, phys)
    }
}
pub(crate) unsafe fn sift_agg_preagg_preds_answerable(pb: &CPartBind, o: &GranuleOffer<'_>) -> bool {
    unsafe {
        let pbr = pb;
        for (k, p) in o.preds().iter().enumerate() {
            if *pbr.pred_dim.add(k) < 0 {
                let (Some(&decided), Some(&Some(z)), Some(&exc)) =
                    (o.decided().get(k), o.zones().get(k), o.exceptions().get(k))
                else {
                    return false;
                };
                if !decided {
                    if !zone_all(&o.columns()[p.col as usize], p, z, exc) {
                        return false;
                    }
                }
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_agg_preagg_quals_exact(
    pb: &CPartBind,
    o: &GranuleOffer<'_>,
    hdr: &mut GranuleHeader,
) -> Result<bool, SiftError> {
    unsafe {
        all_qual_leaves(pb.qualifiers(), &mut |q| {
            let col = sift_agg_preagg_qual_col(pb, o, q)?;
            Ok(col >= 0 && sift_agg_preagg_leaf_exact(pb, o, col, hdr)?)
        })
    }
}
pub(crate) unsafe fn sift_agg_preagg_quals_patched(pb: &CPartBind, o: &GranuleOffer<'_>) -> Result<bool, SiftError> {
    unsafe {
        all_qual_leaves(pb.qualifiers(), &mut |q| {
            let leaf = sift_agg_preagg_qual_col(pb, o, q)?;
            Ok(!o.has_patch()
                || leaf < 0
                || o.attno(leaf).is_some_and(|att| (o.patch_attnum_bloom() & sift_cd_att_bit(att)) == 0))
        })
    }
}
unsafe fn qual_passes(
    pb: &CPartBind,
    cd: &CSiftPreaggCubeDesc,
    grp: &CSiftPreaggGroupHdr,
    qr: &CSiftPreaggQual,
) -> Result<bool, sift_host::SiftError> {
    Ok(unsafe {
        if qr.kind == PQ_PRED {
            return sift_agg_preagg_dim_passes(
                cd,
                &pb.dict,
                grp,
                *pb.qual_dim.add(qr.leaf_id as usize),
                &qr.pred,
                None,
            );
        }
        if qr.kind == PQ_AND {
            for i in 0..(qr.nkids.max(0) as usize) {
                if !qual_passes(pb, cd, grp, &*qr.kids.add(i))? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        for i in 0..(qr.nkids.max(0) as usize) {
            if qual_passes(pb, cd, grp, &*qr.kids.add(i))? {
                return Ok(true);
            }
        }
        false
    })
}
pub(crate) unsafe fn sift_agg_preagg_cell_passes(
    pb: &sift_abi::HostPreaggBlock,
    cd: &CSiftPreaggCubeDesc,
    or: &GranuleOffer<'_>,
    grp: &CSiftPreaggGroupHdr,
) -> Result<bool, sift_host::SiftError> {
    Ok(unsafe {
        let pbr = &*pb.as_ptr().cast::<CPartBind>();
        for k in 0..or.preds().len() {
            let dim = *pbr.pred_dim.add(k);
            if dim >= 0
                && !or.is_decided(k)
                && !sift_agg_preagg_dim_passes(cd, &pbr.dict, grp, dim, &or.preds()[k], or.pred_set(k))?
            {
                return Ok(false);
            }
        }
        for k in 0..(pbr.nquals.max(0) as usize) {
            if !qual_passes(pbr, cd, grp, &*pbr.quals.add(k))? {
                return Ok(false);
            }
        }
        true
    })
}
