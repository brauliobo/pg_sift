//! `SIFT_HOST_TRY`-guarded Format 1 LATERAL unnest state, column mapping,
//! trampolines, and `sift_cpg_un_op` dispatch (`src/host_pg/f1_leaf_a2.c` op 2/3).

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::CSiftBatchSel;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::plan_pg_ffi::sift_agg_class;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggScanStats, CSiftAggSpec, CSiftAggXElem};
use crate::r3_aex_ffi::unnest_plan_ffi::CSiftUnEmit;
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_f1_bm_ffi::f1_engine::pg_unnest_batch::un_op_batch;
use crate::r3_f1_bm_ffi::f1_engine::pg_unnest_open::un_op_open;
use crate::r3_f1_bm_ffi::f1_engine::preagg_orch::AggAccC;
use crate::r3_f1_bm_ffi::f1_engine::unnest_driver::{
    sift_rs_f1_un_cnt_offer, sift_rs_f1_un_cube_offer,
};
pub(super) use crate::r3_f1_bm_ffi::f1_engine::{
    SAGG_C_DATUM, SAGG_C_F64, SAGG_C_NONE, SAGG_C_TEXT, SAGG_COUNT_STAR, SAGG_E_EACH,
    SAGG_E_EACH_TEXT, SAGG_E_ELEMS_TEXT, SAGG_E_MEMBERS, SAGG_E_PATH, SAGG_E_RECORDSET,
    SAGG_E_UNNEST, SAGG_SRC_ATTR, SIFT_AGG_JLEAF_VATT, SIFT_AGG_SCALE_DATUM, SIFT_AGG_XFLAG_VATT,
    SIFT_COLOP_ISNULL, SIFT_COLOP_LT, SVD_PG_EXPR, SVEC_DATUM, SVEC_F64, SVEC_I64, SVEC_NUM64,
    SVEC_STRVIEW, sift_agg_col_input_attno, sift_agg_col_is_flag,
    sift_agg_unnest_cardinality_input, sift_agg_vatt_col, sift_agg_vatt_is_json,
};
use crate::r3_f1_bm_ffi::pg_req_a::{
    ERRCODE_FEATURE_NOT_SUPPORTED, ERRCODE_PROGRAM_LIMIT_EXCEEDED, SiftF1APgReq, f1a2_try,
    pg_rs_call,
};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    list_len, list_nth_ptr, mcxt_switch, pg_error, rel_meta_info,
};
pub(super) use crate::r3_f1_ws_ffi::abi::SIFT_AGG_MAX_COLS;
use crate::r3_f1_ws_ffi::abi::{
    SiftF1ElemBatchC, SiftF1ElemSpecC, SiftF1RangeC, SiftF1ScanC, SiftSrcUnitC,
};
use crate::r3_f1_ws_ffi::abi_src::{SiftAggInColC, SiftAggInputC, SiftVecC};
use crate::r3_f1_ws_ffi::amscan::pg_ops::{call1_infallible, status_from_res};

