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
use super::gen_exports::{gen_agg_new, gen_attr_step, gen_can_spill_impl, gen_mem_bytes_impl};

pub(super) use crate::agg_core::consts::{PVC_RECURSE_PLACEHOLDERS, TAG_VAR};
use crate::agg_core::consts::{TAG_AGGREF, TAG_PARAM, TAG_PHV, TAG_WINDOWFUNC};
use crate::agg_core::exec::consts::{AGGGEN_INIT, AGGGEN_NULL};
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
    if pg_bool(8, e, 0, 0)? || pg_bool(8, e, 0, 2)? || s1_ast_q(16, e, 0, 0, 0, 3)?[0] != 0 {
        return Ok(false);
    }
    Ok(!tree_has_any_tag(
        e,
        &[TAG_PARAM, TAG_AGGREF, TAG_WINDOWFUNC],
    )?)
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

pub(crate) fn gen_combine(
    ag: u64,
    j: c_int,
    d: *mut CAggAcc,
    s: *const CAggAcc,
) -> Result<(), SiftError> {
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
        [
            ag,
            ga,
            d as usize as u64,
            sa.v0,
            u64::from((sa.n & AGGGEN_NULL) != 0),
            f as u64,
        ],
        8,
        3,
    )?;
    Ok(())
}

fn eval_final(
    ag: u64,
    ga: u64,
    acc: *mut CAggAcc,
    switch_tmp: bool,
) -> Result<(u64, bool), SiftError> {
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
    let out = s1_exec_6(
        7,
        [ag, ga, acc as usize as u64, 0, u64::from(switch_tmp), 0],
        9,
        2,
    )?;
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
        let (cx, tmp, res_cx, limit) = (
            ag.cx as usize as u64,
            ag.tmp as usize as u64,
            ag.res as usize as u64,
            ag.limit,
        );
        let sz = s1_exec_q(3, value, 0, rlen as u16 as u64, 0, 9)?[0];
        let used = s1_exec_q(1, res_cx, 1, 0, 0, 8)?[0];
        to_file = limit != u64::MAX && (used >= limit || sz > limit - used);
        let dst_cx = if to_file {
            s1_exec_q(3, tmp, 0, 0, 0, 11)?[0]
        } else {
            res_cx
        };
        let old = s1_exec_q(1, dst_cx, 0, 0, 0, 7)?[0];
        if to_file {
            let exp = rlen == -1 && s1_exec_q(7, value, 0, 0, 0, 16)?[0] != 0;
            let flat = if exp {
                s1_exec_q(3, value, 0, rlen as u16 as u64, 0, 8)?[0]
            } else {
                value
            };
            let n = s1_exec_q(3, flat, 0, rlen as u16 as u64, 0, 9)?[0] as usize;
            let mut rf = ag.results as usize as u64;
            if rf == 0 {
                let o2 = s1_exec_q(1, cx, 0, 0, 0, 7)?[0];
                rf = s1_exec_q(4, 0, 0, 0, 0, 0)?[0];
                let _ = s1_exec_q(1, o2, 0, 0, 0, 7)?;
                ag.results = rf as usize as *mut c_void;
            }
            let pos = s1_exec_q(4, rf, 0, 0, 0, 2)?;
            let _ = s1_exec_q(
                4,
                rf,
                (&raw const n) as usize as u64,
                size_of::<usize>() as u64,
                0,
                4,
            )?;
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
    a.n =
        AGGGEN_DONE | if isnull { AGGGEN_RNULL } else { 0 } | if to_file { AGGGEN_FILE } else { 0 };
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

fn gen_state_take(
    ag_u64: u64,
    j: c_int,
    dst: *mut CAggAcc,
    src: *const CAggAcc,
    mut tail: u64,
) -> Result<u64, SiftError> {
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

mod dispatch;
pub(crate) use dispatch::dispatch;
