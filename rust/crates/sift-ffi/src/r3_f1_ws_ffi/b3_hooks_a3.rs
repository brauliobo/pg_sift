#![allow(unused_imports, dead_code)]
//! Rust PG leaf wrappers replacing `r3_a_*` from `f1_pg_store_ops.c`
//! (part 2: member/elem, reader ops, par, zone, shape_qual, store_ops execution).
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColDef;
use crate::flip2_f1::ctest::SiftColPredC;
use crate::flip2_f1::misc_state::SiftKeyRangeC;
use crate::flip2_f1::src_zone::{SiftColPruneC, SiftSrcPruneC};
use crate::flip2_f1::store_card::{SiftSrcLayoutC, SiftSrcLeafC, SiftSrcStatsC};
use crate::r3_col_ffi::pg_prim::{CpgCall, sift_cpg_mcxt_current, sift_cpg_palloc};
use crate::r3_f1_bm_ffi::leaf_b1::b1_q;
use crate::r3_f1_ws_ffi::abi::{
    SiftAggBatchC, SiftAggGranCountsC, SiftAggJsonValueC, SiftColWTestC, SiftF1RangeC, SiftF1RelC,
    SiftF1ScanC, SiftF1TypeTestC, SiftSrcBoundC, SiftSrcUnitC, SiftSrcVecC, SiftSrcZoneC,
    SiftStarPushC,
};
use crate::r3_f1_ws_ffi::abi_src::SiftF1SrcC;
use crate::r3_f1_ws_ffi::b3_hooks_a::{
    r3_a_colw_alts_try, r3_a_index_meta_copy_try, r3_a_list_append_ptr_try, r3_a_shape_test_try,
};
use crate::r3_f1_ws_ffi::leaf_b3::{b3_op, b3_q};

use super::b3_hooks_a2::*;

