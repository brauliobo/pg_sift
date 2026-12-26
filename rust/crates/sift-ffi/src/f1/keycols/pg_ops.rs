//! Rust orchestration for Format 1 keycols PG stats, estimation, ANALYZE,
//! cube/rows/array sampling, and C API exports (moved out of `f1_pg_keycols.c`
//! and `f1_pg_wbuf.c`).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_gorder_meta::{sift_cgord_leaf_ok, sift_cgord_leaf_time};
use crate::f1::keycols::KeycolsRelInfoC;
use crate::f1::keycols::cube::{ArrCandResC, CubeCandC, RowsPairC};
use crate::f1::keycols::gorder_point::GORD_AUTO_ROWS;
use crate::f1::leaf::leaf_b1::{b1_op, b1_q};
use crate::r3_col_ffi::pg_prim::CpgCall;
use crate::r3_core_ffi::pg_rs_call;

const SIFT_COL_AUTO_PATHS_SAMPLE: i64 = 2000;
use sift_abi::pg::{
    DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, JSONBOID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};

pub(crate) unsafe fn sift_r3_kc_rel_info(
    index: *mut c_void,
    out: *mut KeycolsRelInfoC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(b1_op, 1, err, p[0] = index, p[1] = out.cast()).0
}

pub(crate) unsafe fn sift_r3_kc_leaf_name(index: *mut c_void, attno: i16) -> *const c_char {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.i[0] = i64::from(attno);
    // SAFETY: non-throwing relcache read.
    unsafe { b1_q(1, &mut c) as usize as *const c_char }
}

pub(crate) unsafe fn sift_r3_kc_heap_attno(index: *mut c_void, d: *const SiftColDef) -> i16 {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = d.cast_mut().cast();
    // SAFETY: non-throwing relcache read.
    unsafe { b1_q(2, &mut c) as i64 as i16 }
}

pub(crate) unsafe fn sift_r3_kc_attr_name(heap: *mut c_void, hatt: i16) -> *const c_char {
    // SAFETY: same TupleDesc attribute name lookup as `leaf_name`.
    unsafe { sift_r3_kc_leaf_name(heap, hatt) }
}

pub(crate) unsafe fn sift_r3_kc_attr_type(index: *mut c_void, attno: i16) -> u32 {
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.i[0] = i64::from(attno);
    // SAFETY: non-throwing relcache read.
    unsafe { b1_q(3, &mut c) as u32 }
}

