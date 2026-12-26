//! Rust migration of the setup half of `src/col/f2/agg/scan.c`:
//! column planning, `col_init`, `col_for`, `setup_derived`, `setup_bq`, `setup_spec`,
//! `setup_pipe`, `sift_f2_agg_scan_setup`, and `sift_f2_agg_scan_end`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_abi::agg::{
    SAGG_AVG, SAGG_AVG_DISTINCT, SAGG_C_DATUM, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_COUNT_STAR,
    SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM, SAGG_SUM_DISTINCT,
};
use sift_abi::col::{SIFT_COLD_SHAPE, SIFT_COLS_F8, SIFT_COLT_VARLENA};
use sift_abi::pg::{
    BPCHAROID, BYTEAOID, INT8OID, JSONBOID, NAMEOID, NUMERICOID, TEXTOID, VARCHAROID,
};
use sift_f2_agg::scan::fill_engine::{SAGG_STAGE_ARG, SAGG_STAGE_JOIN};
use sift_f2_agg::scan::scan_plan::{AGG_DCAP_BLOCK, AGG_DCAP_FILTER, leaf_json_tag, vec_dict_cap};
use sift_vec::{VEC_LEN, VEC_WORDS};

use super::member::{member_end_impl, member_new_impl};
use super::pg_scan_host::{
    CF2ScanRelMeta, get_typlenbyval_pg, mcxt_switch, set_inv_err, sift_f2agg_mcxt_create,
    sift_host_pg_mcxt_delete, sift_pg_scan_mcxt_op, sift_pg_scan_rel_meta, sift_pg_scan_setup_op,
};
use super::scan_filter::filter_proof_setup_impl;
use super::scan_pipe_setup::{planned_col_slots, setup_derived, setup_pipe};
use super::{
    AGG_DCAP_GROUP, CAggBin, CAggCol, CAggScan, SIFT_AGG_SCORE_ATTNO, SIFT_VEC_ALIGN, SIFT_VEC_PAD,
    cols_setup_impl, spec_fvec,
};
use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg_exec_f2_ffi::expr_str::{CSiftAggCol, CSiftAggDerive};
use crate::agg1_exec_ffi::agg_class_of_oid;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggSpec};
use crate::r3_aex_ffi::topn_rows::sift_agg_rows_code_key;
use crate::r3_apv_ffi::pipe_ffi::exports::{sift_agg_pipe_dim_slot, sift_agg_vec_col};
use crate::r3_apv_ffi::vexpr_plan_ffi::CSiftAggInCol;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::{err_failed, err_status};

pub(super) use crate::abi::SAGG_SRC_ATTR;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_AGG_SCALE_DATUM;
use crate::f2::agg::consts::SAGG_SRC_DIM;
use crate::f2::agg::consts::SAGG_SRC_ELEM;
use crate::f2::agg::consts::SIFT_AGG_JVIRT_VATT;
use crate::f2::agg::consts::SIFT_COL_ARRLEN_LANES;
pub(super) const SVD_NUM_EXPR: u32 = 6;
pub(super) use crate::f2::agg::consts::SIFT_AGG_MAX_COLS;
pub(super) use crate::f2::agg::consts::SIFT_COL_MAX_LANES;
pub(super) use crate::f2::agg::consts::SVD_PG_EXPR;
pub(super) const SIZEOF_SIFT_I256: usize = 32;

pub(super) struct SyncVec(pub CSiftVec);
// SAFETY: `NO_VEC` is an immutable, zeroed read-only sentinel vector.
unsafe impl Sync for SyncVec {}

pub(super) static NO_VEC: SyncVec = SyncVec(CSiftVec {
    data: ptr::null_mut(),
    valid: ptr::null_mut(),
    sel: ptr::null_mut(),
    len: 0,
    all_valid: false,
    dense: false,
    r#type: 0,
    scale: 0,
    nan: ptr::null(),
    dict: ptr::null(),
    typid: 0,
    typlen: 0,
    typbyval: false,
});

#[inline]
pub(super) unsafe fn sift_agg_xdim_key_col(xd: *const c_void, k: c_int) -> CSiftAggCol {
    unsafe { crate::ile::host_spec::sift_agg_xdim_key_col(xd.cast(), k) }
}

