//! `SIFT_HOST_TRY`-guarded Format 1 calendar keys/tests, predicate compiler
//! (`sift_f1_pred_of`), `sift_f1_zone_tests`, linear/sum accumulators, and
//! count-only checks (`src/host_pg/f1_leaf_a2.c` op 2/3).

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg_exec_f2_ffi::CSiftBatchSel;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::f1::abi::pg_req::{SiftF1APgReq, f1a2_try, pg_rs_call};
use crate::f1::abi::src::SiftVecC;
use crate::f1::abi::ws::SIFT_AGG_MAX_COLS;
use crate::f1::amscan::pg_ops::{call1_infallible, status_from_res};
use crate::f1::core::store_card::{SiftSrcLayoutC, SiftSrcLeafC};
use crate::f1::engine::preagg_orch::{PredHostCbs, SiftF1PredC, SiftSrcHistC};
use crate::f1::engine::{
    SAGG_SRC_ATTR, SCL_SCALAR, SCV_I32, SCV_I64, SF1V_ALL, SF1V_NONE, SF1V_SOME, SVD_PG_EXPR,
    SVEC_I64, sift_agg_key_bin_ptr, sift_rs_eng_grain_in,
};
use crate::f1::pagg::types::sift_cpagg_cal_cell;
use crate::f1::root::a3_ops::{mcxt_switch, palloc_cur};
use crate::f1::root::scan_sample_exports::sift_rs_eng_cal_bin_cells;
use crate::f1::store_ops::sift_f1_att_leaf;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID, TIMESTAMPTZOID, USECS_PER_DAY,
};

/// C-ABI mirror of `SiftSrcFoldArgs` (`src/col/source_fold.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct SiftSrcFoldArgsC {
    pub spec: *const c_void,
    pub group: *mut c_void,
    pub stats: *mut c_void,
    pub star: *mut c_void,
    pub rows: *mut c_void,
    pub gate: *const c_void,
    pub emit: Option<
        unsafe extern "C" fn(*mut c_void, *const c_void, *const *mut c_void, *const *mut c_void),
    >,
    pub emit_arg: *mut c_void,
    pub host: *mut c_void,
    pub is_table: bool,
    pub quals: *mut c_void,
    pub estate: *mut c_void,
}

#[repr(C)]
struct SiftVxOutC {
    vec: SiftVecC,
    data: *mut c_void,
    valid: [u64; SIFT_VEC_WORDS],
    nan: [u64; SIFT_VEC_WORDS],
}

#[repr(C)]
pub(super) struct SiftAggPgItemC {
    pub expr: *const c_void,
    pub restype: u32,
    pub nin: c_int,
    pub col: [CSiftAggCol; SIFT_AGG_MAX_COLS],
}

#[repr(C)]
pub struct SiftF1CalKeyC {
    pub x: *mut c_void,
    bin: [u8; 64],
    pub typid: u32,
    pub cells: c_int,
    in_buf: *mut i64,
    valid: [u64; SIFT_VEC_WORDS],
    out: SiftVxOutC,
}

#[repr(C)]
pub(super) struct SiftF1CalTestC {
    pub x: *mut c_void,
    pub typid: u32,
    pub cells: c_int,
}

#[repr(C)]
pub struct SiftF1ZoneTestsC {
    pub n: c_int,
    pub pred: *mut SiftF1PredC,
}

#[inline]
pub(crate) fn leaf_plain(l: *const SiftSrcLeafC) -> bool {
    if l.is_null() {
        return false;
    }
    let lr = unsafe { &*l };
    lr.kind == SCL_SCALAR
        && lr.parent < 0
        && lr.path.is_null()
        && !lr.wide
        && !lr.lossy
        && !lr.scope
}

#[inline]
pub(crate) fn leaf_int(l: *const SiftSrcLeafC) -> bool {
    if !leaf_plain(l) {
        return false;
    }
    let lr = unsafe { &*l };
    (lr.vtype == SCV_I32 || lr.vtype == SCV_I64)
        && matches!(
            lr.typid,
            BOOLOID | INT2OID | INT4OID | INT8OID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
        )
}

#[inline]
fn cal_group_value(typid: u32, h: &SiftSrcHistC, r: u32) -> i64 {
    let k = unsafe { *h.key.add(r as usize) };
    if h.grain == 0 || typid == DATEOID {
        k
    } else {
        k.wrapping_mul(USECS_PER_DAY)
    }
}

