//! Complete Rust cutover of `src/col/f2/agg/preagg_pred.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::col::{
    SIFT_COLOP_EQ, SIFT_COLOP_GE, SIFT_COLOP_GT, SIFT_COLOP_IN, SIFT_COLOP_ISNULL, SIFT_COLOP_LE,
    SIFT_COLOP_LT, SIFT_COLOP_NE, SIFT_COLOP_NOTIN, SIFT_COLOP_NOTNULL, SIFT_COLS_F4, SIFT_COLS_F8,
    SIFT_COLS_INT, SIFT_COLT_TEXT,
};
use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID, VARCHAROID,
};
use sift_f2_agg::map_preagg::contract_emit::{SAGG_C_TEXT, agg_class_for_oid};
use sift_f2_agg::preagg_pred::{zone_all_float, zone_all_int};

use super::abi::{
    CPartBind, CPgNodeView, SIFT_AGG_BQ_RELID, SIFT_AGG_JB_VATT, SIFT_AGG_JINT_VATT,
    SIFT_AGG_JMEMBER_VATT, SIFT_AGG_JTEXT_VATT, SIFT_AGG_JVIRT_SPAN, SIFT_AGG_JVIRT_VATT,
};
use super::host::{
    has_err, offer_leaf_of, pg_alloc_cur, pg_env, pg_list_len, pg_list_nth, pg_node_view,
    run_pg_ret, sift_f2e_pg_gran_hdr_chunk_no_overflow, sift_pg_pp_expr_leaf, sift_pg_pp_rel_op,
};
use super::{sift_agg_preagg_path_count, sift_agg_preagg_row_dim};
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::f2_part_l0_ffi::zone_verdict::{
    SiftColDef, SiftColPred, SiftColValUnion, SiftColValue, SiftZone,
};
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2e_f2agg_ffi::preagg_elem::preds::{
    sift_agg_preagg_dim_passes, sift_agg_preagg_pred_on_dim,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftPreaggGroupHdr;
use crate::f2e_f2agg_ffi::preagg_time::{CSiftPreaggQual, sift_agg_preagg_time_bound_qual};

pub(crate) use super::pred_vqual::{
    sift_agg_preagg_vqual_compile, sift_agg_preagg_vqual_implied, sift_agg_preagg_vqual_month,
    sift_agg_preagg_vqual_zone,
};

pub(super) use crate::f2::agg::consts::PQ_AND;
pub(super) use crate::f2::agg::consts::PQ_PRED;
use crate::f2::agg::consts::PREAGG_QUAL_MAX_LEAVES;
pub(super) const PQ_OR: u32 = 2;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::BTEQUAL_STRAT;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::COL_STRAT_NE;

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
pub(super) unsafe fn col_has_path(d: &SiftColDef) -> bool {
    // SAFETY: `d.path` is null or NUL-terminated.
    !d.path.is_null() && unsafe { *d.path != 0 }
}

#[inline]
pub(super) fn node_view(n: *const c_void, strip: bool) -> CPgNodeView {
    pg_node_view(n, strip)
}

fn qual_var(n: *const c_void) -> Option<(CPgNodeView, c_int, bool)> {
    let v = node_view(n, true);
    if v.kind != 5 || v.varlevelsup != 0 {
        return None;
    }
    let att = v.subkind;
    if !vatt_is_json(att) {
        if v.varno != SIFT_AGG_BQ_RELID || att <= 0 {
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

unsafe fn compare_qual(op: &CPgNodeView, q: &mut CSiftPreaggQual, err: *mut SiftErrBuf) -> bool {
    const OPS: [u32; 7] = [
        0,
        SIFT_COLOP_LT,
        SIFT_COLOP_LE,
        SIFT_COLOP_EQ,
        SIFT_COLOP_GE,
        SIFT_COLOP_GT,
        SIFT_COLOP_NE,
    ];
    // SAFETY: `op.args` is a PG List of OpExpr arguments.
    unsafe {
        if pg_list_len(op.args) != 2 {
            return false;
        }
        let a0 = pg_list_nth(op.args, 0);
        let a1 = pg_list_nth(op.args, 1);
        let mut opno = op.opno;
        let (v, attno, is_jint, knode) = if let Some((v, a, j)) = qual_var(a0) {
            (v, a, j, a1)
        } else if let Some((v, a, j)) = qual_var(a1) {
            let mut comm = 0u32;
            sift_pg_pp_expr_leaf(
                0,
                opno,
                0,
                0,
                0,
                ptr::addr_of_mut!(comm).cast(),
                ptr::null_mut(),
                err,
            );
            if has_err(err) {
                return false;
            }
            opno = comm;
            (v, a, j, a0)
        } else {
            return false;
        };
        if opno == 0 {
            return false;
        }
        let kv = node_view(knode, false);
        if kv.kind != 6 || kv.flag || !types_compat(v.typid, kv.typid) {
            return false;
        }
        let mut strat: c_int = 0;
        let ok = sift_pg_pp_expr_leaf(1, opno, v.typid, 0, 0, ptr::null_mut(), &mut strat, err);
        if !ok || has_err(err) || strat <= 0 || (strat as usize) >= OPS.len() {
            return false;
        }
        sift_pg_pp_expr_leaf(
            2,
            kv.typid,
            0,
            kv.constval,
            0,
            ptr::addr_of_mut!(q.val).cast(),
            ptr::null_mut(),
            err,
        );
        if has_err(err) {
            return false;
        }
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
        true
    }
}

pub(super) unsafe fn in_list_qual(
    sa: &CPgNodeView,
    q: &mut CSiftPreaggQual,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `sa.args` is a PG List of ScalarArrayOpExpr arguments.
    unsafe {
        if pg_list_len(sa.args) != 2 {
            return false;
        }
        let Some((v, attno, is_jint)) = qual_var(pg_list_nth(sa.args, 0)) else {
            return false;
        };
        let kv = node_view(pg_list_nth(sa.args, 1), false);
        if kv.kind != 6 || kv.flag {
            return false;
        }
        let mut elem_type = 0u32;
        sift_pg_pp_expr_leaf(
            4,
            kv.typid,
            0,
            0,
            0,
            ptr::addr_of_mut!(elem_type).cast(),
            ptr::null_mut(),
            err,
        );
        if has_err(err) || elem_type == 0 || !types_compat(v.typid, elem_type) {
            return false;
        }
        let mut strat: c_int = 0;
        let ok = sift_pg_pp_expr_leaf(
            3,
            sa.opno,
            v.typid,
            0,
            u32::from(sa.flag),
            ptr::null_mut(),
            &mut strat,
            err,
        );
        if !ok || has_err(err) || strat != if sa.flag { BTEQUAL_STRAT } else { COL_STRAT_NE } {
            return false;
        }
        let lim = if sa.flag { 0 } else { pg_env().point_max_vals };
        let mut vals: *mut SiftColValue = ptr::null_mut();
        let mut nv: c_int = 0;
        let ok = sift_pg_pp_expr_leaf(
            5,
            elem_type,
            0,
            kv.constval,
            lim,
            ptr::addr_of_mut!(vals).cast(),
            &mut nv,
            err,
        );
        if !ok || has_err(err) {
            return false;
        }
        q.vals = vals;
        q.r#type = v.typid;
        q.attno = attno;
        q.is_jint = is_jint;
        q.pred = SiftColPred {
            col: if attno > 0 { 0 } else { vatt_leaf(v.subkind) },
            op: if sa.flag {
                SIFT_COLOP_IN
            } else {
                SIFT_COLOP_NOTIN
            },
            nvals: nv,
            vals: q.vals,
            collid: sa.collid,
            exc_pass: false,
        };
        true
    }
}

pub(crate) unsafe fn compile_qual_inner(
    clause: *const c_void,
    q: *mut CSiftPreaggQual,
    nleaves: *mut c_int,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `q` and `nleaves` are valid writable pointers.
    unsafe {
        ptr::write_bytes(q, 0, 1);
        let nv = node_view(clause, false);
        if nv.kind == 4 {
            let n = pg_list_len(nv.args);
            if n <= 0 {
                return false;
            }
            (*q).kind = if nv.subkind == 1 { PQ_OR } else { PQ_AND };
            (*q).nkids = n;
            (*q).kids = pg_alloc_cur((n as usize) * size_of::<CSiftPreaggQual>(), true).cast();
            for i in 0..n {
                if !compile_qual_inner(
                    pg_list_nth(nv.args, i),
                    (*q).kids.add(i as usize),
                    nleaves,
                    err,
                ) || has_err(err)
                {
                    return false;
                }
            }
            return true;
        }
        if *nleaves >= PREAGG_QUAL_MAX_LEAVES {
            return false;
        }
        let qr = &mut *q;
        qr.kind = PQ_PRED;
        qr.leaf_id = *nleaves;
        if nv.kind == 1 {
            if compare_qual(&nv, qr, err) {
                *nleaves += 1;
                return true;
            }
            if has_err(err) {
                return false;
            }
            return sift_agg_preagg_time_bound_qual(clause, q, nleaves);
        }
        if nv.kind == 2 {
            if !in_list_qual(&nv, qr, err) || has_err(err) {
                return false;
            }
            *nleaves += 1;
            return true;
        }
        if nv.kind == 3 {
            if nv.flag {
                return false;
            }
            let Some((v, attno, is_jint)) = qual_var(nv.inner) else {
                return false;
            };
            qr.r#type = v.typid;
            qr.attno = attno;
            qr.is_jint = is_jint;
            qr.pred = SiftColPred {
                col: if attno > 0 { 0 } else { vatt_leaf(v.subkind) },
                op: if nv.subkind == 0 {
                    SIFT_COLOP_ISNULL
                } else {
                    SIFT_COLOP_NOTNULL
                },
                nvals: 0,
                vals: ptr::null(),
                collid: 0,
                exc_pass: false,
            };
            *nleaves += 1;
            return true;
        }
        let negate = nv.kind == 8;
        let target = if negate { nv.inner } else { clause };
        let Some((v, attno, is_jint)) = qual_var(target) else {
            return false;
        };
        if v.typid != BOOLOID {
            return false;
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
            op: SIFT_COLOP_EQ,
            nvals: 1,
            vals: ptr::addr_of!(qr.val),
            collid: 0,
            exc_pass: false,
        };
        *nleaves += 1;
        true
    }
}

/// Direct C-ABI export of `sift_agg_preagg_compile_qual` (`src/col/f2/agg/preagg_pred.c`).
///
/// # Safety
/// Pointers match `sift_agg_preagg_compile_qual`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_compile_qual(
    clause: *const c_void,
    q: *mut CSiftPreaggQual,
    nleaves: *mut c_int,
) -> bool {
    // SAFETY: runs inside PG FFI frame and raises any PG error after drops finish.
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |eb| {
            compile_qual_inner(clause, q, nleaves, eb)
        })
    }
}

unsafe fn pred_dim(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    p: *const SiftColPred,
    col: c_int,
) -> c_int {
    // SAFETY: `o`, `cd`, `p` are valid; `col` indexes schema cols.
    unsafe {
        let or = &*o;
        let leaf = offer_leaf_of(or, col);
        let d = (*or.schema).cols.cast::<SiftColDef>().add(col as usize);
        let cdr = &*cd;
        for i in 0..usize::from(cdr.ndims) {
            if c_int::from(cdr.dim_leaf[i]) == leaf
                && sift_agg_preagg_pred_on_dim(d, p, u32::from(cdr.dim_kind[i]))
            {
                return i as c_int;
            }
        }
        -1
    }
}

/// Rust implementation of `sift_agg_preagg_qual_col`.
///
/// # Safety
/// `pb`, `o`, `q` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_qual_col(
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    q: *const CSiftPreaggQual,
) -> c_int {
    // SAFETY: pointers are valid per contract.
    unsafe {
        let or = &*o;
        let qr = &*q;
        let ncols = (*or.schema).ncols;
        if qr.attno <= 0 {
            return if qr.pred.col >= 0 && qr.pred.col < ncols {
                qr.pred.col
            } else {
                -1
            };
        }
        let attno = sift_pg_pp_rel_op(
            7,
            0,
            or.rel,
            qr.attno,
            ptr::null(),
            ptr::null(),
            ptr::null_mut(),
        ) as isize as c_int;
        if attno < 0 {
            return -1;
        }
        let pbr = &*pb.cast::<CPartBind>();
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
    // SAFETY: `o`, `cd`, `pb`, `q` are valid.
    unsafe {
        let qr = &*q;
        if qr.kind == PQ_PRED {
            let col = sift_agg_preagg_qual_col(pb.cast(), o, q);
            if col < 0 {
                return false;
            }
            let d = (*(*o).schema).cols.cast::<SiftColDef>().add(col as usize);
            if qr.attno <= 0 {
                let mut arg: CSiftAggCol = core::mem::zeroed();
                arg.typid = qr.r#type;
                arg.jint = qr.is_jint;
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

/// Rust implementation of `sift_agg_preagg_bind_preds`.
///
/// # Safety
/// `o`, `cd`, `pb` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_bind_preds(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: *mut c_void,
) -> c_int {
    // SAFETY: pointers are valid.
    unsafe {
        let or = &*o;
        let pbr = &mut *pb.cast::<CPartBind>();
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
    if z.is_null() || exceptions || !unsafe { sift_agg_preagg_row_dim(d) } || col_has_kinds(d) {
        return false;
    }
    // SAFETY: `z` is non-null; `p.vals` covers `p.nvals`.
    unsafe {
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

pub(crate) unsafe fn sift_agg_preagg_leaf_exact(
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
    leaf: c_int,
    hdr: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `pb`, `o`, `hdr` are valid.
    unsafe {
        let or = &*o;
        let pbr = &*pb;
        let phys = offer_leaf_of(or, leaf);
        let d = &*(*or.schema).cols.cast::<SiftColDef>().add(leaf as usize);
        if !col_has_kinds(d) || !sift_f2_exc_has(pbr.exc.cast(), pbr.nexc, or.g, phys) {
            return true;
        }
        let mut rec: *mut c_void = ptr::null_mut();
        let no_ovf = sift_f2e_pg_gran_hdr_chunk_no_overflow(o, phys, hdr, &mut rec, err);
        !has_err(err) && no_ovf
    }
}

pub(crate) unsafe fn sift_agg_preagg_preds_answerable(
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    // SAFETY: `pb` and `o` are valid.
    unsafe {
        let pbr = &*pb.cast::<CPartBind>();
        let or = &*o;
        for k in 0..(or.npreds.max(0) as usize) {
            if *pbr.pred_dim.add(k) < 0 {
                if or.decided.is_null() {
                    return false;
                }
                if !*or.decided.add(k) {
                    let p = &*or.preds.add(k);
                    let d = &*(*or.schema).cols.cast::<SiftColDef>().add(p.col as usize);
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
    hdr: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `pb`, `o`, `q`, `hdr` are valid.
    unsafe {
        let qr = &*q;
        if qr.kind == PQ_PRED {
            let col = sift_agg_preagg_qual_col(pb.cast(), o, q);
            return sift_agg_preagg_leaf_exact(pb, o, col, hdr, err);
        }
        for i in 0..(qr.nkids.max(0) as usize) {
            if !qual_exact_node(pb, o, qr.kids.add(i), hdr, err) || has_err(err) {
                return false;
            }
        }
        true
    }
}

pub(crate) unsafe fn sift_agg_preagg_quals_exact(
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
    hdr: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `pb`, `o`, `hdr` are valid.
    unsafe {
        let pbr = &*pb;
        for k in 0..(pbr.nquals.max(0) as usize) {
            if !qual_exact_node(pb, o, pbr.quals.add(k), hdr, err) || has_err(err) {
                return false;
            }
        }
        true
    }
}

unsafe fn qual_patched_node(
    pb: *const CPartBind,
    o: *const CSiftF2GranOffer,
    q: *const CSiftPreaggQual,
) -> bool {
    // SAFETY: `pb`, `o`, `q` are valid.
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
            let bloom = (*or
                .patch
                .cast::<crate::f2e_f2agg_ffi::preagg_live_ffi::CLiveGranMap>())
            .attnum_bloom;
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
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
) -> bool {
    // SAFETY: `pb` and `o` are valid.
    unsafe {
        let pbr = &*pb.cast::<CPartBind>();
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
    q: *const CSiftPreaggQual,
) -> bool {
    // SAFETY: `cd`, `grp`, `q` are valid.
    unsafe {
        let qr = &*q;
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
                if !qual_passes(pb, cd, grp, qr.kids.add(i)) {
                    return false;
                }
            }
            return true;
        }
        for i in 0..(qr.nkids.max(0) as usize) {
            if qual_passes(pb, cd, grp, qr.kids.add(i)) {
                return true;
            }
        }
        false
    }
}

pub(crate) unsafe fn sift_agg_preagg_cell_passes(
    pb: *const c_void,
    cd: *const CSiftPreaggCubeDesc,
    o: *const CSiftF2GranOffer,
    grp: *const CSiftPreaggGroupHdr,
) -> bool {
    // SAFETY: pointers are valid.
    unsafe {
        let pbr = &*pb.cast::<CPartBind>();
        let or = &*o;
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
                    or.psets.add(k).cast(),
                )
            {
                return false;
            }
        }
        for k in 0..(pbr.nquals.max(0) as usize) {
            if !qual_passes(pbr, cd, grp, pbr.quals.add(k)) {
                return false;
            }
        }
        true
    }
}