#[inline]
pub(super) unsafe fn sift_agg_derive_vec_type(
    spec: *const CSiftAggSpec,
    d: *const CSiftAggDerive,
) -> u32 {
    unsafe { crate::r3_apv_ffi::s1_exports::sift_agg_derive_vec_type(spec.cast(), d.cast()) }
}

#[inline]
pub(super) unsafe fn sift_agg_spec_pg_inputs(spec: *const CSiftAggSpec) -> c_int {
    unsafe { crate::r3_apv_ffi::s1_exports::sift_agg_spec_pg_inputs(spec.cast()) }
}

#[inline]
pub(super) unsafe fn sift_agg_key_takes_nan(spec: *const CSiftAggSpec, i: c_int) -> bool {
    unsafe { crate::agg_core_b_ffi::pipe_exec::sift_agg_key_takes_nan(spec, i) }
}

#[inline]
unsafe fn sift_agg_vec_of_gen(spec: *const CSiftAggSpec, v: c_int) -> bool {
    unsafe { crate::agg_core::exec::gen_exports::sift_agg_vec_of_gen(spec.cast(), v) }
}

#[inline]
pub(crate) const fn agg_col_class(c: &CSiftAggCol) -> u32 {
    if c.scale == SIFT_AGG_SCALE_DATUM || c.typid == JSONBOID {
        SAGG_C_DATUM
    } else {
        agg_class_of_oid(c.typid)
    }
}

#[inline]
pub(crate) const fn f2_type_bare_bytes(typid: u32) -> bool {
    matches!(typid, TEXTOID | VARCHAROID | BPCHAROID | BYTEAOID | NAMEOID)
}

#[inline]
pub(crate) const fn col_def_value_lanes(d: &SiftColDef) -> c_int {
    let arrlen_head = d.col_type == SIFT_COLT_VARLENA
        && d.lanes == SIFT_COL_ARRLEN_LANES
        && (d.flags & SIFT_COLD_SHAPE) == 0;
    if arrlen_head || (d.flags & SIFT_COLD_SHAPE) != 0 || d.lanes < 2 {
        1
    } else {
        d.lanes as c_int
    }
}

#[inline]
const fn reads_fact(c: &CSiftAggCol) -> bool {
    c.src != SAGG_SRC_DIM && c.src != SAGG_SRC_ELEM
}

#[inline]
pub(crate) unsafe fn spec_nvec(spec: &CSiftAggSpec) -> usize {
    // SAFETY: `spec` is valid.
    unsafe { spec_fvec(spec) + spec.nfcols.max(0) as usize }
}

#[inline]
pub(crate) unsafe fn spec_distinct(spec: &CSiftAggSpec) -> bool {
    for j in 0..(spec.naggs.max(0) as usize) {
        // SAFETY: `j < spec.naggs`.
        if unsafe { (*spec.agg.add(j)).kind } == SAGG_COUNT_DISTINCT {
            return true;
        }
    }
    false
}

#[inline]
pub(super) unsafe fn vec_takes_nan(spec: &CSiftAggSpec, v: c_int) -> bool {
    // SAFETY: `spec` is valid.
    unsafe {
        let fvec = spec_fvec(spec) as c_int;
        let f = v - fvec;
        if f >= 0 && f < spec.nfcols {
            let fc = &spec.fcol[f as usize];
            return fc.typid == NUMERICOID && fc.derive == 0;
        }
        if v >= 2 * spec.naggs {
            return true;
        }
        if v >= 0 && v < spec.naggs {
            let a = &*spec.agg.add(v as usize);
            if agg_item_reads_input(a.kind, a.nxcols) {
                return true;
            }
        }
        sift_agg_vec_of_gen(spec, v)
    }
}

#[inline]
unsafe fn sourceless(s: &CAggScan, c: &CSiftAggCol, err: *mut SiftErrBuf) -> bool {
    if c.derive <= 0 {
        return false;
    }
    // SAFETY: `s.spec.derive` covers `c.derive - 1`.
    unsafe {
        !sift_pg_scan_setup_op(
            12,
            s.spec.cast(),
            ptr::addr_of!((*s.spec).derive[(c.derive - 1) as usize]).cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            0,
            err,
        )
        .is_null()
    }
}

#[inline]
unsafe fn col_gate(c: *mut CAggCol, gate: c_int) -> *mut CAggCol {
    // SAFETY: `c` is valid.
    unsafe {
        if gate > 0 {
            (*c).gates |= 1u64 << (gate - 1);
        }
        if gate < 0 {
            (*c).fcol_used = true;
        }
        if gate == 0 {
            (*c).ungated = true;
        }
    }
    c
}

