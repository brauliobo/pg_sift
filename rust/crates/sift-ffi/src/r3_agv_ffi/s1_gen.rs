//! Full Rust implementation of `src/agg/gen/{gen,sort}.h`, replacing
//! `agg_plan_gen.c` (838 LOC) and `agg_plan_gen_sort.c` (470 LOC).

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SAGG_GEN_PG, SAGG_OSA};
use sift_abi::pg::INT4OID;
use sift_host::SiftError;

use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggSpec, SIFT_AGG_MAX_DCOLS};
use crate::r3_apv_ffi::s1_host::{S1Io, s1_ast_q, s1_bms, s1_exec_6, s1_exec_q};
use crate::r3_core_ffi::gen_sort_ffi::{
    gensort_begin, gensort_drain, gensort_each, gensort_end, gensort_put_weighted,
};
use crate::r3_core_ffi::host_cb::{pg_bool, pg_children, pg_op};

use super::gen_agg::{
    gen_carries_value, gen_fits, gen_sort_share_kb, gen_tmp_reset_thresh, gen_unbounded_builtin,
};
use super::s1_gen_exports::{gen_agg_new, gen_attr_step, gen_can_spill_impl, gen_mem_bytes_impl};

const AGGGEN_INIT: i64 = 1;
const AGGGEN_NULL: i64 = 2;
const AGGGEN_NOVAL: i64 = 4;
const AGGGEN_DONE: i64 = 8;
const AGGGEN_RNULL: i64 = 16;
const AGGGEN_FILE: i64 = 32;

const AGGGEN_MAX_COLS: usize = SIFT_AGG_MAX_DCOLS + 1;
const FUNC_MAX_ARGS: usize = 100;
const RECORDOID: u32 = 2249;
const RECORDARRAYOID: u32 = 2287;
pub(super) const INTERNALOID: u32 = 2281;
const AGGKIND_NORMAL: u8 = b'n';
pub(super) const PVC_RECURSE_PLACEHOLDERS: i64 = 1 << 4;

pub(super) const TAG_VAR: u64 = 1;
const TAG_PARAM: u64 = 3;
const TAG_AGGREF: u64 = 12;
const TAG_WINDOWFUNC: u64 = 13;
const TAG_PHV: u64 = 24;

const WHY_DISTINCT: &CStr = c"DISTINCT keeps the values of a group in one sort or set";
const WHY_ORDER: &CStr = c"the ORDER BY of its inputs keeps the values of a group in one sort";
const WHY_UNBOUNDED: &CStr =
    c"its state grows with the rows of a group, and a record of the workers carries one state";
const WHY_NO_COMBINE: &CStr = c"its partial states cannot be carried and combined";
const WHY_UNSAFE: &CStr = c"a function of it is not parallel safe";

/// C-ABI mirror of `AggAcc` (`src/agg/acc.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CAggAcc {
    pub(crate) n: i64,
    pub(crate) v0: u64,
    pub(crate) v1: i64,
    pub(crate) aux: i64,
}

/// C-ABI mirror of `AggGenCol` (`src/agg/ag/ag.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CAggGenCol {
    pub(crate) att: c_int,
    pub(crate) vec: c_int,
    pub(crate) typid: u32,
    pub(crate) scale: c_int,
}

/// C-ABI mirror of `AggGenArg` (`src/agg/ag/ag.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CAggGenArg {
    pub(crate) varies: bool,
    pub(crate) col: c_int,
    pub(crate) expr: *mut c_void,
    pub(crate) nvars: c_int,
    pub(crate) var: *mut c_int,
    pub(crate) typid: u32,
    pub(crate) knull: bool,
    pub(crate) k: u64,
}

/// C-ABI prefix mirror of `AggGenAgg` (`src/agg/ag/ag.h`) up through `cx`.
#[repr(C)]
pub(crate) struct CAggGenAggHead {
    pub(crate) j: c_int,
    pub(crate) spec: *const CSiftAggCall,
    pub(crate) r#ref: *mut c_void,
    pub(crate) nargs: c_int,
    pub(crate) ntrans: c_int,
    pub(crate) arg: *mut CAggGenArg,
    pub(crate) ncols: c_int,
    pub(crate) col: [CAggGenCol; AGGGEN_MAX_COLS],
    pub(crate) ordered: bool,
    pub(crate) hyp: bool,
    pub(crate) distinct: bool,
    pub(crate) sorted: bool,
    pub(crate) hll_vec: bool,
    pub(crate) cx: *mut c_void,
}

/// C-ABI mirror of `AggGen` (`src/agg/ag/ag.h`).
#[repr(C)]
pub(crate) struct CAggGen {
    pub(crate) spec: *const CSiftAggSpec,
    pub(crate) cx: *mut c_void,
    pub(crate) r#as: *mut c_void,
    pub(crate) slot: *mut c_void,
    pub(crate) natts: c_int,
    pub(crate) tmp: *mut c_void,
    pub(crate) res: *mut c_void,
    pub(crate) results: *mut c_void,
    pub(crate) agg: *mut *mut CAggGenAggHead,
    pub(crate) limit: u64,
    pub(crate) sorted: bool,
    pub(crate) nested_bytes: u64,
    pub(crate) last_direct: u64,
    pub(crate) mem_checks: u32,
}

#[inline]
fn is_gen_call(a: &CSiftAggCall) -> bool {
    a.kind == SAGG_GEN_PG || a.kind == SAGG_OSA
}

pub(super) fn agg_xvec(spec: &CSiftAggSpec, j: usize) -> c_int {
    let mut at = 2 * spec.naggs;
    for i in 0..j {
        // SAFETY: `i < j < spec.naggs`.
        at += unsafe { (*spec.agg.add(i)).nxcols };
    }
    at
}

fn spec_has_gen(spec: &CSiftAggSpec) -> bool {
    for j in 0..(spec.naggs.max(0) as usize) {
        // SAFETY: `j < spec.naggs`.
        if is_gen_call(unsafe { &*spec.agg.add(j) }) {
            return true;
        }
    }
    false
}