pub(super) use crate::agg_core::plan::consts::INNER_VAR;
pub(super) use crate::r3_aex_ffi::agg_abi::{
    SIFT_AGG_XCMPS, SIFT_AGG_XELEM_COLS, SIFT_AGG_XSTREAMS, SIFT_AGG_XTESTS,
};
pub(super) use crate::r3_f1_ws_ffi::abi::SIFT_F1_MAX_ELEM_COLS;
pub(super) use crate::unnest_pg::abi::{SIFT_UN_FN_EXISTS, SIFT_UN_FN_GROUPS, SIFT_UN_FN_JOIN};
pub(super) use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
pub(super) use sift_abi::pg::{BOOLOID, FLOAT8OID, INT2OID, INT4OID, NUMERICOID};

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct UnCol {
    pub attno: c_int,
    pub typid: u32,
    pub scale: c_int,
    pub cls: c_int,
    pub month: bool,
    pub nan_refused: bool,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct UnStream {
    pub el: *const CSiftAggXElem,
    pub etype: [u32; SIFT_AGG_XELEM_COLS],
    pub typlen: i16,
    pub typbyval: bool,
    pub typalign: i8,
    pub rec: *mut c_void,
    pub arr: *mut c_void,
    pub heap_att: i16,
}

pub(super) use crate::flip2_f1::src_zone::SiftColPruneC;

pub(crate) struct UnRun {
    pub spec: *const CSiftAggSpec,
    pub star: *mut c_void,
    pub x: *const CSiftAggExt,
    pub index: *mut c_void,
    pub stats: *mut CSiftAggScanStats,
    pub nel: c_int,
    pub ntests: c_int,
    pub nst: c_int,
    pub bcx: *mut HostMemCtx,
    pub pidx: *mut u32,
    pub eidx: *mut u32,
    pub estate: *mut c_void,
    pub econtext: *mut c_void,
    pub heap_slot: *mut c_void,
    pub heap_atts: Vec<i16>,
    pub hval: [usize; SIFT_AGG_MAX_COLS],
    pub hnull: [bool; SIFT_AGG_MAX_COLS],
    pub hqual: *mut c_void,
    pub st: [UnStream; SIFT_AGG_XSTREAMS],
    pub probe: *mut c_void,
    pub ncols: c_int,
    pub cols: [UnCol; SIFT_AGG_MAX_COLS],
    pub outer_slot: [c_int; SIFT_AGG_XTESTS * SIFT_AGG_XCMPS],
    pub outer_att: [i16; SIFT_AGG_XTESTS * SIFT_AGG_XCMPS],
    pub has_where: bool,
    pub where_flags: bool,
    pub where_clause: [u8; 256],
    pub wvecs: Vec<*mut SiftVecC>,
    pub wcol: Vec<c_int>,
    pub flag_where: [bool; SIFT_AGG_XTESTS],
    pub flag_used: [bool; SIFT_AGG_XTESTS],
    pub flagv: [SiftVecC; SIFT_AGG_XTESTS],
    pub flag_data: [*mut i64; SIFT_AGG_XTESTS],
    pub flag_valid: [*mut u64; SIFT_AGG_XTESTS],
    pub eev: *mut c_void,
    pub bq: *mut c_void,
    pub nbq: c_int,
    pub bqcol: [c_int; SIFT_AGG_MAX_COLS],
    pub bqv: [SiftVecC; SIFT_AGG_MAX_COLS],
    pub tests: *mut c_void,
    pub path_bounds: *mut c_void,
    pub heap_test: [*mut c_void; SIFT_AGG_XTESTS],
    pub yes: [[u64; SIFT_VEC_WORDS]; SIFT_AGG_XTESTS],
    pub known: [[u64; SIFT_VEC_WORDS]; SIFT_AGG_XTESTS],
    pub eused: [bool; SIFT_AGG_XELEM_COLS],
    pub obs: CSiftBatchSel,
    pub bs: CSiftBatchSel,
    pub em: CSiftUnEmit,
    pub pipe: *mut c_void,
    pub row_slot: c_int,
    pub r#in: SiftAggInputC,
    pub has_elems: bool,
    pub espec: [SiftF1ElemSpecC; SIFT_AGG_XSTREAMS],
    pub elems: *const SiftColPruneC,
    pub cube: *const c_void,
    pub src: *mut c_void,
    pub reread_unit: u64,
    pub poison: [u64; SIFT_VEC_WORDS],
    pub held: [u64; SIFT_VEC_WORDS],
    pub fv: [SiftVecC; SIFT_AGG_MAX_COLS],
}

pub(crate) struct F1UnnestArmMap {
    pub col: [c_int; SIFT_AGG_MAX_COLS],
    pub child: [c_int; SIFT_F1_MAX_ELEM_COLS],
    pub vcol: [SiftVecC; SIFT_AGG_MAX_COLS],
    pub vraises: [*const u64; SIFT_AGG_MAX_COLS],
    pub eb: SiftF1ElemBatchC,
    pub eb_ptr: *const SiftF1ElemBatchC,
}

pub(crate) fn new_unrun_zeroed() -> UnRun {
    UnRun {
        spec: ptr::null(),
        star: ptr::null_mut(),
        x: ptr::null(),
        index: ptr::null_mut(),
        stats: ptr::null_mut(),
        nel: 0,
        ntests: 0,
        nst: 0,
        bcx: ptr::null_mut(),
        pidx: ptr::null_mut(),
        eidx: ptr::null_mut(),
        estate: ptr::null_mut(),
        econtext: ptr::null_mut(),
        heap_slot: ptr::null_mut(),
        heap_atts: Vec::new(),
        hval: [0; SIFT_AGG_MAX_COLS],
        hnull: [false; SIFT_AGG_MAX_COLS],
        hqual: ptr::null_mut(),
        st: unsafe { MaybeUninit::zeroed().assume_init() },
        probe: ptr::null_mut(),
        ncols: 0,
        cols: unsafe { MaybeUninit::zeroed().assume_init() },
        outer_slot: [0; SIFT_AGG_XTESTS * SIFT_AGG_XCMPS],
        outer_att: [0; SIFT_AGG_XTESTS * SIFT_AGG_XCMPS],
        has_where: false,
        where_flags: false,
        where_clause: [0; 256],
        wvecs: Vec::new(),
        wcol: Vec::new(),
        flag_where: [false; SIFT_AGG_XTESTS],
        flag_used: [false; SIFT_AGG_XTESTS],
        flagv: unsafe { MaybeUninit::zeroed().assume_init() },
        flag_data: [ptr::null_mut(); SIFT_AGG_XTESTS],
        flag_valid: [ptr::null_mut(); SIFT_AGG_XTESTS],
        eev: ptr::null_mut(),
        bq: ptr::null_mut(),
        nbq: 0,
        bqcol: [0; SIFT_AGG_MAX_COLS],
        bqv: unsafe { MaybeUninit::zeroed().assume_init() },
        tests: ptr::null_mut(),
        path_bounds: ptr::null_mut(),
        heap_test: [ptr::null_mut(); SIFT_AGG_XTESTS],
        yes: [[0; SIFT_VEC_WORDS]; SIFT_AGG_XTESTS],
        known: [[0; SIFT_VEC_WORDS]; SIFT_AGG_XTESTS],
        eused: [false; SIFT_AGG_XELEM_COLS],
        obs: unsafe { MaybeUninit::zeroed().assume_init() },
        bs: unsafe { MaybeUninit::zeroed().assume_init() },
        em: unsafe { MaybeUninit::zeroed().assume_init() },
        pipe: ptr::null_mut(),
        row_slot: -1,
        r#in: unsafe { MaybeUninit::zeroed().assume_init() },
        has_elems: false,
        espec: unsafe { MaybeUninit::zeroed().assume_init() },
        elems: ptr::null(),
        cube: ptr::null(),
        src: ptr::null_mut(),
        reread_unit: 0,
        poison: [0; SIFT_VEC_WORDS],
        held: [0; SIFT_VEC_WORDS],
        fv: unsafe { MaybeUninit::zeroed().assume_init() },
    }
}

#[inline]
pub(super) fn un_vec_type(cls: c_int) -> u32 {
    let cu = cls as u32;
    if cu == SAGG_C_F64 {
        SVEC_F64
    } else if cu == SAGG_C_TEXT {
        SVEC_STRVIEW
    } else {
        SVEC_I64
    }
}

#[inline]
pub(super) fn un_col_vec_type(c: &UnCol) -> u32 {
    if c.scale == SIFT_AGG_SCALE_DATUM {
        SVEC_DATUM
    } else if c.typid == NUMERICOID {
        SVEC_NUM64
    } else {
        un_vec_type(c.cls)
    }
}

#[inline]
pub(super) fn un_reads_batch(c: &CSiftAggCol) -> bool {
    c.src == SAGG_SRC_ATTR && c.derive == 0 && !sift_agg_col_is_flag(c)
}

pub(super) unsafe fn un_heap_column(u: &UnRun, att: c_int) -> Result<i16, SiftError> {
    if unsafe { (*u.spec).is_table } {
        Ok(att as i16)
    } else {
        let im = unsafe { rel_meta_info(u.index)? };
        Ok(unsafe { *im.indkey.add((att - 1) as usize) })
    }
}

pub(super) fn un_scan(u: &UnRun, range: *const SiftF1RangeC) -> SiftF1ScanC {
    let mut s: SiftF1ScanC = unsafe { MaybeUninit::zeroed().assume_init() };
    s.range = range;
    if u.has_elems {
        s.elem = u.espec.as_ptr();
        s.nelem = u.nst;
    }
    s
}

pub(super) fn un_heap_att(u: &mut UnRun, att: i16) {
    if att > 0 && !u.heap_atts.contains(&att) {
        u.heap_atts.push(att);
    }
}

pub(super) unsafe fn un_heap_expr(u: &mut UnRun, e: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut res_es = SiftF1APgReq::sub(0).i(1, 2).i(2, 5).p(0, u.estate);
    unsafe { f1a2_try(2, &mut res_es)? };
    let old = unsafe { mcxt_switch(res_es.p[1].cast()) };
    let mut rpe = SiftF1APgReq::sub(0).i(1, 2).i(2, 3).p(0, e).p(1, u.estate);
    let st = unsafe { f1a2_try(2, &mut rpe) };
    unsafe { mcxt_switch(old) };
    st?;
    let mut rpv = SiftF1APgReq::sub(1).i(1, 2).i(2, 0).p(0, e);
    unsafe { f1a2_try(3, &mut rpv)? };
    let n = unsafe { list_len(rpv.p[1]) };
    for i in 0..n {
        let v = unsafe { list_nth_ptr(rpv.p[1], i) };
        let mut vi = SiftF1APgReq::sub(1).i(1, 0).p(0, v);
        unsafe { call1_infallible(1, &mut vi) };
        un_heap_att(u, vi.i32s[4] as i16);
    }
    Ok(rpe.p[2])
}

pub(super) unsafe fn un_col_index_impl(
    u: &mut UnRun,
    col: &CSiftAggCol,
    month: bool,
) -> Result<c_int, SiftError> {
    let mut c = *col;
    if sift_agg_vatt_is_json(c.attno) {
        c = sift_agg_vatt_col(c.attno, c.attno, c.typid, c.scale);
    }
    let cls = unsafe { sift_agg_class(c.typid) };
    let presence = c.jtype && c.typid == BOOLOID;
    let attno = if presence {
        sift_agg_col_input_attno(&c)
    } else if c.jleaf > 0 {
        SIFT_AGG_JLEAF_VATT + c.jleaf - 1
    } else {
        c.attno
    };
    if (c.jtype && !presence)
        || (c.attno >= SIFT_AGG_JLEAF_VATT && c.jleaf == 0)
        || cls as u32 == SAGG_C_DATUM
        || cls as u32 == SAGG_C_NONE
    {
        return unsafe {
            pg_error(
                ERRCODE_FEATURE_NOT_SUPPORTED,
                &format!(
                    "the aggregate scan of an unnest over Format 1 reads no column of type {}",
                    c.typid
                ),
                None,
                Some("Group by and aggregate integer, numeric, date, timestamp, float8 or text columns of the table that is unnested."),
            )
        }
        .map(|()| 0);
    }
    for i in 0..u.ncols as usize {
        if u.cols[i].attno == attno && u.cols[i].month == month && u.cols[i].scale == c.scale {
            return Ok(i as c_int);
        }
    }
    if u.ncols as usize == SIFT_AGG_MAX_COLS {
        return unsafe {
            pg_error(
                ERRCODE_PROGRAM_LIMIT_EXCEEDED,
                &format!("the aggregate scan of an unnest reads at most {SIFT_AGG_MAX_COLS} columns of the table"),
                None,
                Some("Aggregate fewer columns of the table that is unnested."),
            )
        }
        .map(|()| 0);
    }
    let idx = u.ncols as usize;
    u.cols[idx] = UnCol {
        attno,
        typid: c.typid,
        scale: c.scale,
        cls,
        month,
        nan_refused: false,
    };
    u.ncols += 1;
    Ok(idx as c_int)
}

pub(super) unsafe fn un_add_col(
    u: &mut UnRun,
    col: &CSiftAggCol,
    month: bool,
    takes_nan: bool,
) -> Result<(), SiftError> {
    let idx = unsafe { un_col_index_impl(u, col, month)? } as usize;
    u.cols[idx].nan_refused |= !takes_nan;
    Ok(())
}

pub(super) unsafe extern "C" fn un_col_idx_tramp(
    arg: *mut c_void,
    col: *const CSiftAggCol,
    month: bool,
) -> c_int {
    let mut out = 0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = un_col_index_impl(&mut *arg.cast::<UnRun>(), &*col, month)?;
                Ok(())
            })
        });
    }
    out
}