#[inline]
fn cal_null_group(h: &SiftSrcHistC, r: u32) -> bool {
    h.has_null && r == h.ngroups - 1
}

unsafe fn cal_key_open_impl(
    cx: *mut HostMemCtx,
    spec_p: *const CSiftAggSpec,
    lay: *const SiftSrcLayoutC,
    leaf_out: *mut c_int,
) -> Result<*mut SiftF1CalKeyC, SiftError> {
    let spec = unsafe { &*spec_p };
    let key = unsafe { &*spec.key };
    let bin = sift_agg_key_bin_ptr(spec, 0);
    let d_idx = key.derive;
    let d = if d_idx > 0 {
        ptr::from_ref(&spec.derive[(d_idx - 1) as usize])
    } else {
        ptr::null()
    };
    if key.src != SAGG_SRC_ATTR || key.jleaf > 0 {
        return Ok(ptr::null_mut());
    }
    let mut cells = 0;
    let mut x: *mut c_void = ptr::null_mut();
    let l: *const SiftSrcLeafC = if !bin.is_null() {
        let br = unsafe { &*bin.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggBin>() };
        cells = sift_rs_eng_cal_bin_cells(br.status as c_int, br.stride_us, br.origin);
        if d.is_null() {
            unsafe { sift_f1_att_leaf(lay, key.attno) }
        } else {
            ptr::null()
        }
    } else {
        if d.is_null() || unsafe { (*d).kind } != SVD_PG_EXPR {
            return Ok(ptr::null_mut());
        }
        let mut it: SiftAggPgItemC = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut ri = SiftF1APgReq::sub(1)
            .i(1, 1)
            .i(2, 0)
            .p(0, spec_p.cast_mut().cast())
            .p(1, d.cast_mut().cast())
            .p(2, ptr::from_mut(&mut it).cast());
        unsafe { f1a2_try(3, &mut ri)? };
        let lp = if it.nin == 1 && it.col[0].src == SAGG_SRC_ATTR {
            unsafe { sift_f1_att_leaf(lay, it.col[0].attno) }
        } else {
            ptr::null()
        };
        if lp.is_null() {
            return Ok(ptr::null_mut());
        }
        let mut rg = SiftF1APgReq::sub(1)
            .i(1, 1)
            .i(2, 1)
            .p(0, it.expr.cast_mut());
        unsafe { f1a2_try(3, &mut rg)? };
        cells = rg.i32s[3];
        if cells == 0 {
            return Ok(ptr::null_mut());
        }
        let mut rx = SiftF1APgReq::sub(1)
            .i(1, 1)
            .i(2, 2)
            .p(0, cx.cast())
            .p(1, spec_p.cast_mut().cast())
            .p(2, d.cast_mut().cast())
            .p(3, ptr::from_mut(&mut it).cast())
            .u(0, it.col[0].typid)
            .i(3, it.col[0].scale);
        unsafe { f1a2_try(3, &mut rx)? };
        x = rx.p[4];
        lp
    };
    if !leaf_int(l) || cells == 0 {
        return Ok(ptr::null_mut());
    }
    let old = unsafe { mcxt_switch(cx) };
    let k_res = (|| -> Result<*mut SiftF1CalKeyC, SiftError> {
        let k = unsafe { palloc_cur(size_of::<SiftF1CalKeyC>(), true)? }.cast::<SiftF1CalKeyC>();
        let in_buf =
            unsafe { palloc_cur(SIFT_VEC_LEN * size_of::<i64>() + 64, true)? }.cast::<i64>();
        unsafe {
            (*k).x = x;
            if !bin.is_null() {
                let mut rdb = SiftF1APgReq::sub(1)
                    .i(1, 1)
                    .i(2, 7)
                    .p(0, bin.cast_mut().cast())
                    .p(1, (*k).bin.as_mut_ptr().cast())
                    .b(0, true);
                f1a2_try(3, &mut rdb)?;
            }
            (*k).typid = (*l).typid;
            (*k).cells = cells;
            (*k).in_buf = in_buf;
            let mut rvo = SiftF1APgReq::sub(1)
                .i(1, 1)
                .i(2, 7)
                .p(0, ptr::addr_of_mut!((*k).out).cast())
                .p(1, cx.cast());
            f1a2_try(3, &mut rvo)?;
            *leaf_out = (*l).id;
        }
        Ok(k)
    })();
    unsafe { mcxt_switch(old) };
    k_res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f1_cal_key_open(
    cx: *mut HostMemCtx,
    spec: *const CSiftAggSpec,
    lay: *const SiftSrcLayoutC,
    leaf: *mut c_int,
) -> *mut SiftF1CalKeyC {
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                out = cal_key_open_impl(cx, spec, lay, leaf)?;
                Ok(())
            })
        });
    }
    out
}