pub(super) unsafe fn lane_entry_rs(
    p: &SiftColPredC,
    out: &mut SiftSrcPruneC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let v = if p.nvals > 0 {
        unsafe { (*p.vals).v as i64 }
    } else {
        0
    };
    *out = SiftSrcPruneC {
        leaf: p.col,
        lo: i64::MIN,
        hi: i64::MAX,
        any: false,
        nkids: 0,
        kids: ptr::null(),
        nvals: 0,
        vals: ptr::null(),
        nulltest: 0,
        strs: ptr::null_mut(),
    };
    match p.op as u32 {
        SIFT_COLOP_LE => {
            out.hi = v;
            Ok(true)
        }
        SIFT_COLOP_GE => {
            out.lo = v;
            Ok(true)
        }
        SIFT_COLOP_LT => match v.checked_sub(1) {
            Some(hi) => {
                out.hi = hi;
                Ok(true)
            }
            None => Ok(false),
        },
        SIFT_COLOP_GT => match v.checked_add(1) {
            Some(lo) => {
                out.lo = lo;
                Ok(true)
            }
            None => Ok(false),
        },
        SIFT_COLOP_EQ => {
            out.lo = v;
            out.hi = v;
            Ok(true)
        }
        SIFT_COLOP_IN => {
            let n = p.nvals.max(0) as usize;
            if n == 0 {
                return Ok(false);
            }
            let mut raw = ptr::null_mut();
            let st = unsafe {
                sift_cpg_palloc(ptr::null_mut(), n * size_of::<i64>(), false, &mut raw, err)
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            let set = raw.cast::<i64>();
            let sl = unsafe { core::slice::from_raw_parts_mut(set, n) };
            for (i, dst) in sl.iter_mut().enumerate() {
                *dst = unsafe { (*p.vals.add(i)).v as i64 };
            }
            sl.sort_unstable();
            out.lo = sl[0];
            out.hi = sl[n - 1];
            out.nvals = p.nvals;
            out.vals = set;
            Ok(true)
        }
        _ => Ok(false),
    }
}

pub(super) unsafe fn shape_ways_rs(
    index: *mut c_void,
    lay: *const SiftSrcLayoutC,
    q: *const c_void,
    ways: &mut Vec<SiftSrcPruneC>,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut oq = CpgCall::default();
    oq.i[0] = 24;
    oq.p[0] = q.cast_mut();
    if unsafe { b3_q(18, &mut oq) != 0 } {
        let mut aq = CpgCall::default();
        aq.i[0] = 25;
        aq.p[0] = q.cast_mut();
        let args = unsafe { b3_q(18, &mut aq) as usize as *const c_void };
        let len = unsafe { r3_a_list_length(args) };
        for i in 0..len {
            let arm = unsafe { r3_a_list_nth(args, i) };
            if !unsafe { shape_ways_rs(index, lay, arm, ways, err)? } {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let mut vc = CpgCall::default();
    vc.i[0] = 0;
    vc.p[0] = q.cast_mut();
    let st = unsafe { b3_op(58, &mut vc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let v_ptr = vc.u[0] as usize;
    let opno = vc.u[1] as u32;
    let vals = vc.p[1].cast::<usize>();
    let nvals = vc.i[1] as c_int;
    let varattno = vc.i[2] as i16;
    let vartype = vc.u[2] as u32;
    if v_ptr == 0 || nvals <= 0 {
        return Ok(false);
    }
    let mut nq = CpgCall::default();
    nq.p[0] = index;
    nq.i[0] = 0;
    unsafe { b1_q(5, &mut nq) };
    let indnatts = nq.i[2] as c_int;
    let mut col = -1 as c_int;
    for i in 0..indnatts {
        let mut kq = CpgCall::default();
        kq.p[0] = index;
        kq.i[0] = i64::from(i);
        unsafe { b1_q(5, &mut kq) };
        let key_att = kq.i[0] as i16;
        if key_att == varattno {
            col = i;
            break;
        }
    }
    if col < 0 {
        return Ok(false);
    }
    let mut lc = CpgCall::default();
    lc.i[0] = 1;
    lc.p[0] = lay.cast_mut().cast();
    lc.i[1] = i64::from(col + 1);
    let st = unsafe { b3_op(58, &mut lc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let l = lc.u[0] as usize as *const SiftSrcLeafC;
    if l.is_null() || unsafe { (*l).shape == 0 } {
        return Ok(false);
    }
    let (mut heapoid, mut natts, mut ncols) = (0u32, 0 as c_int, 0 as c_int);
    let (mut cols_ptr, mut tupdesc) = (ptr::null(), ptr::null());
    let st = unsafe {
        r3_a_index_meta_copy_try(
            index,
            &mut heapoid,
            &mut natts,
            &mut ncols,
            &mut cols_ptr,
            &mut tupdesc,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let def = unsafe { cols_ptr.add((*l).id as usize) };
    let mut sc = CpgCall::default();
    sc.i[0] = 2;
    sc.p[0] = def.cast_mut().cast();
    sc.u[0] = u64::from(opno);
    sc.p[1] = index;
    sc.i[1] = i64::from(col);
    let st = unsafe { b3_op(58, &mut sc, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    let shop = sc.u[0] as i64 as c_int;
    if shop == 0 {
        return Ok(false);
    }
    let cur_cx = unsafe { sift_cpg_mcxt_current() };
    for i in 0..(nvals as usize) {
        let mut t: SiftColWTestC = unsafe { core::mem::zeroed() };
        let st = unsafe {
            r3_a_shape_test_try(def, vartype, shop, *vals.add(i), cur_cx.cast(), &mut t, err)
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let mut alt = [ptr::null::<SiftColPredC>(); 2];
        let mut npred = [0 as c_int; 2];
        let mut nalt = 0 as c_int;
        let st =
            unsafe { r3_a_colw_alts_try(&t, alt.as_mut_ptr(), npred.as_mut_ptr(), &mut nalt, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        for a in 0..(nalt.max(0) as usize) {
            let np = npred[a].max(0) as usize;
            let mut raw = ptr::null_mut();
            let st = unsafe {
                sift_cpg_palloc(
                    ptr::null_mut(),
                    np.max(1) * size_of::<SiftSrcPruneC>(),
                    false,
                    &mut raw,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            let ands = raw.cast::<SiftSrcPruneC>();
            let mut k = 0usize;
            for j in 0..np {
                let mut pr: SiftSrcPruneC = unsafe { core::mem::zeroed() };
                if unsafe { lane_entry_rs(&*alt[a].add(j), &mut pr, err)? } {
                    unsafe { *ands.add(k) = pr };
                    k += 1;
                }
            }
            if k == 0 {
                return Ok(false);
            }
            let way = if k == 1 {
                unsafe { *ands }
            } else {
                SiftSrcPruneC {
                    leaf: 0,
                    lo: 0,
                    hi: 0,
                    any: false,
                    nkids: k as c_int,
                    kids: ands,
                    nvals: 0,
                    vals: ptr::null(),
                    nulltest: 0,
                    strs: ptr::null_mut(),
                }
            };
            ways.push(way);
        }
    }
    Ok(true)
}

pub(crate) unsafe fn r3_a_shape_qual_try(
    index: *mut c_void,
    lay: *const SiftSrcLayoutC,
    q: *const c_void,
    out: *mut SiftSrcPruneC,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut ways = Vec::new();
    match unsafe { shape_ways_rs(index, lay, q, &mut ways, err) } {
        Err(st) => st,
        Ok(false) => {
            unsafe { *ok = false };
            SiftStatus::Ok
        }
        Ok(true) if ways.is_empty() => {
            unsafe { *ok = false };
            SiftStatus::Ok
        }
        Ok(true) => {
            let n = ways.len();
            let mut raw = ptr::null_mut();
            let st = unsafe {
                sift_cpg_palloc(
                    ptr::null_mut(),
                    n * size_of::<SiftSrcPruneC>(),
                    false,
                    &mut raw,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
            let kids = raw.cast::<SiftSrcPruneC>();
            unsafe {
                ptr::copy_nonoverlapping(ways.as_ptr(), kids, n);
                *out = if n == 1 {
                    *kids
                } else {
                    SiftSrcPruneC {
                        leaf: 0,
                        lo: 0,
                        hi: 0,
                        any: true,
                        nkids: n as c_int,
                        kids,
                        nvals: 0,
                        vals: ptr::null(),
                        nulltest: 0,
                        strs: ptr::null_mut(),
                    }
                };
                *ok = true;
            }
            SiftStatus::Ok
        }
    }
}

pub(crate) unsafe fn r3_a_star_attr_pushes_try(
    star: *const c_void,
    att: *mut c_int,
    push: *mut SiftStarPushC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 5;
    c.p[0] = star.cast_mut();
    c.p[1] = att.cast();
    c.p[2] = push.cast();
    let st = unsafe { b3_op(55, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn r3_a_expr_type_try(
    e: *const c_void,
    base_out: *mut u32,
    typmod_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 6;
    c.p[0] = e.cast_mut();
    let st = unsafe { b3_op(55, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *base_out = c.u[1] as u32;
            *typmod_out = c.i[1] as i32;
        }
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_expr_var_attno(e: *const c_void) -> i16 {
    let mut q = CpgCall::default();
    q.p[0] = e.cast_mut();
    unsafe { b3_q(14, &mut q) as i64 as i16 }
}

pub(crate) unsafe fn r3_a_get_base_type_try(
    typid: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 7;
    c.u[0] = u64::from(typid);
    let st = unsafe { b3_op(55, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn r3_a_get_typtype_try(
    typid: u32,
    out: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 8;
    c.u[0] = u64::from(typid);
    let st = unsafe { b3_op(55, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as u8 as c_char };
    }
    st
}

pub(crate) unsafe fn r3_a_get_typlenbyval_try(
    typid: u32,
    typlen: *mut i16,
    typbyval: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 9;
    c.u[0] = u64::from(typid);
    c.p[0] = typlen.cast();
    c.p[1] = typbyval.cast();
    unsafe { b3_op(55, &mut c, err) }
}

pub(crate) unsafe fn r3_a_get_attname_try(
    relid: u32,
    attno: i16,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 10;
    c.u[0] = u64::from(relid);
    c.i[1] = i64::from(attno);
    let st = unsafe { b3_op(55, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut c_char };
    }
    st
}

pub(crate) unsafe fn r3_a_att_opfamily_try(
    typid: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 11;
    c.u[0] = u64::from(typid);
    let st = unsafe { b3_op(55, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as u32 };
    }
    st
}

pub(crate) unsafe fn r3_a_f1_owns_rel_try(
    relid: u32,
    is_table: bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(relid);
    c.b[0] = is_table;
    let st = unsafe { b3_op(40, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_f1_rel_open_try(
    relid: u32,
    is_table: bool,
    out: *mut SiftF1RelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.u[0] = u64::from(relid);
    c.b[0] = is_table;
    c.b[1] = false;
    c.p[0] = out.cast();
    unsafe { b3_op(41, &mut c, err) }
}

pub(crate) unsafe fn r3_a_f1_rel_close_try(
    r: *const SiftF1RelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.b[1] = true;
    c.p[0] = r.cast_mut().cast();
    unsafe { b3_op(41, &mut c, err) }
}

pub(crate) unsafe fn r3_a_table_relation_size_try(
    heap: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = heap;
    let st = unsafe { b3_op(42, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] };
    }
    st
}

pub(crate) unsafe fn r3_a_f1_found_leaf_try(
    rel: *mut c_void,
    lay: *const SiftSrcLayoutC,
    attno: c_int,
    out: *mut *const SiftSrcLeafC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = rel;
    c.p[1] = lay.cast_mut().cast();
    c.i[0] = i64::from(attno);
    let st = unsafe { b3_op(43, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *const SiftSrcLeafC };
    }
    st
}

pub(crate) unsafe fn r3_a_delta_open_try(
    s: *mut c_void,
    range: *const SiftF1RangeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = s;
    c.p[1] = range.cast_mut().cast();
    unsafe { b3_op(56, &mut c, err) }
}

pub(crate) unsafe fn r3_a_delta_next_try(
    s: *mut c_void,
    has_next: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = s;
    let st = unsafe { b3_op(56, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *has_next = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_delta_changes_try(
    s: *mut c_void,
    sb: u32,
    out: *mut *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = s;
    c.u[0] = u64::from(sb);
    let st = unsafe { b3_op(56, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize as *mut u64 };
    }
    st
}

pub(crate) unsafe fn r3_a_delta_close_try(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = s;
    unsafe { b3_op(56, &mut c, err) }
}

pub(crate) unsafe fn r3_a_cube_offer_try(
    cube: *const c_void,
    rd: *const c_void,
    src: *mut c_void,
    unit: *const SiftSrcUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = cube.cast_mut();
    c.p[1] = rd.cast_mut();
    c.p[2] = src;
    c.p[3] = unit.cast_mut().cast();
    let st = unsafe { b3_op(44, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_src_bridge_unit_try(
    s: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 0;
    c.p[0] = s;
    let st = unsafe { b3_op(45, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_src_filter_key_try(
    s: *mut c_void,
    t: *const SiftF1TypeTestC,
    bits: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 1;
    c.p[0] = s;
    c.p[1] = t.cast_mut().cast();
    c.p[2] = bits.cast();
    let st = unsafe { b3_op(45, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_src_filter_types_try(
    s: *mut c_void,
    l: *const SiftSrcLeafC,
    types: u32,
    bits: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 2;
    c.p[0] = s;
    c.p[1] = l.cast_mut().cast();
    c.u[0] = u64::from(types);
    c.p[2] = bits.cast();
    let st = unsafe { b3_op(45, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_src_text_pass_try(
    s: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 3;
    c.p[0] = s;
    let st = unsafe { b3_op(45, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_src_read_types_try(
    s: *mut c_void,
    i: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 4;
    c.p[0] = s;
    c.i[1] = i64::from(i);
    unsafe { b3_op(45, &mut c, err) }
}

pub(crate) unsafe fn r3_a_src_read_presence_try(
    s: *mut c_void,
    i: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 5;
    c.p[0] = s;
    c.i[1] = i64::from(i);
    unsafe { b3_op(45, &mut c, err) }
}

pub(crate) unsafe fn r3_a_src_put_num_match_try(
    s: *mut c_void,
    i: c_int,
    r: u32,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 6;
    c.p[0] = s;
    c.i[1] = i64::from(i);
    c.u[0] = u64::from(r);
    c.i[2] = i64::from(n);
    unsafe { b3_op(45, &mut c, err) }
}

pub(crate) unsafe fn r3_a_src_put_f8_int_try(
    s: *mut c_void,
    i: c_int,
    n: c_int,
    f: f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 7;
    c.p[0] = s;
    c.i[1] = i64::from(i);
    c.i[2] = i64::from(n);
    c.d[0] = f;
    unsafe { b3_op(45, &mut c, err) }
}

pub(crate) unsafe fn r3_a_numeric_datum_try(
    scale: c_int,
    val: i64,
    is_nan: bool,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.b[0] = is_nan;
    c.i[0] = i64::from(scale);
    c.i[1] = val;
    let st = unsafe { b3_op(46, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize };
    }
    st
}

pub(crate) unsafe fn r3_a_cstring_to_text_datum_try(
    p: *const c_char,
    len: u32,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.p[0] = p.cast_mut().cast();
    c.u[0] = u64::from(len);
    let st = unsafe { b3_op(47, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] as usize };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_f4_datum(d: f64) -> usize {
    let b: u32 = if !d.is_nan() {
        (d as f32).to_bits()
    } else {
        let w = d.to_bits();
        let mut bits = (((w >> 63) as u32) << 31) | 0x7F80_0000 | (((w >> 29) as u32) & 0x7F_FFFF);
        if (bits & 0x7F_FFFF) == 0 {
            bits |= 0x40_0000;
        }
        bits
    };
    b as usize
}

#[inline]
pub(crate) unsafe fn r3_a_f8_datum(f: f64) -> usize {
    f.to_bits() as usize
}

#[inline]
pub(crate) unsafe fn r3_a_agg_in_vec_fill(s: *mut c_void, i: c_int, n: u16) {
    let mut q = CpgCall::default();
    q.p[0] = s;
    q.i[0] = i64::from(i);
    q.u[0] = u64::from(n);
    unsafe { b3_q(6, &mut q) };
}

pub(crate) unsafe fn r3_a_src_fill_docs_try(
    s: *mut c_void,
    out: *const SiftAggBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 8;
    c.p[0] = s;
    c.p[1] = out.cast_mut().cast();
    unsafe { b3_op(45, &mut c, err) }
}

pub(crate) unsafe fn r3_a_vexpr_filter_try(
    s: *mut c_void,
    out: *mut SiftAggBatchC,
    kept: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 9;
    c.p[0] = s;
    c.p[1] = out.cast();
    let st = unsafe { b3_op(45, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *kept = c.u[0] as i64 as c_int };
    }
    st
}

pub(crate) unsafe fn r3_a_src_tid_narrow_try(
    s: *mut c_void,
    out: *mut SiftAggBatchC,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 10;
    c.p[0] = s;
    c.p[1] = out.cast();
    let st = unsafe { b3_op(45, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok = c.u[0] != 0 };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_src_fetch_row_try(
    s: *mut c_void,
    tag: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut usize,
    isnull: *mut bool,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 11;
    c.p[0] = s;
    c.u[0] = tag;
    c.p[1] = attnos.cast_mut().cast();
    c.i[1] = i64::from(n);
    c.p[2] = values.cast();
    c.p[3] = isnull.cast();
    let st = unsafe { b3_op(45, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *ok = c.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn r3_a_f1_close_pg_try(s: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 12;
    c.p[0] = s;
    unsafe { b3_op(45, &mut c, err) }
}

pub(crate) unsafe fn r3_a_src_open_pre_try(
    s: *mut c_void,
    bridge: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 13;
    c.p[0] = s;
    c.p[1] = bridge.cast_mut();
    unsafe { b3_op(45, &mut c, err) }
}

pub(crate) unsafe fn r3_a_src_open_mid_try(
    s: *mut c_void,
    quals: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 14;
    c.p[0] = s;
    c.p[1] = quals.cast_mut();
    unsafe { b3_op(45, &mut c, err) }
}

pub(crate) unsafe fn r3_a_src_open_post_try(
    s: *mut c_void,
    scan: *const SiftF1ScanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = CpgCall::default();
    c.i[0] = 15;
    c.p[0] = s;
    c.p[1] = scan.cast_mut().cast();
    unsafe { b3_op(45, &mut c, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_a_open_reader_key_range_try(
    index: *mut c_void,
    bounds: *const SiftSrcBoundC,
    nbound: c_int,
    s: *const c_void,
    keys_out: *mut SiftKeyRangeC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut k = SrcKeysC {
        s: s.cast(),
        bound: bounds,
        nbound,
    };
    let mut c = CpgCall::default();
    c.p[0] = index;
    c.p[1] = (&raw mut k).cast();
    c.p[2] = keys_out.cast();
    let st = unsafe { b3_op(57, &mut c, err) };
    if st == SiftStatus::Ok {
        unsafe { *has_out = c.u[0] != 0 };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_a_f1_init_source_base(s: *mut c_void) {
    let mut q = CpgCall::default();
    q.p[0] = s;
    unsafe { b3_q(15, &mut q) };
}

#[inline]
pub(crate) unsafe fn r3_a_f1_open_estate(
    estate: *const c_void,
    cx_out: *mut *mut HostMemCtx,
    snap_out: *mut *mut c_void,
) {
    let mut q = CpgCall::default();
    q.p[0] = estate.cast_mut();
    unsafe { b3_q(7, &mut q) };
    unsafe {
        *cx_out = q.p[1].cast();
        *snap_out = q.p[2];
    }
}

#[inline]
pub(crate) unsafe fn r3_a_store_ops_register() {
    let mut q = CpgCall::default();
    unsafe { b3_q(16, &mut q) };
}