pub(super) unsafe extern "C" fn un_test_col_tramp(
    arg: *mut c_void,
    col: *const CSiftAggCol,
) -> c_int {
    let mut out = 0;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let u = &mut *arg.cast::<UnRun>();
                let i = un_col_index_impl(u, &*col, false)?;
                u.cols[i as usize].nan_refused = true;
                out = i;
                Ok(())
            })
        });
    }
    out
}

pub(super) unsafe extern "C" fn un_bq_col_tramp(
    arg: *mut c_void,
    c_p: *const SiftAggInColC,
) -> *const SiftVecC {
    let mut out = ptr::null();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let u = &mut *arg.cast::<UnRun>();
                let c = &*c_p;
                let col = if sift_agg_vatt_is_json(c_int::from(c.attno)) {
                    crate::r3_f2su_ffi::unnest_run::host::sift_agg_spec_vatt_col(
                        u.spec,
                        c_int::from(c.attno),
                        c.typid,
                        c_int::from(c.scale),
                    )
                } else {
                    let mut x: CSiftAggCol = MaybeUninit::zeroed().assume_init();
                    x.attno = c_int::from(c.attno);
                    x.typid = c.typid;
                    x.scale = c_int::from(c.scale);
                    x
                };
                let nbq = u.nbq as usize;
                let is_card = sift_agg_unnest_cardinality_input(ptr::addr_of!((*u.x).elem), c_p);
                u.bqcol[nbq] = if is_card {
                    -1
                } else {
                    un_col_index_impl(u, &col, false)?
                };
                u.nbq += 1;
                out = ptr::addr_of!(u.bqv[nbq]);
                Ok(())
            })
        });
    }
    out
}