pub(crate) unsafe fn sift_cpg_f1_cal_key_fits(ck: *const c_void, h: *const SiftSrcHistC) -> bool {
    let k = unsafe { &*ck.cast::<SiftF1CalKeyC>() };
    let hr = unsafe { &*h };
    hr.grain == 0 || unsafe { sift_rs_eng_grain_in(k.cells, hr.grain) }
}

pub(crate) unsafe fn sift_cpg_f1_cal_key_put(
    ck: *mut c_void,
    h: *const SiftSrcHistC,
    r: u32,
    row: c_int,
) {
    let k = unsafe { &mut *ck.cast::<SiftF1CalKeyC>() };
    let hr = unsafe { &*h };
    if cal_null_group(hr, r) {
        return;
    }
    let idx = row as usize;
    k.valid[idx >> 6] |= 1u64 << (idx & 63);
    unsafe { *k.in_buf.add(idx) = cal_group_value(k.typid, hr, r) };
}

pub(crate) unsafe fn sift_cpg_f1_cal_key_vec(
    ck: *mut c_void,
    n: c_int,
    out: *mut *mut SiftVecC,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_res(
        (|| -> Result<(), SiftError> {
            let k = unsafe { &mut *ck.cast::<SiftF1CalKeyC>() };
            let mut bs: CSiftBatchSel = unsafe { MaybeUninit::zeroed().assume_init() };
            bs.n_raw = n as u16;
            bs.n_active = n as u16;
            bs.all_active = true;
            for i in 0..n as usize {
                bs.mask[i >> 6] |= 1u64 << (i & 63);
            }
            let in_v = SiftVecC {
                data: k.in_buf.cast(),
                valid: k.valid.as_mut_ptr(),
                sel: ptr::null_mut(),
                len: n as u16,
                all_valid: false,
                dense: true,
                r#type: SVEC_I64 as c_int,
                scale: 0,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: false,
            };
            let inp: [*const SiftVecC; 1] = [&in_v];
            if !k.x.is_null() {
                let mut rd = SiftF1APgReq::sub(1)
                    .i(1, 1)
                    .i(2, 6)
                    .p(0, k.x)
                    .p(1, inp.as_ptr().cast_mut().cast())
                    .p(2, ptr::from_ref(&bs).cast_mut().cast())
                    .p(3, ptr::addr_of_mut!(k.out).cast())
                    .b(0, true);
                unsafe { f1a2_try(3, &mut rd)? };
            } else {
                let mut rdb = SiftF1APgReq::sub(1)
                    .i(1, 1)
                    .i(2, 7)
                    .p(0, k.bin.as_mut_ptr().cast())
                    .p(1, ptr::from_ref(&bs).cast_mut().cast())
                    .p(2, ptr::from_ref(&in_v).cast_mut().cast())
                    .p(3, k.out.data)
                    .b(1, true);
                unsafe { f1a2_try(3, &mut rdb)? };
                k.out.valid = k.valid;
                k.out.vec = SiftVecC {
                    data: k.out.data,
                    valid: k.out.valid.as_mut_ptr(),
                    sel: ptr::null_mut(),
                    len: bs.n_raw,
                    all_valid: false,
                    dense: true,
                    r#type: SVEC_I64 as c_int,
                    scale: 0,
                    dict: ptr::null(),
                    nan: ptr::null(),
                    typid: 0,
                    typlen: 0,
                    typbyval: false,
                };
            }
            k.valid = [0; SIFT_VEC_WORDS];
            unsafe { *out = ptr::addr_of_mut!(k.out.vec) };
            Ok(())
        })(),
        eb,
    )
}