pub(crate) unsafe fn sift_r3_kc_is_fk(
    heap: *mut c_void,
    hatt: i16,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(
        b1_op,
        2,
        err,
        p[0] = heap,
        i[0] = i64::from(hatt),
        b[0] = false
    );
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_kc_is_unique(
    heap: *mut c_void,
    hatt: i16,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = crate::f1_cpg_op!(
        b1_op,
        2,
        err,
        p[0] = heap,
        i[0] = i64::from(hatt),
        b[0] = true
    );
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

unsafe fn sampled_density(
    heap: *mut c_void,
    nblocks: u32,
    err: *mut SiftErrBuf,
) -> Result<f64, SiftStatus> {
    let (st, strat_c) = crate::f1_cpg_op!(b1_op, 4, err, i[0] = 1);
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let strat = strat_c.u[0] as usize as *mut c_void;
    let step = (nblocks / 32).max(1);
    let mut rows = 0.0f64;
    let mut pages = 0u32;
    let mut blkno = 0u32;
    let mut res = Ok(0.0f64);
    while blkno < nblocks && pages < 32 {
        let (st, c) = crate::f1_cpg_op!(
            b1_op,
            4,
            err,
            i[0] = 0,
            p[0] = heap,
            p[1] = strat,
            u[0] = u64::from(blkno)
        );
        if st != SiftStatus::Ok {
            res = Err(st);
            break;
        }
        rows += c.u[0] as f64;
        pages += 1;
        blkno = blkno.saturating_add(step);
    }
    let mut free_c = CpgCall::default();
    free_c.i[0] = 2;
    free_c.p[0] = strat;
    let mut eb2 = SiftErrBuf::zeroed();
    // SAFETY: frees BAS_BULKREAD strategy.
    let _ = unsafe { b1_op(4, &mut free_c, &mut eb2) };
    res.map(|_| {
        if pages > 0 {
            rows / f64::from(pages)
        } else {
            0.0
        }
    })
}

pub(crate) unsafe fn sift_r3_kc_heap_rows(
    heap: *mut c_void,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = crate::f1_cpg_try!(b1_op, 6, err, p[0] = heap, b[1] = false);
    let nblocks = c.u[0] as u32;
    let val = if c.b[0] {
        match unsafe { sampled_density(heap, nblocks, err) } {
            Ok(d) => f64::from(nblocks) * d,
            Err(st) => return st,
        }
    } else {
        c.d[0]
    };
    // SAFETY: valid out pointer.
    unsafe { *out = val };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_col_stats(
    heap: *mut c_void,
    hatt: i16,
    ndistinct: *mut f64,
    corr: *mut f64,
    width: *mut i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = crate::f1_cpg_try!(b1_op, 3, err, p[0] = heap, i[0] = i64::from(hatt));
    if c.u[0] == 0 {
        // SAFETY: valid out pointer.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    let mut nd = c.d[0];
    if nd < 0.0 {
        let mut hr = 0.0f64;
        // SAFETY: computes heap rows.
        let st = unsafe { sift_r3_kc_heap_rows(heap, &mut hr, err) };
        if st != SiftStatus::Ok {
            return st;
        }
        nd = -nd * hr;
    }
    let cv = if c.b[1] { f64::from_bits(c.u[1]) } else { 1.0 };
    // SAFETY: valid out pointers.
    unsafe {
        *ndistinct = nd;
        *width = c.i[1] as i32;
        *corr = cv;
        *ok_out = true;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_col_nullfrac(
    heap: *mut c_void,
    hatt: i16,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = crate::f1_cpg_op!(b1_op, 3, err, p[0] = heap, i[0] = i64::from(hatt));
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = if c.u[0] != 0 { c.d[1] } else { 0.0 } };
    }
    st
}

fn est_col_bytes_calc(heap_rows: f64, attbyval: bool, d: f64, width: i32) -> f64 {
    let w = f64::from(width);
    let var_part = if attbyval {
        0.0
    } else {
        w * d / heap_rows.max(1.0)
    };
    w.min(d.max(2.0).log2() / 8.0 + var_part)
}

unsafe fn kc_read_rel_info(
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> Result<KeycolsRelInfoC, SiftStatus> {
    let mut info = KeycolsRelInfoC {
        schema: ptr::null(),
        pagg: ptr::null(),
        key_cut: false,
        ncut: 0,
        cut: [0; 8],
        indnatts: 0,
        indnkeyatts: 0,
    };
    let st = unsafe { sift_r3_kc_rel_info(index, &mut info, err) };
    if st == SiftStatus::Ok {
        Ok(info)
    } else {
        Err(st)
    }
}

unsafe fn kc_col_stats_or_none(
    heap: *mut c_void,
    hatt: i16,
    err: *mut SiftErrBuf,
) -> Result<(f64, f64, i32, bool), SiftStatus> {
    let (mut d, mut corr, mut width, mut ok) = (0.0, 0.0, 0, false);
    if hatt != 0 {
        let st = unsafe {
            sift_r3_kc_col_stats(heap, hatt, &mut d, &mut corr, &mut width, &mut ok, err)
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    Ok((d, corr, width, ok))
}

pub(crate) unsafe fn sift_r3_kc_est_index_bytes(
    heap: *mut c_void,
    index: *mut c_void,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let info = match unsafe { kc_read_rel_info(index, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut bytes = 0.0f64;
    for i in 0..info.indnatts {
        let (_, mut q) = crate::f1_cpg_q!(b1_q, 5, p[0] = index, i[0] = i64::from(i));
        let hatt = q.i[0] as i16;
        let attlen = q.i[1] as i16;
        let attbyval = q.b[0];
        let (d, _corr, width, ok) = match unsafe { kc_col_stats_or_none(heap, hatt, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !ok {
            bytes += if attlen > 0 { f64::from(attlen) } else { 32.0 };
        } else {
            let mut hr = 0.0;
            // SAFETY: compute heap rows.
            let st = unsafe { sift_r3_kc_heap_rows(heap, &mut hr, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            bytes += est_col_bytes_calc(hr, attbyval, d, width);
        }
    }
    // SAFETY: valid out pointer.
    unsafe { *out = bytes };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_analyze_if_unknown(
    heap: *mut c_void,
    index: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (_, mut q) = crate::f1_cpg_q!(b1_q, 5, p[0] = index, i[0] = 0);
    let hatt0 = q.i[0] as i16;
    let indnatts = q.i[2] as c_int;
    let (st, mut c) = crate::f1_cpg_op!(
        b1_op,
        7,
        err,
        i[0] = 0,
        i[1] = i64::from(hatt0),
        p[0] = heap,
        p[1] = index
    );
    if st != SiftStatus::Ok || c.u[0] == 0 {
        return st;
    }
    let mut hr = 0.0f64;
    // SAFETY: compute heap rows.
    let st = unsafe { sift_r3_kc_heap_rows(heap, &mut hr, err) };
    if st != SiftStatus::Ok || hr < GORD_AUTO_ROWS {
        return st;
    }
    // SAFETY: `p[2]` and `p[3]` are valid PG quoted identifiers.
    let ns = unsafe { CStr::from_ptr(c.p[2].cast()) }.to_string_lossy();
    let rel = unsafe { CStr::from_ptr(c.p[3].cast()) }.to_string_lossy();
    let mut cmd = format!("ANALYZE {ns}.{rel} (");
    let mut sep = "";
    for i in 0..indnatts {
        let (_, mut qi) = crate::f1_cpg_q!(b1_q, 5, p[0] = index, i[0] = i64::from(i));
        let att = qi.i[0] as i16;
        if att == 0 {
            continue;
        }
        let ac = crate::f1_cpg_try!(b1_op, 7, err, i[0] = 1, i[1] = i64::from(att), p[0] = heap);
        let aname = unsafe { CStr::from_ptr(ac.u[0] as usize as *const c_char) }.to_string_lossy();
        cmd.push_str(sep);
        cmd.push_str(&aname);
        sep = ", ";
    }
    cmd.push(')');
    let Ok(cs) = CString::new(cmd) else {
        return SiftStatus::Ok;
    };
    crate::f1_cpg_op!(
        b1_op,
        7,
        err,
        i[0] = 2,
        p[0] = cs.as_ptr().cast_mut().cast()
    )
    .0
}

pub(crate) unsafe fn sift_r3_kc_set_option(
    index: *mut c_void,
    name: *const c_char,
    value: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b1_op,
        8,
        err,
        p[0] = index,
        p[1] = name.cast_mut().cast(),
        p[2] = value.cast_mut().cast()
    )
    .0
}

pub(crate) unsafe fn sift_r3_kc_opt_str(
    index: *mut c_void,
    which: c_int,
    out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b1_op, 9, err, p[0] = index, i[0] = i64::from(which));
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as usize as *const c_char };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_kc_opt_flags(
    index: *mut c_void,
    key_order_auto: *mut bool,
    key_cut_auto: *mut bool,
    dict_lookup_auto: *mut bool,
    row_key_on: *mut bool,
    arrlen_mode: *mut c_int,
    has_scope: *mut bool,
) {
    let (sc, mut c) = crate::f1_cpg_q!(b1_q, 4, p[0] = index);
    // SAFETY: valid out pointers.
    unsafe {
        *key_order_auto = c.b[0];
        *key_cut_auto = c.b[1];
        *dict_lookup_auto = c.b[2];
        *row_key_on = c.b[3];
        *arrlen_mode = c.i[0] as c_int;
        *has_scope = sc != 0;
    }
}

#[inline]
pub(crate) fn sift_r3_kc_is_time_oid(ty: u32) -> bool {
    ty == DATEOID || ty == TIMESTAMPOID || ty == TIMESTAMPTZOID
}

pub(crate) unsafe fn sift_r3_kc_try_lock_heap(
    index: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b1_op, 10, err, p[0] = index);
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn sift_r3_kc_open_heap(
    index: *mut c_void,
    push_snap: bool,
    heap_out: *mut *mut c_void,
    pushed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b1_op, 11, err, i[0] = 0, p[0] = index, b[0] = push_snap);
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointers.
        unsafe {
            *heap_out = c.p[0];
            *pushed_out = c.b[0];
        }
    }
    st
}

pub(crate) unsafe fn sift_r3_kc_close_heap(
    heap: *mut c_void,
    pop_snap: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(b1_op, 11, err, i[0] = 1, p[0] = heap, b[0] = pop_snap).0
}

pub(crate) unsafe fn sift_r3_kc_redecide_notice(
    index: *mut c_void,
    what: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(b1_op, 13, err, p[0] = index, p[1] = what.cast_mut().cast()).0
}

pub(crate) unsafe fn sift_r3_kc_ktab_spec(
    schema: *const SiftColSchema,
    spec: *mut crate::f1::pagg::types::SiftCPaggSpecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::f1_cpg_op!(
        b1_op,
        14,
        err,
        p[0] = schema.cast_mut().cast(),
        p[1] = spec.cast()
    )
    .0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_r3_kc_auto_paths_jsonb(
    heap: *mut c_void,
    index: *mut c_void,
    sample: *const c_void,
    buf: *mut c_char,
    cap: usize,
    len_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (_, q0) = crate::f1_cpg_q!(b1_q, 5, p[0] = index, i[0] = 0);
    let indnkeyatts = q0.i[3] as c_int;
    let mut spec = Vec::<u8>::new();
    let (mut ncols, mut ngroups) = (0 as c_int, 0 as c_int);
    for i in 0..indnkeyatts {
        let mut q = CpgCall::default();
        q.p[0] = index;
        q.i[0] = i64::from(i);
        // SAFETY: non-throwing relcache read.
        let typid = unsafe { b1_q(5, &mut q) } as u32;
        let hatt = q.i[0] as i16;
        if typid != JSONBOID || hatt == 0 {
            continue;
        }
        let c = crate::f1_cpg_try!(
            b1_op,
            15,
            err,
            p[0] = heap,
            p[1] = q.p[0],
            p[2] = (&raw mut ncols).cast(),
            p[3] = (&raw mut ngroups).cast(),
            p[4] = sample.cast_mut(),
            i[0] = i64::from(hatt),
            i[1] = SIFT_COL_AUTO_PATHS_SAMPLE
        );
        let one_p = c.u[0] as usize as *const c_char;
        if !one_p.is_null() {
            // SAFETY: valid C string returned by `sift_col_suggest_spec`.
            let one = unsafe { CStr::from_ptr(one_p) }.to_bytes();
            let sep_len = if spec.is_empty() { 0 } else { 2 };
            if spec.len() + sep_len + one.len() <= cap {
                if sep_len > 0 {
                    spec.extend_from_slice(b", ");
                }
                spec.extend_from_slice(one);
            }
        }
    }
    let n = spec.len().min(cap);
    // SAFETY: writes `n <= cap` bytes to caller buffer.
    unsafe {
        *len_out = n;
        if n > 0 {
            ptr::copy_nonoverlapping(spec.as_ptr(), buf.cast::<u8>(), n);
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_unique_corr(
    heap: *mut c_void,
    hatt: i16,
    follows_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b1_op, 3, err, p[0] = heap, i[0] = i64::from(hatt));
    if st == SiftStatus::Ok {
        let follows = if c.u[0] != 0 && c.b[1] {
            f64::from_bits(c.u[1]) >= 0.9
        } else {
            true
        };
        // SAFETY: valid out pointer.
        unsafe { *follows_out = follows };
    }
    st
}

pub(crate) unsafe fn sift_r3_kc_heap_nblocks(
    heap: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = crate::f1_cpg_op!(b1_op, 6, err, p[0] = heap, b[1] = false);
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn sift_r3_kc_arrlen_has_array(
    index: *mut c_void,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (_, q0) = crate::f1_cpg_q!(b1_q, 5, p[0] = index, i[0] = 0);
    let indnkeyatts = q0.i[3] as c_int;
    let mut has = false;
    for i in 0..indnkeyatts {
        let mut q = CpgCall::default();
        q.p[0] = index;
        q.i[0] = i64::from(i);
        // SAFETY: non-throwing relcache read.
        let ty = unsafe { b1_q(5, &mut q) } as u32;
        let c = crate::f1_cpg_try!(b1_op, 18, err, u[0] = u64::from(ty), p[0] = q.p[0]);
        if c.b[1] {
            has = true;
            break;
        }
    }
    // SAFETY: valid out pointer.
    unsafe { *has_out = has };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_group_btree(
    heap: *mut c_void,
    index: *mut c_void,
    hatt: i16,
    oid_out: *mut u32,
    name_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let info = match unsafe { kc_read_rel_info(index, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut orders = Vec::<i16>::new();
    // SAFETY: valid schema from `rel_info`.
    let sr = unsafe { &*info.schema };
    for c_idx in 0..(sr.ncols.max(0) as usize) {
        // SAFETY: valid col entry.
        let d = unsafe { &*sr.cols.add(c_idx) };
        let att = unsafe { sift_r3_kc_heap_attno(index, d) };
        if d.parent < 0
            && att != 0
            && unsafe { sift_cgord_leaf_ok(info.schema, d) && sift_cgord_leaf_time(d) }
        {
            orders.push(att);
        }
    }
    let mut oids = [0u32; 256];
    let lc = crate::f1_cpg_try!(
        b1_op,
        16,
        err,
        i[0] = 0,
        i[1] = oids.len() as i64,
        p[0] = heap,
        p[1] = oids.as_mut_ptr().cast()
    );
    let n = lc.u[0] as usize;
    let mut found = 0u32;
    let mut fname: *const c_char = ptr::null();
    for &oid in &oids[..n] {
        let ic = crate::f1_cpg_try!(b1_op, 16, err, i[0] = 1, u[0] = u64::from(oid));
        if ic.u[0] != 0 {
            let k0 = ic.i[1] as i16;
            let k1 = ic.i[2] as i16;
            if (k0 == hatt && orders.contains(&k1)) || (k1 == hatt && orders.contains(&k0)) {
                found = oid;
                fname = ic.p[0].cast();
                break;
            }
        }
    }
    // SAFETY: valid out pointers.
    unsafe {
        *oid_out = found;
        *name_out = fname;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_text_loc_cmp(
    index: *mut c_void,
    attno: i16,
    is_loc_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, mut c) = crate::f1_cpg_op!(b1_op, 17, err, p[0] = index, i[0] = i64::from(attno));
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *is_loc_out = c.u[0] != 0 };
    }
    st
}

unsafe fn int_range_bits(
    heap: *mut c_void,
    hatt: i16,
    err: *mut SiftErrBuf,
) -> Result<(i16, f64), SiftStatus> {
    let (st, c) = crate::f1_cpg_op!(b1_op, 3, err, p[0] = heap, i[0] = i64::from(hatt));
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let attlen = c.i[4] as i16;
    let mut bits = f64::from(attlen) * 8.0;
    if c.u[0] != 0 && c.b[2] {
        bits = bits.min((c.i[3] as f64 - c.i[2] as f64 + 2.0).log2());
    }
    Ok((attlen, bits))
}

pub(crate) unsafe fn sift_r3_kc_int_range_bits(
    heap: *mut c_void,
    hatt: i16,
    attlen_out: *mut i16,
    bits_out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { int_range_bits(heap, hatt, err) } {
        Ok((len, bits)) => {
            // SAFETY: valid out pointers.
            unsafe {
                *attlen_out = len;
                *bits_out = bits;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn sift_r3_kc_point_base_bytes(
    heap: *mut c_void,
    index: *mut c_void,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let info = match unsafe { kc_read_rel_info(index, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: valid schema.
    let sr = unsafe { &*info.schema };
    let mut bytes = 0.4f64;
    for i in 0..info.indnatts {
        let (typid, q) = crate::f1_cpg_q!(b1_q, 5, p[0] = index, i[0] = i64::from(i));
        let typid = typid as u32;
        let hatt = q.i[0] as i16;
        let attlen = q.i[1] as i16;
        let attbyval = q.b[0];
        let mut paths = 0i32;
        if typid == JSONBOID {
            for c_idx in 0..(sr.ncols.max(0) as usize) {
                // SAFETY: valid col entry.
                let col = unsafe { &*sr.cols.add(c_idx) };
                if col.attno == (i + 1) as i16 && col.kind == 2 {
                    paths += 1;
                }
            }
        }
        if paths > 0 {
            bytes += f64::from(paths);
            continue;
        }
        let (d, corr, width, ok) = match unsafe { kc_col_stats_or_none(heap, hatt, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !ok {
            bytes += if attlen > 0 { f64::from(attlen) } else { 16.0 };
        } else if attbyval && attlen > 0 && typid != FLOAT4OID && typid != FLOAT8OID {
            if corr >= 0.9 {
                bytes += 1.5;
            } else {
                let (_, bits) = match unsafe { int_range_bits(heap, hatt, err) } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                bytes += (bits / 8.0).min(f64::from(attlen));
            }
        } else {
            let mut hr = 0.0;
            // SAFETY: fetch heap rows.
            let st = unsafe { sift_r3_kc_heap_rows(heap, &mut hr, err) };
            if st != SiftStatus::Ok {
                return st;
            }
            bytes += est_col_bytes_calc(hr, attbyval, d, width).max(1.0);
        }
    }
    // SAFETY: valid out pointer.
    unsafe { *out = bytes };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_r3_kc_heap_tuples_est(
    heap: *mut c_void,
    out: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = crate::f1_cpg_op!(b1_op, 6, err, p[0] = heap, b[1] = true);
    if st == SiftStatus::Ok {
        // SAFETY: valid out pointer.
        unsafe { *out = c.d[0] };
    }
    st
}

pub(crate) use super::pg_sample::*;