pub(crate) unsafe fn sift_cpg_un_cube_has_rollup(rd: *const c_void) -> bool {
    let mut r = SiftF1APgReq::sub(1).i(1, 1).i(2, 14).p(0, rd.cast_mut());
    let _ = unsafe { f1a2_try(2, &mut r) };
    r.b[0]
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_cpg_un_cube_emit(
    u_p: *mut c_void,
    ev: *mut SiftVecC,
    nel: c_int,
    keep: *mut u64,
    acc: *const AggAccC,
    n: u32,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let u = unsafe { &mut *u_p.cast::<UnRun>() };
            unsafe { ptr::write_bytes(keep, 0, SIFT_VEC_WORDS + 1) };
            if !u.eev.is_null() {
                let mut re = SiftF1APgReq::sub(1)
                    .i(1, 2)
                    .i(2, 6)
                    .p(0, u.eev)
                    .p(1, ev.cast())
                    .u(0, n)
                    .p(2, ptr::null_mut())
                    .p(3, keep.cast())
                    .b(1, true);
                unsafe { f1a2_try(3, &mut re)? };
            } else {
                for i in 0..n as usize {
                    unsafe { *keep.add(i >> 6) |= 1u64 << (i & 63) };
                }
            }
            for e in 0..nel as usize {
                unsafe { (*ev.add(e)).len = n as u16 };
            }
            let mut rem = SiftF1APgReq::sub(1)
                .i(1, 2)
                .i(2, 5)
                .p(0, ptr::addr_of_mut!(u.em).cast())
                .p(1, ev.cast())
                .p(2, keep.cast())
                .p(3, acc.cast_mut().cast())
                .u(0, n);
            unsafe { f1a2_try(3, &mut rem) }
        })(),
        eb,
    )
}