unsafe fn cal_test_at(t: &SiftF1CalTestC, v: i64, isnull: bool) -> Result<bool, SiftError> {
    let mut bs: CSiftBatchSel = unsafe { MaybeUninit::zeroed().assume_init() };
    bs.mask[0] = 1;
    bs.n_raw = 1;
    bs.n_active = 1;
    bs.all_active = true;
    let mut valid = u64::from(!isnull);
    let in_v = SiftVecC {
        data: ptr::from_ref(&v).cast_mut().cast(),
        valid: &mut valid,
        sel: ptr::null_mut(),
        len: 1,
        all_valid: false,
        dense: true,
        r#type: SVEC_I64 as c_int,
        scale: 0,
        dict: ptr::null(),
        nan: ptr::null(),
        typid: 0,
        typlen: 0,
        typbyval: false,
    };
    let inp: [*const SiftVecC; 1] = [&in_v];
    let mut re = SiftF1APgReq::sub(1)
        .i(1, 1)
        .i(2, 6)
        .p(0, t.x)
        .p(1, inp.as_ptr().cast_mut().cast())
        .p(2, ptr::from_ref(&bs).cast_mut().cast())
        .b(0, false);
    unsafe { f1a2_try(3, &mut re)? };
    let mut rb = SiftF1APgReq::sub(1).i(1, 1).i(2, 8).p(0, t.x);
    unsafe { f1a2_try(3, &mut rb)? };
    Ok(rb.b[0])
}

unsafe extern "C" fn ph_cal_passes(cal: *mut c_void, h: *const SiftSrcHistC, r: u32) -> bool {
    let mut out = false;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let hr = &*h;
                if !(hr.grain == 0 || cal_null_group(hr, r)) {
                    return Err(SiftError::Invariant {
                        msg: "a calendar test is made on a cell by its verdict, not as a group of values".into(),
                    });
                }
                let isnull = cal_null_group(hr, r);
                let v = if isnull { 0 } else { *hr.key.add(r as usize) };
                out = cal_test_at(&*cal.cast::<SiftF1CalTestC>(), v, isnull)?;
                Ok(())
            })
        });
    }
    out
}

unsafe extern "C" fn ph_cal_cell(cal: *mut c_void, h: *const SiftSrcHistC, r: u32) -> c_int {
    let mut out = SF1V_SOME;
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let t = &*cal.cast::<SiftF1CalTestC>();
                let hr = &*h;
                if !sift_rs_eng_grain_in(t.cells, hr.grain) {
                    out = SF1V_SOME;
                } else if cal_test_at(t, cal_group_value(t.typid, hr, r), false)? {
                    out = SF1V_ALL;
                } else {
                    out = SF1V_NONE;
                }
                Ok(())
            })
        });
    }
    out
}

unsafe extern "C" fn ph_cal_next(grain: c_int, day: i64) -> i64 {
    sift_cpagg_cal_cell(grain, day)
}

unsafe extern "C" fn ph_text_bytes(tp: *const c_void, p: *mut *const u8, len: *mut u32) {
    let mut r = SiftF1APgReq::sub(2).i(1, 1).u64v(0, tp as usize as u64);
    unsafe { call1_infallible(1, &mut r) };
    unsafe {
        *p = r.p[1].cast();
        *len = r.u32s[0];
    }
}

unsafe extern "C" fn ph_varstr_cmp(
    a: *const u8,
    al: c_int,
    b: *const u8,
    bl: c_int,
    coll: u32,
) -> c_int {
    let mut r = SiftF1APgReq::sub(0)
        .i(1, 6)
        .p(0, a.cast_mut().cast())
        .p(1, b.cast_mut().cast())
        .i(2, al)
        .i(3, bl)
        .u(0, coll);
    let _ = unsafe { f1a2_try(2, &mut r) };
    r.i32s[2]
}

static PRED_CBS: PredHostCbs = PredHostCbs {
    cal_passes: ph_cal_passes,
    cal_cell: ph_cal_cell,
    cal_next_cell: ph_cal_next,
    text_bytes: ph_text_bytes,
    varstr_cmp: ph_varstr_cmp,
};

pub(crate) unsafe fn sift_f1_pred_cbs_ptr() -> *const PredHostCbs {
    &PRED_CBS
}