unsafe fn col_init(
    s: *mut CAggScan,
    leaf: c_int,
    c: &CSiftAggCol,
    key: bool,
    dcap: u8,
    takes_nan: bool,
    headerless: bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s.cols` has capacity `s.cols_cap`.
    unsafe {
        let sr = &mut *s;
        if sr.ncols >= sr.cols_cap {
            set_inv_err(err, "sift agg scan column slot overflow");
            return;
        }
        let n = &mut *sr.cols.add(sr.ncols as usize);
        let jbase = if c.jtype {
            leaf_json_tag((*sr.defs.add(leaf as usize)).col_type)
        } else {
            0
        };
        let is_tbl = sr.is_table && c.jleaf == 0;
        *n = core::mem::zeroed();
        n.leaf = leaf;
        n.attno = c.attno;
        n.scale = c.scale;
        n.json = c.jleaf > 0;
        n.jtype = c.jtype;
        n.jsonb_cast = c.jsonb_cast;
        n.jint = c.jint;
        n.jbase = jbase;
        n.typid = c.typid;
        n.cls = agg_col_class(c);
        n.nan_ok = takes_nan;
        n.key_only = key;
        n.dict_caps = dcap;
        n.is_table = is_tbl;
        n.stage = SAGG_STAGE_ARG;
        n.bare = is_tbl && headerless && f2_type_bare_bytes(c.typid);
        sr.ncols += 1;
    }
}

unsafe fn lane_cols(s: *mut CAggScan, head: c_int, headerless: bool, err: *mut SiftErrBuf) {
    // SAFETY: `s.defs` covers `head`.
    unsafe {
        let lanes = if (*s).is_table {
            1
        } else {
            col_def_value_lanes(&*(*s).defs.add(head as usize))
        };
        for k in 1..lanes {
            let prev_attno = (*(*s).cols.add(((*s).ncols - 1) as usize)).attno;
            let mut lc: CSiftAggCol = core::mem::zeroed();
            lc.attno = prev_attno;
            lc.typid = INT8OID;
            col_init(
                s,
                head + k,
                &lc,
                false,
                AGG_DCAP_BLOCK,
                false,
                headerless,
                err,
            );
            if err_failed(err) {
                return;
            }
            (*(*s).cols.add(((*s).ncols - 1) as usize)).lane = true;
        }
    }
}

unsafe fn member_cols(
    s: *mut CAggScan,
    n: *mut CAggCol,
    c: &CSiftAggCol,
    headerless: bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s`, `n`, `c` are valid.
    unsafe {
        let m = member_new_impl(s, c, err);
        if err_failed(err) || m.is_null() {
            return;
        }
        (*n).member = m;
        let def = &*(*s).defs.add((c.jleaf - 1) as usize);
        (*s).members |=
            (*m).group >= 0 || (c.typid != sift_abi::pg::FLOAT8OID && def.store == SIFT_COLS_F8);
        if (*m).group < 0 || (*m).length {
            return;
        }
        if !init_member_lane_col(s, (*m).group, c.attno, INT8OID, false, headerless, err) {
            return;
        }
        let _ = init_member_lane_col(s, (*m).key, c.attno, TEXTOID, true, headerless, err);
    }
}

#[inline]
fn agg_item_reads_input(kind: u32, nxcols: c_int) -> bool {
    if kind == SAGG_COUNT_STAR || kind == SAGG_GROUPING {
        return false;
    }
    if nxcols > 0 {
        return true;
    }
    matches!(
        kind,
        SAGG_COUNT
            | SAGG_SUM
            | SAGG_AVG
            | SAGG_MIN
            | SAGG_MAX
            | SAGG_SUM_DISTINCT
            | SAGG_AVG_DISTINCT
            | SAGG_COUNT_DISTINCT
    )
}