fn tree_has_any_tag(root: u64, tags: &[u64]) -> Result<bool, SiftError> {
    if root == 0 {
        return Ok(false);
    }
    let mut stack = vec![root];
    while let Some(n) = stack.pop() {
        if tags.contains(&pg_op(9, n, 0, 0)?) {
            return Ok(true);
        }
        for ch in pg_children(n, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}

fn stable_arg(e: u64) -> Result<bool, SiftError> {
    if pg_bool(8, e, 0, 0)?
        || pg_bool(8, e, 0, 2)?
        || s1_ast_q(16, e, 0, 0, 0, 3)?[0] != 0
    {
        return Ok(false);
    }
    Ok(!tree_has_any_tag(e, &[TAG_PARAM, TAG_AGGREF, TAG_WINDOWFUNC])?)
}

fn sort_kb_of(spec: &CSiftAggSpec) -> Result<c_int, SiftError> {
    let genref = spec.genref as usize as u64;
    let n = pg_op(1, genref, 0, 0)? as i64;
    let mut s: c_int = 0;
    for i in 0..n {
        let fl = pg_op(16, pg_op(2, genref, 0, i)?, 0, 3)?;
        if (fl & 0xff) as u8 != AGGKIND_NORMAL || ((fl >> 10) & 1) != 0 || ((fl >> 11) & 1) != 0 {
            s += 1;
        }
    }
    let wm = s1_ast_q(26, 0, 0, 0, 0, 5)?[3] as c_int;
    Ok(gen_sort_share_kb(wm, s))
}

pub(super) fn anon_rec(ty: u32) -> Result<bool, SiftError> {
    let b = pg_op(6, u64::from(ty), 0, 3)? as u32;
    if b == RECORDOID || b == RECORDARRAYOID {
        return Ok(true);
    }
    let e = pg_op(25, u64::from(b), 0, 11)? as u32;
    Ok(e != 0 && (pg_op(6, u64::from(e), 0, 3)? as u32) == RECORDOID)
}

fn init_acc(ag: u64, ga: u64, acc: *mut CAggAcc) -> Result<(), SiftError> {
    let f4 = s1_exec_6(7, [ga, 0, 0, 0, 0, 0], 4, 0)?;
    let initnull = ((f4[1] >> 32) & 1) != 0;
    let strict = (f4[3] & 1) != 0;
    // SAFETY: `acc` is valid.
    let a = unsafe { &mut *acc };
    a.n = AGGGEN_INIT;
    if initnull {
        a.n |= AGGGEN_NULL | if strict { AGGGEN_NOVAL } else { 0 };
    } else {
        let initval = s1_exec_6(7, [ga, 0, 0, 0, 0, 0], 4, 1)?[3];
        a.v0 = s1_exec_6(7, [ag, ga, initval, 0, 0, 0], 8, 0)?[0];
    }
    Ok(())
}

fn end_inputs(ga: u64) -> Result<(), SiftError> {
    let sort = s1_exec_6(7, [ga, 0, 0, 0, 0, 0], 4, 0)?[0];
    if sort != 0 {
        gensort_end(sort)?;
    }
    let _ = s1_exec_6(7, [ga, 0, 0, 0, 0, 0], 4, 5)?;
    Ok(())
}

fn begin_inputs(ga: u64, cx: u64, kb: c_int) -> Result<(), SiftError> {
    let sort = gensort_begin(ga, cx, kb)?;
    let _ = s1_exec_6(7, [ga, sort, cx, kb as u32 as u64, 0, 0], 4, 6)?;
    Ok(())
}

pub(crate) fn gen_advance(
    ag: u64,
    ga: u64,
    acc: *mut CAggAcc,
    args: *const u64,
    nulls: *const bool,
) -> Result<(), SiftError> {
    // SAFETY: `acc` and `ga` are valid.
    let (a, gah) = unsafe { (&mut *acc, &*(ga as usize as *const CAggGenAggHead)) };
    if (a.n & AGGGEN_INIT) == 0 {
        init_acc(ag, ga, acc)?;
    }
    let f = a.n;
    let strict = (s1_exec_6(7, [ga, 0, 0, 0, 0, 0], 4, 0)?[3] & 1) != 0;
    let ntrans = gah.ntrans as usize;
    if strict {
        for k in 0..ntrans {
            // SAFETY: `nulls` covers `ntrans`.
            if unsafe { *nulls.add(k) } {
                return Ok(());
            }
        }
        if (f & AGGGEN_NOVAL) != 0 {
            // SAFETY: `args` has at least 1 entry.
            a.v0 = s1_exec_6(7, [ag, ga, unsafe { *args }, 0, 0, 0], 8, 0)?[0];
            a.n = f & !(AGGGEN_NOVAL | AGGGEN_NULL);
            return Ok(());
        }
        if (f & AGGGEN_NULL) != 0 {
            return Ok(());
        }
    }
    for k in 0..ntrans {
        // SAFETY: `args` and `nulls` cover `ntrans`.
        let (av, an) = unsafe { (*args.add(k), *nulls.add(k)) };
        let _ = s1_exec_6(7, [ag, ga, (k + 1) as u64, av, u64::from(an), 0], 8, 1)?;
    }
    let _ = s1_exec_6(7, [ag, ga, acc as usize as u64, 0, 0, f as u64], 8, 2)?;
    Ok(())
}

pub(crate) fn gen_combine(ag: u64, j: c_int, d: *mut CAggAcc, s: *const CAggAcc) -> Result<(), SiftError> {
    // SAFETY: `d`, `s`, and `ag` are valid.
    let (da, sa, ga) = unsafe {
        let ag = &*(ag as usize as *const CAggGen);
        (&mut *d, &*s, (*ag.agg.add(j as usize)) as usize as u64)
    };
    if (sa.n & AGGGEN_INIT) == 0 {
        return Ok(());
    }
    if (da.n & AGGGEN_INIT) == 0 {
        init_acc(ag, ga, d)?;
    }
    let f = da.n;
    let comb_strict = (s1_exec_6(7, [ga, 0, 0, 0, 0, 0], 4, 0)?[3] & 2) != 0;
    if (sa.n & AGGGEN_NULL) != 0 && comb_strict {
        return Ok(());
    }
    if comb_strict && (f & AGGGEN_NULL) != 0 {
        da.v0 = s1_exec_6(7, [ag, ga, sa.v0, 0, 0, 0], 8, 0)?[0];
        da.n = f & !(AGGGEN_NULL | AGGGEN_NOVAL);
        return Ok(());
    }
    let _ = s1_exec_6(
        7,
        [ag, ga, d as usize as u64, sa.v0, u64::from((sa.n & AGGGEN_NULL) != 0), f as u64],
        8,
        3,
    )?;
    Ok(())
}

fn eval_final(ag: u64, ga: u64, acc: *mut CAggAcc, switch_tmp: bool) -> Result<(u64, bool), SiftError> {
    // SAFETY: `acc` is valid.
    if (unsafe { (*acc).n } & AGGGEN_INIT) == 0 {
        init_acc(ag, ga, acc)?;
    }
    let st = s1_exec_6(7, [ag, ga, acc as usize as u64, 0, 0, 0], 9, 0)?;
    if st[2] == 0 {
        return Ok((st[0], st[1] != 0));
    }
    let nfinal = (st[0] & 0xffff) as usize;
    let fstrict = ((st[0] >> 32) & 1) != 0;
    let mut anynull = st[1] != 0;
    for i in 1..nfinal {
        if s1_exec_6(7, [ag, ga, i as u64, 0, 0, 0], 9, 1)?[0] != 0 {
            anynull = true;
        }
    }
    if fstrict && anynull {
        return Ok((0, true));
    }
    let out = s1_exec_6(7, [ag, ga, acc as usize as u64, 0, u64::from(switch_tmp), 0], 9, 2)?;
    Ok((out[0], out[1] != 0))
}

pub(crate) fn gen_keep_result(
    ag: u64,
    ga: u64,
    acc: *mut CAggAcc,
    mut value: u64,
    isnull: bool,
) -> Result<(), SiftError> {
    let mut to_file = false;
    let f4 = s1_exec_6(7, [ga, 0, 0, 0, 0, 0], 4, 0)?[1];
    let rbyval = (f4 & 1) != 0;
    let rlen = ((f4 >> 16) & 0xffff) as u16 as i16;
    if !isnull && !rbyval {
        // SAFETY: `ag` is a valid `CAggGen`.
        let ag = unsafe { &mut *(ag as usize as *mut CAggGen) };
        let (cx, tmp, res_cx, limit) = (ag.cx as usize as u64, ag.tmp as usize as u64, ag.res as usize as u64, ag.limit);
        let sz = s1_exec_q(3, value, 0, rlen as u16 as u64, 0, 9)?[0];
        let used = s1_exec_q(1, res_cx, 1, 0, 0, 8)?[0];
        to_file = limit != u64::MAX && (used >= limit || sz > limit - used);
        let dst_cx = if to_file { s1_exec_q(3, tmp, 0, 0, 0, 11)?[0] } else { res_cx };
        let old = s1_exec_q(1, dst_cx, 0, 0, 0, 7)?[0];
        if to_file {
            let exp = rlen == -1 && s1_exec_q(7, value, 0, 0, 0, 16)?[0] != 0;
            let flat = if exp { s1_exec_q(3, value, 0, rlen as u16 as u64, 0, 8)?[0] } else { value };
            let n = s1_exec_q(3, flat, 0, rlen as u16 as u64, 0, 9)?[0] as usize;
            let mut rf = ag.results as usize as u64;
            if rf == 0 {
                let o2 = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
                rf = s1_exec_q(4, 0, 0, 0, 0, 0)?[0];
                let _ = s1_exec_q(1, o2, 0, 0, 0, 7)?;
                ag.results = rf as usize as *mut c_void;
            }
            let pos = s1_exec_q(4, rf, 0, 0, 0, 2)?;
            let _ = s1_exec_q(4, rf, (&raw const n) as usize as u64, size_of::<usize>() as u64, 0, 4)?;
            let _ = s1_exec_q(4, rf, flat, n as u64, 0, 4)?;
            if exp {
                let _ = s1_exec_q(1, flat, 0, 0, 0, 9)?;
            }
            value = (pos[0] << 32) | (pos[1] & 0xffff_ffff);
        } else {
            value = s1_exec_q(3, value, u64::from(rbyval), rlen as u16 as u64, 0, 8)?[0];
        }
        let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
    }
    // SAFETY: `acc` is valid.
    let a = unsafe { &mut *acc };
    a.v0 = value;
    a.n = AGGGEN_DONE | if isnull { AGGGEN_RNULL } else { 0 } | if to_file { AGGGEN_FILE } else { 0 };
    Ok(())
}

pub(crate) fn gen_final(ag: u64, ga: u64, acc: *mut CAggAcc) -> Result<(), SiftError> {
    let (res, isnull) = eval_final(ag, ga, acc, true)?;
    gen_keep_result(ag, ga, acc, res, isnull)?;
    // SAFETY: `acc` and `ag` are valid.
    unsafe {
        (*acc).n |= AGGGEN_INIT;
        let tmp = (*(ag as usize as *const CAggGen)).tmp as usize as u64;
        let _ = s1_exec_q(3, tmp, 0, 0, 0, 1)?;
    }
    Ok(())
}

fn gen_state_put(ag: u64, j: c_int, acc: *const CAggAcc, buf: u64) -> Result<(), SiftError> {
    // SAFETY: `acc` and `ag` are valid.
    let (a, ga) = unsafe {
        let ag = &*(ag as usize as *const CAggGen);
        (&*acc, (*ag.agg.add(j as usize)) as usize as u64)
    };
    if !gen_carries_value(a.n) {
        return Ok(());
    }
    let _ = s1_exec_6(7, [ag, ga, a.v0, buf, 0, 0], 10, 0)?;
    Ok(())
}

fn gen_state_take(ag_u64: u64, j: c_int, dst: *mut CAggAcc, src: *const CAggAcc, mut tail: u64) -> Result<u64, SiftError> {
    // SAFETY: `ag_u64` and `src` are valid.
    let (ag, ga, mut s) = unsafe {
        let ag = &*(ag_u64 as usize as *const CAggGen);
        (ag, *ag.agg.add(j as usize), *src)
    };
    let ga_u64 = ga as usize as u64;
    // SAFETY: `ga` is valid.
    if unsafe { (*ga).sorted } {
        return Ok(if s.v1 != 0 {
            s1_exec_6(7, [ag_u64, ga_u64, dst as usize as u64, tail, 0, 0], 18, 0)?[0]
        } else {
            tail
        });
    }
    if gen_carries_value(s.n) {
        let out = s1_exec_6(7, [ag_u64, ga_u64, tail, 0, 0, 0], 10, 1)?;
        s.v0 = out[0];
        tail = out[1];
    }
    gen_combine(ag_u64, j, dst, &s)?;
    let _ = s1_exec_q(3, ag.tmp as usize as u64, 0, 0, 0, 1)?;
    Ok(tail)
}

fn gen_release(ag: u64) -> Result<(), SiftError> {
    // SAFETY: `ag` and `ag.spec` are valid.
    let (ag, naggs) = unsafe {
        let ag = &mut *(ag as usize as *mut CAggGen);
        let n = (*ag.spec).naggs;
        (ag, n)
    };
    ag.mem_checks = 0;
    for j in 0..naggs {
        // SAFETY: `j < naggs`.
        let ga = unsafe { *ag.agg.add(j as usize) } as usize as u64;
        if ga != 0 {
            let _ = s1_exec_q(7, ga, 0, 0, 0, 19)?;
        }
    }
    Ok(())
}

pub(crate) fn dispatch(entry: u32, r: &mut S1Io) -> Result<(), SiftError> {
    match entry {
        60 => {
            // SAFETY: valid `spec`.
            r.out[0] = u64::from(spec_has_gen(unsafe { &*(r.a[0] as usize as *const CSiftAggSpec) }));
        }
        61 => {
            // SAFETY: valid `spec`.
            let s = unsafe { &*(r.a[0] as usize as *const CSiftAggSpec) };
            let v = r.i[0] as c_int;
            let mut hit = false;
            for j in 0..(s.naggs.max(0) as usize) {
                // SAFETY: `j < s.naggs`.
                let c = unsafe { &*s.agg.add(j) };
                if is_gen_call(c) {
                    let ji = j as c_int;
                    let xv = agg_xvec(s, j);
                    if v == ji || v == s.naggs + ji || (v >= xv && v < xv + c.nxcols) {
                        hit = true;
                        break;
                    }
                }
            }
            r.out[0] = u64::from(hit);
        }
        62 => {
            // SAFETY: valid `spec`.
            let s = unsafe { &*(r.a[0] as usize as *const CSiftAggSpec) };
            let lim = s1_ast_q(26, 0, 0, 0, 0, 5)?;
            r.out[0] = u64::from(gen_fits(
                spec_has_gen(s),
                r.f[0],
                s.naggs,
                lim[1] as usize,
                lim[2] as usize,
                lim[0] as usize,
            ));
        }
        63 => {
            let (p, a, out_ptr) = (r.a[0], r.a[1], r.a[2] as usize as *mut CSiftAggCall);
            let fnoid = pg_op(16, a, 0, 0)? as u32;
            let aggtype = (pg_op(16, a, 0, 0)? >> 32) as u32;
            let args = pg_op(16, a, 0, 1)?;
            let fl = pg_op(16, a, 0, 3)?;
            let aggkind = (fl & 0xff) as u8;
            let has_distinct = ((fl >> 11) & 1) != 0;
            let sc = s1_ast_q(25, u64::from(fnoid), 0, 0, 0, 0)?[0];
            let ck = s1_ast_q(26, p, a, 0, 0, 0)?;
            let nargs = pg_op(1, args, 0, 0)? as usize;
            if (ck[0] & 1) != 0
                || nargs > FUNC_MAX_ARGS
                || (sc & 1) != 0
                || (aggkind != AGGKIND_NORMAL && (ck[0] & 2) == 0)
                || (has_distinct && (aggkind != AGGKIND_NORMAL || ck[2] as usize != nargs))
            {
                r.out[0] = 0;
                return Ok(());
            }
            let ndir = pg_op(1, ck[1], 0, 0)? as i64;
            for i in 0..ndir {
                let d = pg_op(2, ck[1], 0, i)?;
                if s1_bms(13, d, 0, 0)? != 0 || !stable_arg(d)? || tree_has_any_tag(d, &[TAG_PHV])? {
                    r.out[0] = 0;
                    return Ok(());
                }
            }
            // SAFETY: zero-init `CSiftAggCall`.
            let out = unsafe { &mut *out_ptr };
            *out = unsafe { core::mem::zeroed() };
            out.kind = if aggkind == AGGKIND_NORMAL { SAGG_GEN_PG } else { SAGG_OSA };
            out.restype = aggtype;
            let aref = pg_op(4, a, 0, 0)?;
            let rargs = pg_op(16, aref, 0, 1)?;
            let mut vars: Vec<(u32, i16, u64)> = Vec::new();
            for i in 0..(nargs as i64) {
                let te = pg_op(2, rargs, 0, i)?;
                let expr = pg_op(18, te, 0, 0)?;
                if !stable_arg(expr)? {
                    r.out[0] = 0;
                    return Ok(());
                }
                let stripped = s1_ast_q(26, p, te, expr, 0, 1)?[0];
                if stripped == 0 || tree_has_any_tag(stripped, &[TAG_PHV])? {
                    r.out[0] = 0;
                    return Ok(());
                }
                let vl = s1_bms(12, stripped, 0, PVC_RECURSE_PLACEHOLDERS)?;
                for vi in 0..(pg_op(1, vl, 0, 0)? as i64) {
                    let v = pg_op(2, vl, 0, vi)?;
                    let vp = pg_op(10, v, 0, 0)?;
                    let pair = ((vp & 0xffff) as u32, ((vp >> 16) & 0xffff) as i16);
                    if !vars.iter().any(|&(no, att, _)| (no, att) == pair) {
                        vars.push((pair.0, pair.1, v));
                    }
                }
            }
            if vars.len() > AGGGEN_MAX_COLS {
                r.out[0] = 0;
                return Ok(());
            }
            for (col, &(_, _, v)) in vars.iter().enumerate() {
                let dst = if col == 0 { &mut out.arg } else if col == 1 { &mut out.arg2 } else { &mut out.xcol[col - 2] };
                if s1_ast_q(26, p, v, (dst as *mut _) as usize as u64, 0, 3)?[0] == 0 {
                    r.out[0] = 0;
                    return Ok(());
                }
            }
            out.nxcols = (vars.len() as c_int - 2).max(0);
            let mut gen_vars = s1_ast_q(26, p, 0, 0, 0, 7)?[0];
            for i in 0..(nargs as i64) {
                let te = pg_op(2, rargs, 0, i)?;
                let ne = gen_attr_step(pg_op(18, te, 0, 0)?, &raw mut gen_vars)?;
                let _ = s1_ast_q(26, te, ne, 0, 0, 9)?;
            }
            let _ = s1_ast_q(26, p, gen_vars, 0, 0, 8)?;
            let _ = s1_ast_q(26, p, u64::from(fnoid), 0, 0, 4)?;
            r.out[0] = aref;
        }
        64 => {
            let (root, a) = (r.a[0], r.a[1]);
            let fnoid = pg_op(16, a, 0, 0)? as u32;
            let fl = pg_op(16, a, 0, 3)?;
            let kind = (fl & 0xff) as u8;
            let has_ord = ((fl >> 10) & 1) != 0;
            let has_dist = ((fl >> 11) & 1) != 0;
            let sc = s1_ast_q(25, u64::from(fnoid), root, a, 0, 0)?;
            let bits = sc[0];
            let mut why: Option<&'static CStr> = None;
            if has_dist {
                why = Some(WHY_DISTINCT);
            } else if (bits & 512) == 0 {
                let unb = if (bits & 128) != 0 {
                    // SAFETY: `sc[1]` is a valid C string from `sift_func_name`.
                    unsafe { gen_unbounded_builtin(sc[1] as usize as *const c_char) }
                } else {
                    (bits & 256) != 0
                };
                if has_ord || kind != AGGKIND_NORMAL {
                    why = Some(WHY_ORDER);
                } else if unb {
                    why = Some(WHY_UNBOUNDED);
                } else if (bits & 2) == 0
                    || (bits & 4) != 0
                    || (bits & 8) != 0
                    || ((bits & 16) != 0 && (bits & 32) == 0)
                {
                    why = Some(WHY_NO_COMBINE);
                }
            }
            if why.is_none() && (bits & 64) == 0 {
                why = Some(WHY_UNSAFE);
            }
            r.out[0] = match why {
                None => 0,
                Some(w) => s1_ast_q(25, root, a, w.as_ptr() as usize as u64, 0, 1)?[0],
            };
        }
        65 => {
            let (spec_u64, cx, limit) = (r.a[0], r.a[1], r.a[2]);
            // SAFETY: valid `spec`.
            let spec = unsafe { &*(spec_u64 as usize as *const CSiftAggSpec) };
            let kb = sort_kb_of(spec)?;
            let old = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
            let ag_u64 = s1_exec_q(1, cx, size_of::<CAggGen>() as u64, 0, 0, 1)?[0];
            let tmp = s1_exec_q(3, 0, 0, 0, 0, 0)?[0];
            let as_ptr = s1_exec_q(7, tmp, 0, 0, 0, 1)?[0];
            let res_cx = s1_exec_q(1, cx, c"sift agg generic results".as_ptr() as usize as u64, 0, 0, 6)?[0];
            let agg_arr = s1_exec_q(1, cx, (spec.naggs.max(1) as usize * size_of::<*mut CAggGenAggHead>()) as u64, 0, 0, 1)?[0];
            // SAFETY: `ag_u64` is freshly zero-allocated `CAggGen`.
            let ag = unsafe { &mut *(ag_u64 as usize as *mut CAggGen) };
            ag.spec = spec_u64 as usize as *const CSiftAggSpec;
            ag.cx = cx as usize as *mut c_void;
            ag.r#as = as_ptr as usize as *mut c_void;
            ag.tmp = tmp as usize as *mut c_void;
            ag.res = res_cx as usize as *mut c_void;
            ag.agg = agg_arr as usize as *mut *mut CAggGenAggHead;
            ag.limit = limit;
            let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
            let genref = spec.genref as usize as u64;
            let mut at = 0i64;
            for j in 0..(spec.naggs.max(0) as usize) {
                // SAFETY: `j < spec.naggs`.
                if is_gen_call(unsafe { &*spec.agg.add(j) }) {
                    let aref = pg_op(2, genref, 0, at)?;
                    at += 1;
                    let ga = gen_agg_new(ag_u64, aref, j)?;
                    // SAFETY: `ga` is valid `CAggGenAggHead`.
                    if unsafe { (*(ga as usize as *const CAggGenAggHead)).sorted } {
                        begin_inputs(ga, cx, kb)?;
                    }
                }
            }
            if ag.natts > 0 {
                let old2 = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
                let desc = s1_exec_q(2, ag.natts as u64, 0, 0, 0, 0)?[0];
                for i in 1..=ag.natts {
                    let _ = s1_exec_6(2, [desc, i as u64, c"a".as_ptr() as usize as u64, u64::from(INT4OID), 0, 0], 1, -1)?;
                }
                for j in 0..(spec.naggs.max(0) as usize) {
                    // SAFETY: `j < spec.naggs`.
                    let ga = unsafe { *ag.agg.add(j) };
                    if !ga.is_null() {
                        // SAFETY: `ga` is valid.
                        let rargs = pg_op(16, unsafe { (*ga).r#ref } as usize as u64, 0, 1)?;
                        for ti in 0..(pg_op(1, rargs, 0, 0)? as i64) {
                            let vl = s1_bms(12, pg_op(18, pg_op(2, rargs, 0, ti)?, 0, 0)?, 0, PVC_RECURSE_PLACEHOLDERS)?;
                            for vi in 0..(pg_op(1, vl, 0, 0)? as i64) {
                                let v = pg_op(2, vl, 0, vi)?;
                                let att = ((pg_op(10, v, 0, 0)? >> 16) & 0xffff) as i16 as u64;
                                let vt = pg_op(10, v, 0, 1)?;
                                let vm = pg_op(6, v, 0, 1)? as i64;
                                let vc = pg_op(10, v, 0, 2)?;
                                let _ = s1_exec_6(2, [desc, att, c"a".as_ptr() as usize as u64, vt, 0, 0], 1, vm)?;
                                if vc != 0 {
                                    let _ = s1_exec_q(2, desc, att, vc, 0, 2)?;
                                }
                            }
                        }
                    }
                }
                let _ = s1_exec_q(2, desc, 0, 0, 0, 3)?;
                let slot = s1_exec_q(2, desc, 0, 0, 0, 4)?[0];
                let _ = s1_exec_q(2, slot, 0, 0, 0, 6)?;
                let _ = s1_exec_q(2, slot, 0, 0, 0, 10)?;
                let _ = s1_exec_q(2, slot, 0, 0, 0, 7)?;
                let _ = s1_exec_q(3, tmp, slot, 1, 0, 11)?;
                ag.slot = slot as usize as *mut c_void;
                let _ = s1_exec_q(1, old2, 0, 0, 0, 7)?;
            }
            r.out[0] = ag_u64;
        }
        66 => {
            // SAFETY: valid `CAggGen`.
            let ag = unsafe { &mut *(r.a[0] as usize as *mut CAggGen) };
            // SAFETY: valid `spec`.
            let naggs = unsafe { (*ag.spec).naggs };
            for j in 0..naggs {
                // SAFETY: `j < naggs`.
                let ga = unsafe { *ag.agg.add(j as usize) };
                if !ga.is_null() {
                    end_inputs(ga as usize as u64)?;
                    // SAFETY: `ga` is valid.
                    let _ = s1_exec_q(3, unsafe { (*ga).cx } as usize as u64, 0, 0, 0, 3)?;
                }
            }
            if !ag.slot.is_null() {
                let _ = s1_exec_q(2, ag.slot as usize as u64, 0, 0, 0, 5)?;
            }
            let _ = s1_exec_q(3, ag.tmp as usize as u64, 0, 0, 0, 3)?;
            let _ = s1_exec_q(1, ag.res as usize as u64, 0, 0, 0, 3)?;
            if !ag.results.is_null() {
                let _ = s1_exec_q(4, ag.results as usize as u64, 0, 0, 0, 1)?;
                ag.results = ptr::null_mut();
            }
        }
        67 => {
            let (ag_u64, acc, argvec) = (r.a[0], r.a[1] as usize as *mut CAggAcc, r.a[2]);
            let (j, row) = (r.i[0] as c_int, r.i[1] as u16);
            // SAFETY: `ag_u64` and `ga` are valid.
            let (ag, ga) = unsafe {
                let ag = &*(ag_u64 as usize as *const CAggGen);
                (ag, &mut *(*ag.agg.add(j as usize)))
            };
            let ga_u64 = (ga as *mut CAggGenAggHead) as usize as u64;
            let vec_ptrs = argvec as usize as *const u64;
            if ga.hll_vec {
                // SAFETY: `ga.arg[0].col` is in bounds of `ga.col`.
                let v = unsafe { *vec_ptrs.add(ga.col[(*ga.arg).col as usize].vec as usize) };
                let _ = s1_exec_q(7, ga_u64, acc as usize as u64, v, u64::from(row), 13)?;
            } else {
                let tmp = ag.tmp as usize as u64;
                let tmp_mem = s1_exec_q(3, tmp, 0, 0, 0, 11)?[0];
                let old = s1_exec_q(1, tmp_mem, 0, 0, 0, 7)?[0];
                let mut args = [0u64; FUNC_MAX_ARGS];
                let mut nulls = [false; FUNC_MAX_ARGS];
                for k in 0..(ga.nargs as usize) {
                    // SAFETY: `k < ga.nargs`.
                    let a = unsafe { &*ga.arg.add(k) };
                    if !a.expr.is_null() {
                        let slot = ag.slot as usize as u64;
                        for vi in 0..(a.nvars as usize) {
                            // SAFETY: `vi < a.nvars`.
                            let ci = unsafe { *a.var.add(vi) } as usize;
                            let col = &ga.col[ci];
                            let vp = unsafe { *vec_ptrs.add(col.vec as usize) };
                            let cd = s1_exec_q(7, (col as *const CAggGenCol) as usize as u64, vp, u64::from(row), 0, 12)?;
                            let _ = s1_exec_q(2, slot, (col.att - 1) as u64, cd[0], cd[1], 9)?;
                        }
                        let ev = s1_exec_q(3, a.expr as usize as u64, tmp, 0, 0, 6)?;
                        args[k] = ev[0];
                        nulls[k] = ev[1] != 0;
                    } else if a.varies {
                        let col = &ga.col[a.col as usize];
                        // SAFETY: `col.vec` is in bounds of `argvec`.
                        let vp = unsafe { *vec_ptrs.add(col.vec as usize) };
                        let cd = s1_exec_q(7, (col as *const CAggGenCol) as usize as u64, vp, u64::from(row), 0, 12)?;
                        args[k] = cd[0];
                        nulls[k] = cd[1] != 0;
                    } else {
                        args[k] = a.k;
                        nulls[k] = a.knull;
                    }
                }
                let mut act = 0u8;
                let mut sid0 = 0u32;
                let mut sort_p = 0u64;
                if !ga.sorted {
                    act = 1;
                } else if !ga.ordered || s1_exec_q(7, ga_u64, nulls.as_ptr() as usize as u64, 0, 0, 14)?[0] != 0 {
                    // SAFETY: `acc` is valid.
                    let ac = unsafe { &mut *acc };
                    if ac.v1 == 0 {
                        let cur_nsid = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 1)?[2] as u32 + 1;
                        let _ = s1_exec_6(7, [ga_u64, u64::from(cur_nsid), 0, 0, 0, 0], 4, 4)?;
                        ac.v1 = i64::from(cur_nsid);
                    }
                    ac.aux += 1;
                    sid0 = (ac.v1 - 1) as u32;
                    let has_mode = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 1)?[1] != 0;
                    if !has_mode || s1_exec_q(7, ga_u64, u64::from(sid0), args[0], 0, 15)?[0] == 0 {
                        act = 2;
                        sort_p = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 0)?[0];
                    }
                }
                let _ = s1_exec_q(1, old, 0, 0, 0, 7)?;
                if act == 1 {
                    gen_advance(ag_u64, ga_u64, acc, args.as_ptr(), nulls.as_ptr())?;
                } else if act == 2 {
                    gensort_put_weighted(sort_p, sid0, args.as_ptr(), nulls.as_ptr(), 1)?;
                }
            }
            let tmp = ag.tmp as usize as u64;
            let mem = s1_exec_q(3, tmp, 0, 0, 0, 11)?[1];
            if (mem as usize) > gen_tmp_reset_thresh(ag.limit) {
                let _ = s1_exec_q(3, tmp, 0, 0, 0, 1)?;
            }
        }
        68 => gen_combine(r.a[0], r.i[0] as c_int, r.a[1] as usize as *mut CAggAcc, r.a[2] as usize as *const CAggAcc)?,
        69 => {
            let (ag_u64, acc_u64) = (r.a[0], r.a[1]);
            // SAFETY: valid `CAggGen` and `CAggAcc`.
            let (ag, acc, ga) = unsafe {
                let ag = &*(ag_u64 as usize as *const CAggGen);
                (ag, &*(acc_u64 as usize as *const CAggAcc), *ag.agg.add(r.i[0] as usize) as usize as u64)
            };
            if (acc.n & AGGGEN_DONE) != 0 {
                r.out[1] = u64::from((acc.n & AGGGEN_RNULL) != 0);
                if (acc.n & AGGGEN_FILE) == 0 {
                    r.out[0] = acc.v0;
                } else {
                    let rf = ag.results as usize as u64;
                    if s1_exec_q(4, rf, acc.v0 >> 32, acc.v0 & 0xffff_ffff, 0, 3)?[0] != 0 {
                        return Err(SiftError::prereq(
                            "could not seek in the results file of an aggregate",
                            "Check the free space of the temporary tablespace.",
                        ));
                    }
                    let mut n = 0usize;
                    let _ = s1_exec_q(4, rf, (&raw mut n) as usize as u64, size_of::<usize>() as u64, 0, 5)?;
                    let p = s1_exec_q(1, 0, n as u64, 0, 0, 0)?[0];
                    let _ = s1_exec_q(4, rf, p, n as u64, 0, 5)?;
                    r.out[0] = p;
                }
            } else {
                let (val, nl) = eval_final(ag_u64, ga, acc_u64 as usize as *mut CAggAcc, false)?;
                r.out[0] = val;
                r.out[1] = u64::from(nl);
            }
        }
        70 => {
            let (ag_u64, g) = (r.a[0], r.a[1]);
            // SAFETY: valid `CAggGen` and `spec`.
            let (ag, naggs) = unsafe {
                let ag = &*(ag_u64 as usize as *const CAggGen);
                (ag, (*ag.spec).naggs)
            };
            let nsets = s1_exec_6(7, [g, 0, 0, 0, 0, 0], 11, -1)?[0] as usize;
            for j in 0..naggs {
                // SAFETY: `j < naggs`.
                let ga = unsafe { *ag.agg.add(j as usize) };
                if ga.is_null() || !unsafe { (*ga).sorted } {
                    continue;
                }
                let ga_u64 = ga as usize as u64;
                let sort = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 0)?[0];
                let f1 = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 1)?;
                let (has_mode, nsid) = (f1[1] != 0, f1[2] as u32);
                let mut accs = vec![ptr::null_mut::<CAggAcc>(); (nsid as usize).max(1)];
                let mut empty_accs = Vec::<*mut CAggAcc>::new();
                for s in 0..nsets {
                    let si = s1_exec_6(7, [g, s as u64, j as u64, 0, 0, 0], 11, 0)?;
                    let (nk, plain_row, plain_a, cap, off) = ((si[0] & 0xffff_ffff) as u32, (si[0] >> 32) != 0, si[1], si[2], si[3]);
                    if nk == 0 {
                        if plain_row {
                            // SAFETY: `plain_a` is valid `CAggAcc`.
                            let ap = plain_a as usize as *mut CAggAcc;
                            let v1 = unsafe { (*ap).v1 };
                            if v1 != 0 { accs[(v1 - 1) as usize] = ap; } else { empty_accs.push(ap); }
                        }
                        continue;
                    }
                    let mut pos = 0u64;
                    while pos < cap {
                        let nx = s1_exec_6(7, [g, s as u64, pos, off, 0, 0], 11, 1)?;
                        if nx[0] == 0 {
                            break;
                        }
                        let ap = nx[0] as usize as *mut CAggAcc;
                        // SAFETY: `ap` is valid `CAggAcc`.
                        let v1 = unsafe { (*ap).v1 };
                        if v1 != 0 { accs[(v1 - 1) as usize] = ap; } else { empty_accs.push(ap); }
                        pos = nx[1] + 1;
                    }
                }
                for ea in empty_accs {
                    gen_final(ag_u64, ga_u64, ea)?;
                }
                if has_mode {
                    let _ = s1_exec_6(7, [ag_u64, ga_u64, accs.as_mut_ptr() as usize as u64, u64::from(nsid), 0, 0], 21, 0)?;
                } else {
                    gensort_drain(ag_u64, ga_u64, sort, accs.as_ptr(), nsid)?;
                }
                end_inputs(ga_u64)?;
            }
        }
        71 => {
            let (ag, acc, out_a, buf) = (r.a[0], r.a[1] as usize as *const CAggAcc, r.a[2], r.a[3]);
            let (j, first) = (r.i[0] as c_int, r.i[1] != 0);
            // SAFETY: valid `CAggGen` and `ga`.
            let ga = unsafe { *(*(ag as usize as *const CAggGen)).agg.add(j as usize) };
            if unsafe { (*ga).sorted } {
                // SAFETY: `acc` is valid.
                let v1 = unsafe { (*acc).v1 };
                r.out[0] = if v1 != 0 {
                    s1_exec_6(7, [ag, ga as usize as u64, (v1 - 1) as u64, out_a, buf, 0], 17, 0)?[0]
                } else {
                    0
                };
            } else {
                if first {
                    gen_state_put(ag, j, acc, buf)?;
                }
                r.out[0] = 0;
            }
        }
        72 => gen_state_put(r.a[0], r.i[0] as c_int, r.a[1] as usize as *const CAggAcc, r.a[2])?,
        73 => r.out[0] = gen_state_take(r.a[0], r.i[0] as c_int, r.a[1] as usize as *mut CAggAcc, r.a[2] as usize as *const CAggAcc, r.a[3])?,
        74 => {
            let ag_u64 = r.a[0];
            // SAFETY: valid `CAggGen` and `spec`.
            let (ag, spec) = unsafe {
                let ag = &*(ag_u64 as usize as *const CAggGen);
                (ag, &*ag.spec)
            };
            let kb = sort_kb_of(spec)?;
            for j in 0..spec.naggs {
                // SAFETY: `j < spec.naggs`.
                let ga = unsafe { *ag.agg.add(j as usize) };
                if !ga.is_null() && unsafe { (*ga).sorted } {
                    let ga_u64 = ga as usize as u64;
                    let _ = s1_exec_q(7, ag_u64, ga_u64, 0, 0, 20)?;
                    end_inputs(ga_u64)?;
                    begin_inputs(ga_u64, ag.cx as usize as u64, kb)?;
                }
            }
        }
        75 => gen_release(r.a[0])?,
        76 => {
            let ag_u64 = r.a[0];
            // SAFETY: valid `CAggGen`.
            let (res_cx, results_p, cx_u64, spec_p, agg_p) = unsafe {
                let ag = &mut *(ag_u64 as usize as *mut CAggGen);
                let rp = ag.results;
                ag.results = ptr::null_mut();
                (ag.res as usize as u64, rp, ag.cx as usize as u64, ag.spec, ag.agg)
            };
            let _ = s1_exec_q(1, res_cx, 0, 0, 0, 2)?;
            if !results_p.is_null() {
                let _ = s1_exec_q(4, results_p as usize as u64, 0, 0, 0, 1)?;
            }
            gen_release(ag_u64)?;
            // SAFETY: `spec_p` is valid `CSiftAggSpec`.
            let spec = unsafe { &*spec_p };
            let kb = sort_kb_of(spec)?;
            for j in 0..spec.naggs {
                // SAFETY: `j < spec.naggs`.
                let ga = unsafe { *agg_p.add(j as usize) };
                if !ga.is_null() && unsafe { (*ga).sorted } {
                    let ga_u64 = ga as usize as u64;
                    let _ = s1_exec_6(7, [ga_u64, 0, 0, 0, 0, 0], 4, 4)?;
                    begin_inputs(ga_u64, cx_u64, kb)?;
                }
            }
        }
        77 => {
            // SAFETY: valid `CAggGen`.
            unsafe { (*(r.a[0] as usize as *mut CAggGen)).limit = u64::MAX };
        }
        78 => r.out[0] = gen_mem_bytes_impl(r.a[0])?,
        79 => r.out[0] = u64::from(gen_can_spill_impl(r.a[0])?),
        80 => gen_advance(r.a[0], r.a[1], r.a[2] as usize as *mut CAggAcc, r.a[3] as usize as *const u64, r.a[4] as usize as *const bool)?,
        81 => gen_keep_result(r.a[0], r.a[1], r.a[2] as usize as *mut CAggAcc, r.a[3], r.i[0] != 0)?,
        82 => r.out[0] = gensort_begin(r.a[0], r.a[1], r.i[0] as c_int)?,
        83 => gensort_put_weighted(r.a[0], r.a[1] as u32, r.a[2] as usize as *const u64, r.a[3] as usize as *const bool, r.i[0])?,
        84 => {
            let sort = s1_exec_6(7, [r.a[1], 0, 0, 0, 0, 0], 4, 0)?[0];
            gensort_drain(r.a[0], r.a[1], sort, r.a[2] as usize as *const *mut CAggAcc, r.i[0] as u32)?;
        }
        85 => gensort_each(r.a[0], r.a[1], r.a[2])?,
        86 => r.out[0] = gen_attr_step(r.a[0], r.a[1] as usize as *mut u64)?,
        _ => {
            return Err(SiftError::InvalidParam {
                msg: format!("s1_gen: unknown entry {entry}"),
            });
        }
    }
    Ok(())
}