pub(crate) unsafe fn sift_cpg_f1rd_seg_elem_count(
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    pred: *const c_void,
    rows: *mut u64,
    ok: *mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 12)
        .p(0, rd.cast_mut())
        .p(1, src)
        .p(2, unit.cast_mut().cast())
        .p(3, pred.cast_mut());
    let res = unsafe { f1a2_try(2, &mut r) };
    if res.is_ok() {
        unsafe {
            *rows = r.u64s[0];
            *ok = r.b[0];
        }
    }
    status_from_res(res, eb)
}

pub(crate) unsafe extern "C" fn sift_cpg_un_arm_path_eq(
    a: *const c_void,
    b: *const c_void,
) -> bool {
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 2)
        .i(2, 5)
        .p(0, a.cast_mut())
        .p(1, b.cast_mut());
    unsafe { call1_infallible(1, &mut r) };
    r.b[0]
}

pub(super) unsafe extern "C" fn un_cube_offer_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_un_cube_offer(arg, rd, src, u, &mut out, eb)
        });
    }
    out
}

pub(super) unsafe extern "C" fn un_cnt_offer_tramp(
    arg: *mut c_void,
    rd: *const c_void,
    src: *mut c_void,
    u: *const SiftSrcUnitC,
) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f1_un_cnt_offer(arg, rd, src, u, &mut out, eb)
        });
    }
    out
}

pub(crate) unsafe extern "C" fn sift_cpg_un_op(
    op: c_int,
    c: *mut CpgCall,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    if op >= 10 {
        unsafe { un_op_batch(op, c, eb) }
    } else {
        unsafe { un_op_open(op, c, eb) }
    }
}