unsafe fn init_member_lane_col(
    s: *mut CAggScan,
    leaf: c_int,
    attno: c_int,
    typid: u32,
    member_key: bool,
    headerless: bool,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `s` is valid and `col_init` appends to `s.cols` on success.
    unsafe {
        let mut col: CSiftAggCol = core::mem::zeroed();
        col.attno = attno;
        col.typid = typid;
        col_init(s, leaf, &col, false, AGG_DCAP_BLOCK, false, headerless, err);
        if err_failed(err) {
            return false;
        }
        let last = &mut *(*s).cols.add(((*s).ncols - 1) as usize);
        last.lane = true;
        if member_key {
            last.member_key = true;
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn col_for(
    s: *mut CAggScan,
    first: *const c_int,
    mut c: CSiftAggCol,
    key: bool,
    dcap: u8,
    takes_nan: bool,
    gate: c_int,
    headerless: bool,
    err: *mut SiftErrBuf,
) -> *mut CAggCol {
    // SAFETY: `s`, `first`, `s.spec` are live.
    unsafe {
        if c.derive > 0 {
            c = (*(*s).spec).derive[(c.derive - 1) as usize].src;
        }
        if c.attno >= SIFT_AGG_JVIRT_VATT {
            let mut vc: CSiftAggCol = core::mem::zeroed();
            let _ = sift_pg_scan_setup_op(
                7,
                (*s).spec.cast(),
                ptr::null(),
                ptr::addr_of_mut!(vc).cast(),
                (c.typid as usize) as *mut c_void,
                (c.scale as isize) as *mut c_void,
                c.attno,
                err,
            );
            if err_failed(err) {
                return ptr::null_mut();
            }
            c = vc;
        }
        let leaf = if c.attno == SIFT_AGG_SCORE_ATTNO {
            -1
        } else if c.jleaf > 0 {
            c.jleaf - 1
        } else {
            *first.add(c.attno as usize)
        };
        let cls = agg_col_class(&c);
        for i in 0..((*s).ncols.max(0) as usize) {
            let ci = &mut *(*s).cols.add(i);
            if ci.leaf == leaf
                && !ci.lane
                && ci.jmember == c.jmember
                && ci.jtype == c.jtype
                && ci.jsonb_cast == c.jsonb_cast
                && ci.jint == c.jint
                && ci.cls == cls
            {
                ci.key_only &= key;
                ci.dict_caps |= dcap;
                ci.nan_ok &= takes_nan || ci.cls == SAGG_C_DATUM;
                return col_gate(ci, gate);
            }
        }
        col_init(s, leaf, &c, key, dcap, takes_nan, headerless, err);
        if err_failed(err) {
            return ptr::null_mut();
        }
        let n = col_gate((*s).cols.add(((*s).ncols - 1) as usize), gate);
        (*n).jmember = c.jmember;
        if c.jmember > 0 {
            member_cols(s, n, &c, headerless, err);
        } else if (*n).cls == SAGG_C_DATUM {
            (*n).nan_ok = true;
            (*n).def = (*s).defs.add(leaf as usize);
            get_typlenbyval_pg(
                c.typid,
                ptr::addr_of_mut!((*n).typlen),
                ptr::addr_of_mut!((*n).typbyval),
                err,
            );
            if !err_failed(err) {
                lane_cols(s, leaf, headerless, err);
            }
        }
        n
    }
}

pub(super) unsafe fn slot_of(
    s: *mut CAggScan,
    first: *const c_int,
    c: &CSiftAggCol,
    takes_nan: bool,
    headerless: bool,
    err: *mut SiftErrBuf,
) -> c_int {
    // SAFETY: `s` and `s.pipe` are valid.
    unsafe {
        if c.derive > 0 {
            return (*s).ncols + c.derive - 1;
        }
        if c.src == SAGG_SRC_DIM {
            return sift_agg_pipe_dim_slot((*s).pipe.cast(), c.dim, c.slot);
        }
        let col = col_for(
            s,
            first,
            *c,
            false,
            AGG_DCAP_BLOCK,
            takes_nan,
            0,
            headerless,
            err,
        );
        if col.is_null() {
            return 0;
        }
        col.offset_from((*s).cols) as c_int
    }
}

struct BqColsCtx {
    s: *mut CAggScan,
    first: *const c_int,
    stage: u8,
    headerless: bool,
    err: *mut SiftErrBuf,
}

unsafe fn input_col_cb(
    arg: *mut c_void,
    c: *const CSiftAggInCol,
    takes_nan: bool,
) -> *const CSiftVec {
    // SAFETY: `arg` points to `BqColsCtx`.
    unsafe {
        let b = &*arg.cast::<BqColsCtx>();
        let dcap = if (*(*b.s).spec).ext.is_null() {
            AGG_DCAP_FILTER
        } else {
            AGG_DCAP_BLOCK
        };
        let mut sc: CSiftAggCol = core::mem::zeroed();
        sc.attno = c_int::from((*c).attno);
        sc.typid = (*c).typid;
        sc.scale = c_int::from((*c).scale);
        let col = col_for(
            b.s,
            b.first,
            sc,
            false,
            dcap,
            takes_nan,
            0,
            b.headerless,
            b.err,
        );
        if col.is_null() {
            return ptr::null();
        }
        if b.stage < (*col).stage {
            (*col).stage = b.stage;
        }
        ptr::addr_of!((*col).vec)
    }
}

unsafe extern "C" fn bq_col_cb(arg: *mut c_void, c: *const CSiftAggInCol) -> *const CSiftVec {
    // SAFETY: forwards to `input_col_cb`.
    unsafe { input_col_cb(arg, c, false) }
}

unsafe extern "C" fn pg_col_cb(arg: *mut c_void, c: *const CSiftAggInCol) -> *const CSiftVec {
    // SAFETY: forwards to `input_col_cb`.
    unsafe { input_col_cb(arg, c, true) }
}

unsafe fn setup_spec(
    s: *mut CAggScan,
    first: *const c_int,
    headerless: bool,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s` and `s.spec` are live.
    unsafe {
        let spec = &*(*s).spec;
        let x = spec.ext;
        let fvec = spec_fvec(spec);
        let nvec = spec_nvec(spec);

        for i in 0..(spec.nkeys.max(0) as usize) {
            let kcol = *spec.key.add(i);
            if reads_fact(&kcol) && !sourceless(&*s, &kcol, err) {
                let k_ok = x.is_null() && (!spec.rows || sift_agg_rows_code_key(spec, i as c_int));
                let takes_nan = sift_agg_key_takes_nan(spec, i as c_int);
                let col = col_for(
                    s,
                    first,
                    kcol,
                    k_ok,
                    if k_ok { AGG_DCAP_GROUP } else { AGG_DCAP_BLOCK },
                    takes_nan,
                    0,
                    headerless,
                    err,
                );
                if err_failed(err) {
                    return;
                }
                *(*s).keyvec.add(i) = ptr::addr_of_mut!((*col).vec);
            }
        }
        for v in 0..nvec {
            let vc = sift_agg_vec_col(spec, v as c_int);
            if !vc.is_null() && reads_fact(&*vc) && !sourceless(&*s, &*vc, err) {
                let gate = if v >= fvec {
                    -1
                } else {
                    crate::r3_apv_ffi::pipe_ffi::exports::sift_agg_vec_fclause(spec, v as c_int)
                };
                let ak = if v < spec.naggs.max(0) as usize {
                    (*spec.agg.add(v)).kind
                } else {
                    0
                };
                let dcap = vec_dict_cap(!x.is_null(), v as i32, fvec as i32, spec.naggs, ak);
                let col = col_for(
                    s,
                    first,
                    *vc,
                    false,
                    dcap,
                    vec_takes_nan(spec, v as c_int),
                    gate,
                    headerless,
                    err,
                );
                if err_failed(err) {
                    return;
                }
                *(*s).argvec.add(v) = ptr::addr_of_mut!((*col).vec);
            }
        }
        if !x.is_null() {
            let xr = &*x;
            for d in 0..(xr.ndims.max(0) as usize) {
                let xd = &xr.dim[d];
                for k in 0..(xd.nkeys.max(0) as usize) {
                    if xd.kx[k] == 0 && xd.fsrc[k] == SAGG_SRC_ATTR {
                        let key = sift_agg_xdim_key_col(ptr::from_ref(xd).cast(), k as c_int);
                        let col = col_for(
                            s,
                            first,
                            key,
                            false,
                            AGG_DCAP_BLOCK,
                            key.scale == SIFT_AGG_SCALE_DATUM,
                            0,
                            headerless,
                            err,
                        );
                        if err_failed(err) {
                            return;
                        }
                        if SAGG_STAGE_JOIN < (*col).stage {
                            (*col).stage = SAGG_STAGE_JOIN;
                        }
                    }
                }
            }
            for i in 0..(xr.nrcol.max(0) as usize) {
                let rc = xr.rcol[i];
                if rc.src == SAGG_SRC_ATTR && rc.derive == 0 {
                    let col = col_for(
                        s,
                        first,
                        rc,
                        false,
                        AGG_DCAP_BLOCK,
                        true,
                        0,
                        headerless,
                        err,
                    );
                    if err_failed(err) {
                        return;
                    }
                    if SAGG_STAGE_JOIN < (*col).stage {
                        (*col).stage = SAGG_STAGE_JOIN;
                    }
                }
            }
        }
        setup_derived(s, first, headerless, err);
        if err_failed(err) {
            return;
        }
        for i in 0..(spec.nfcols.max(0) as usize) {
            let drv = spec.fcol[i].derive;
            if drv > 0 {
                *(*s).argvec.add(fvec + i) =
                    ptr::addr_of_mut!((*(*s).derived.add((drv - 1) as usize)).out_vec);
            }
        }
        if !spec.vqual.is_null() {
            let mut bq_ctx = BqColsCtx {
                s,
                first,
                stage: 1,
                headerless,
                err,
            };
            let _ = sift_pg_scan_setup_op(
                8,
                s.cast(),
                ptr::null(),
                bq_col_cb as *mut c_void,
                ptr::addr_of_mut!(bq_ctx).cast(),
                ptr::addr_of_mut!(bq_ctx.stage).cast(),
                0,
                err,
            );
            if err_failed(err) {
                return;
            }
        }
        for k in 0..((*s).nderived.max(0) as usize) {
            let dv = &mut *(*s).derived.add(k);
            let dr = &*dv.d.cast::<CSiftAggDerive>();
            if dr.kind == SVD_PG_EXPR {
                let mut pg_ctx = BqColsCtx {
                    s,
                    first,
                    stage: SAGG_STAGE_ARG,
                    headerless,
                    err,
                };
                dv.pg = sift_pg_scan_setup_op(
                    0,
                    (*s).spec.cast(),
                    dv.d.cast(),
                    pg_col_cb as *mut c_void,
                    ptr::addr_of_mut!(pg_ctx).cast(),
                    dv.pgin.as_mut_ptr().cast(),
                    0,
                    err,
                )
                .cast();
                if err_failed(err) {
                    return;
                }
            }
        }
        let nb = spec.nbins.max(0) as usize;
        (*s).bins = host_alloc_in(ptr::null_mut(), nb.max(1) * size_of::<CAggBin>(), 8, true)
            .cast::<CAggBin>();
        if (*s).bins.is_null() {
            return;
        }
        for b in 0..nb {
            let bn = &mut *(*s).bins.add(b);
            (*s).nbins += 1;
            let sb = &spec.bin[b];
            bn.key = sb.key;
            let _ = sift_pg_scan_setup_op(
                1,
                ptr::from_ref(sb).cast(),
                ptr::null(),
                bn.bin.as_mut_ptr().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                err,
            );
            if err_failed(err) {
                return;
            }
            bn.src = *(*s).keyvec.add(bn.key as usize);
            bn.out = host_alloc_in(
                ptr::null_mut(),
                VEC_LEN * size_of::<i64>() + SIFT_VEC_PAD,
                SIFT_VEC_ALIGN,
                false,
            )
            .cast::<i64>();
            bn.nulls =
                host_alloc_in(ptr::null_mut(), VEC_WORDS * size_of::<u64>(), 8, true).cast::<u64>();
            *(*s).keyvec.add(bn.key as usize) = ptr::addr_of_mut!(bn.vec);
        }
    }
}

pub(super) unsafe fn col_slots(
    s: &CAggScan,
    first: *const c_int,
    c: &CSiftAggCol,
    err: *mut SiftErrBuf,
) -> c_int {
    // SAFETY: `s`, `first`, `s.defs` are valid.
    unsafe {
        if !reads_fact(c) || sourceless(s, c, err) {
            return 0;
        }
        if c.jmember > 0 {
            return 3;
        }
        if s.is_table || c.jleaf > 0 {
            return 1;
        }
        if c.attno > 0 && *first.add(c.attno as usize) >= 0 {
            return col_def_value_lanes(&*s.defs.add(*first.add(c.attno as usize) as usize));
        }
        1
    }
}

pub(crate) unsafe fn scan_setup_impl(
    s: *mut CAggScan,
    defs: *const SiftColDef,
    first: *const c_int,
    star: *mut c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s`, `defs`, `first` are valid.
    unsafe {
        let mut meta = CF2ScanRelMeta::default();
        if (*s).is_table && !(*s).host.is_null() {
            let _ = sift_pg_scan_rel_meta((*s).host, true, &mut meta, err);
            if err_failed(err) {
                return;
            }
        }
        let headerless = meta.headerless;
        let spec = &*(*s).spec;
        let nvec = spec_nvec(spec);
        let cx = sift_pg_scan_mcxt_op(
            0,
            ptr::null_mut(),
            c"sift agg scan".as_ptr().cast(),
            ptr::null_mut(),
            err,
        );
        if err_failed(err) || cx.is_null() {
            return;
        }
        (*s).cx = cx;
        let old = mcxt_switch(cx, err);
        (*s).defs = defs;
        (*s).star = star;
        (*s).grans0 = if (*s).stats.is_null() {
            0
        } else {
            (*(*s).stats).grans
        };
        (*s).first = first;
        (*s).cols_cap = planned_col_slots(&*s, first, err);
        if !err_failed(err) {
            (*s).cols = host_alloc_in(
                ptr::null_mut(),
                ((*s).cols_cap.max(1) as usize) * size_of::<CAggCol>(),
                8,
                true,
            )
            .cast::<CAggCol>();
            (*s).keyvec = host_alloc_in(
                ptr::null_mut(),
                (spec.nkeys.max(1) as usize) * size_of::<*mut CSiftVec>(),
                8,
                true,
            )
            .cast::<*mut CSiftVec>();
            (*s).argvec = host_alloc_in(
                ptr::null_mut(),
                nvec.max(1) * size_of::<*mut CSiftVec>(),
                8,
                true,
            )
            .cast::<*mut CSiftVec>();
            setup_spec(s, first, headerless, err);
        }
        if !err_failed(err) && !spec.scope_weights.is_null() {
            let sw = &*spec
                .scope_weights
                .cast::<crate::agg_plan_ffi::scope_abi::CSiftScopeWeights>();
            let sc: CSiftAggCol = *ptr::from_ref(&sw.col).cast::<CSiftAggCol>();
            let col = col_for(
                s,
                first,
                sc,
                false,
                AGG_DCAP_BLOCK,
                false,
                0,
                headerless,
                err,
            );
            if !err_failed(err) && !col.is_null() {
                (*s).scope_member = ptr::addr_of!((*col).vec);
            }
        }
        if !err_failed(err) {
            for i in 0..((*s).ncols.max(0) as usize) {
                let ci = &*(*s).cols.add(i);
                if (ci.json || ci.cls == SAGG_C_DATUM) && (*s).batch_cx.is_null() {
                    (*s).batch_cx = sift_f2agg_mcxt_create(
                        ptr::null_mut(),
                        c"sift agg json exceptions".as_ptr(),
                        err,
                    );
                    if err_failed(err) {
                        break;
                    }
                }
            }
        }
        if !err_failed(err) {
            cols_setup_impl(s, err);
        }
        if !err_failed(err) && !spec.ext.is_null() {
            let x: &CSiftAggExt = &*spec.ext;
            if x.ndims > 0 || x.series.lo > 0 {
                setup_pipe(s, first, star, headerless, err);
            }
        }
        if !err_failed(err) {
            filter_proof_setup_impl(s, err);
        }
        let _ = mcxt_switch(old, err);
    }
}

/// Direct C-ABI export of `sift_f2_agg_scan_setup` (called by `f2as_arms_hooks.c`).
///
/// # Safety
/// All pointers must match `sift_f2_agg_scan_setup` in `col/f2/agg/scan_int.h`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_scan_setup(
    s: *mut CAggScan,
    defs: *const SiftColDef,
    first: *const c_int,
    star: *mut c_void,
) {
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            scan_setup_impl(s, defs, first, star, eb);
            err_status(eb)
        });
    }
}

pub(crate) unsafe fn scan_end_impl(s: *mut CAggScan, err: *mut SiftErrBuf) {
    // SAFETY: `s` is valid.
    unsafe {
        member_end_impl(s, err);
        if !err_failed(err) && !(*s).cx.is_null() {
            let _ = sift_host_pg_mcxt_delete((*s).cx, err);
        }
    }
}

/// Direct C-ABI export of `sift_f2_agg_scan_end` (called by `f2as_arms_hooks.c`).
///
/// # Safety
/// `s` must be a valid `AggScan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_agg_scan_end(s: *mut CAggScan) {
    // SAFETY: pushes `SiftFfiFrame` and rethrows PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            scan_end_impl(s, eb);
            err_status(eb)
        });
    }
}
