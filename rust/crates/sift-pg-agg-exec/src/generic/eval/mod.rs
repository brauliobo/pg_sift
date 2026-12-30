use crate::abi::pg_leaves::void_ptr;
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec, SIFT_AGG_MAX_DCOLS};
use crate::consts::{AGGGEN_INIT, AGGGEN_NULL};
use crate::generic::agg::{
    gen_carries_value, gen_fits, gen_sort_share_kb, gen_tmp_reset_thresh, gen_unbounded_builtin,
};
use crate::generic::exports::{gen_agg_new, gen_attr_step, gen_can_spill_impl, gen_mem_bytes_impl};
use crate::host::{gensort_begin, gensort_drain, gensort_each, gensort_end, gensort_put_weighted};

pub use crate::shared::plan::consts::TAG_VAR;
use crate::shared::plan::consts::{TAG_AGGREF, TAG_PARAM, TAG_PHV, TAG_WINDOWFUNC};
use crate::shared::plan::s1::S1Io;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_GEN_PG, SAGG_OSA};
use sift_abi::pg::INT4OID;
use sift_host::SiftError;
use sift_pg_core::sys::crt::host_cb as native_ast;
use sift_pg_core::sys::crt::host_cb::pg_children_iter;
const AGGGEN_NOVAL: i64 = 4;
const AGGGEN_DONE: i64 = 8;
const AGGGEN_RNULL: i64 = 16;
const AGGGEN_FILE: i64 = 32;
const AGGGEN_MAX_COLS: usize = SIFT_AGG_MAX_DCOLS + 1;
const FUNC_MAX_ARGS: usize = 100;
use sift_abi::pg::RECORDARRAYOID;
use sift_pg_base::abi::consts::AGGKIND_NORMAL;
pub use sift_pg_base::abi::consts::INTERNALOID;
use sift_pg_base::abi::consts::RECORDOID;
const WHY_DISTINCT: &CStr = c"DISTINCT keeps the values of a group in one sort or set";
const WHY_ORDER: &CStr = c"the ORDER BY of its inputs keeps the values of a group in one sort";
const WHY_UNBOUNDED: &CStr =
    c"its state grows with the rows of a group, and a record of the workers carries one state";
const WHY_NO_COMBINE: &CStr = c"its partial states cannot be carried and combined";
const WHY_UNSAFE: &CStr = c"a function of it is not parallel safe";
/// C-ABI mirror of `AggAcc` (`src/agg/accumulator.h`).
pub use sift_pg_base::abi::sift_types::CAggAcc;
/// C-ABI mirror of `AggGenCol` (`src/agg/ag/ag.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CAggGenCol {
    pub att: c_int,
    pub vec: c_int,
    pub typid: u32,
    pub scale: c_int,
}
/// C-ABI mirror of `AggGenArg` (`src/agg/ag/ag.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggGenArg {
    pub varies: bool,
    pub col: c_int,
    pub expr: *mut c_void,
    pub nvars: c_int,
    pub var: *mut c_int,
    pub typid: u32,
    pub knull: bool,
    pub k: u64,
}
/// C-ABI prefix mirror of `AggGenAgg` (`src/agg/ag/ag.h`) up through `cx`.
#[repr(C)]
#[derive(Debug)]
pub struct CAggGenAggHead {
    pub j: c_int,
    pub spec: *const CSiftAggCall,
    pub r#ref: *mut c_void,
    pub nargs: c_int,
    pub ntrans: c_int,
    pub arg: *mut CAggGenArg,
    pub ncols: c_int,
    pub col: [CAggGenCol; AGGGEN_MAX_COLS],
    pub ordered: bool,
    pub hyp: bool,
    pub distinct: bool,
    pub sorted: bool,
    pub hll_vec: bool,
    pub cx: *mut c_void,
}
/// C-ABI mirror of `AggGen` (`src/agg/ag/ag.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CAggGen {
    pub spec: *const CSiftAggSpec,
    pub cx: *mut c_void,
    pub r#as: *mut c_void,
    pub slot: *mut c_void,
    pub natts: c_int,
    pub tmp: *mut c_void,
    pub res: *mut c_void,
    pub results: *mut c_void,
    pub agg: *mut *mut CAggGenAggHead,
    pub limit: u64,
    pub sorted: bool,
    pub nested_bytes: u64,
    pub last_direct: u64,
    pub mem_checks: u32,
}
#[inline]
fn is_gen_call(a: &CSiftAggCall) -> bool {
    a.kind == SAGG_GEN_PG || a.kind == SAGG_OSA
}
pub fn agg_xvec(spec: &CSiftAggSpec, j: usize) -> c_int {
    let mut at = 2 * spec.naggs;
    for i in 0..j {
        at += unsafe { (*spec.agg.add(i)).nxcols };
    }
    at
}
fn spec_has_gen(spec: &CSiftAggSpec) -> bool {
    for j in 0..(spec.naggs.max(0) as usize) {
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
        if tags.contains(&native_ast::tag(n as *const _)) {
            return Ok(true);
        }
        for ch in pg_children_iter(n, 0, 0, false)? {
            stack.push(ch);
        }
    }
    Ok(false)
}
fn stable_arg(e: u64) -> Result<bool, SiftError> {
    if (native_ast::volatile(e as *const _)? != 0)
        || (native_ast::subplans(e as *const _)? != 0)
        || crate::host::s1_ast_volatile(e)? != 0
    {
        return Ok(false);
    }
    Ok(!tree_has_any_tag(
        e,
        &[TAG_PARAM, TAG_AGGREF, TAG_WINDOWFUNC],
    )?)
}
fn sort_kb_of(spec: &CSiftAggSpec) -> Result<c_int, SiftError> {
    let genref = (spec.genref).cast::<sift_abi::PgList>();
    let n = native_ast::length(genref.cast_const()) as i64;
    let mut s: c_int = 0;
    for i in 0..n {
        let fl = native_ast::agg_flags((native_ast::nth(genref.cast_const(), i)) as *const _);
        if fl & 0xff != AGGKIND_NORMAL || ((fl >> 10) & 1) != 0 || ((fl >> 11) & 1) != 0 {
            s += 1;
        }
    }
    let wm = crate::host::s1_memory_settings()?.3 as i32;
    Ok(gen_sort_share_kb(wm, s))
}
pub fn anon_rec(ty: u32) -> Result<bool, SiftError> {
    let b = native_ast::base_type(u32::from(ty))? as u32;
    if b == RECORDOID || b == RECORDARRAYOID {
        return Ok(true);
    }
    let e = native_ast::element_type(u32::from(b))? as u32;
    Ok(e != 0 && (native_ast::base_type(u32::from(e))? as u32) == RECORDOID)
}
fn init_acc(ag: *mut c_void, ga: *mut c_void, acc: *mut CAggAcc) -> Result<(), SiftError> {
    let f4 = crate::host::s1_aggregate_properties(ga)?;
    let initnull = ((f4.1 >> 32) & 1) != 0;
    let strict = (f4.3 & 1) != 0;
    let a = unsafe { &mut *acc };
    a.n = AGGGEN_INIT;
    if initnull {
        a.n |= AGGGEN_NULL | if strict { AGGGEN_NOVAL } else { 0 };
    } else {
        let initval = crate::host::s1_aggregate_transition_state(ga)?.2;
        a.v0 = crate::host::s1_copy_transition_value(ag, ga, initval)?;
    }
    Ok(())
}
fn end_inputs(ga: *mut c_void) -> Result<(), SiftError> {
    let sort = crate::host::s1_aggregate_properties(ga)?.0;
    if sort != 0 {
        gensort_end(sort)?;
    }
    let _ = crate::host::s1_reset_mode_table(ga)?;
    Ok(())
}
fn begin_inputs(ga: *mut c_void, cx: *mut c_void, kb: c_int) -> Result<(), SiftError> {
    let sort = crate::abi::pg_leaves::u64_p::<c_void>(gensort_begin(
        ga as usize as u64,
        cx as usize as u64,
        kb,
    )?);
    let _ = crate::host::s1_open_mode_table(ga, sort, cx as usize as u64, kb as u32 as u64)?;
    Ok(())
}
pub fn gen_advance(
    ag: *mut c_void,
    ga: *mut c_void,
    acc: *mut CAggAcc,
    args: *const u64,
    nulls: *const bool,
) -> Result<(), SiftError> {
    unsafe {
        let (a, gah) = (&mut *acc, &*ga.cast::<CAggGenAggHead>());
        if (a.n & AGGGEN_INIT) == 0 {
            init_acc(ag, ga, acc)?;
        }
        let f = a.n;
        let strict = (crate::host::s1_aggregate_properties(ga)?.3 & 1) != 0;
        let ntrans = gah.ntrans as usize;
        if strict {
            for k in 0..ntrans {
                if *nulls.add(k) {
                    return Ok(());
                }
            }
            if (f & AGGGEN_NOVAL) != 0 {
                a.v0 = crate::host::s1_copy_transition_value(ag, ga, *args)?;
                a.n = f & !(AGGGEN_NOVAL | AGGGEN_NULL);
                return Ok(());
            }
            if (f & AGGGEN_NULL) != 0 {
                return Ok(());
            }
        }
        for k in 0..ntrans {
            let (av, an) = (*args.add(k), *nulls.add(k));
            let _ =
                crate::host::s1_set_transition_argument(ag, ga, (k + 1) as u64, av, u64::from(an))?;
        }
        let _ = crate::host::s1_call_transition(
            ag,
            ga,
            (acc.cast::<c_void>()) as usize as u64,
            f as u64,
        )?;
        Ok(())
    }
}
pub fn gen_combine(
    ag: *mut c_void,
    j: c_int,
    d: *mut CAggAcc,
    s: *const CAggAcc,
) -> Result<(), SiftError> {
    let (da, sa, ga) = unsafe {
        let ag = &*ag.cast::<CAggGen>();
        (&mut *d, &*s, (*ag.agg.add(j as usize)).cast::<c_void>())
    };
    if (sa.n & AGGGEN_INIT) == 0 {
        return Ok(());
    }
    if (da.n & AGGGEN_INIT) == 0 {
        init_acc(ag, ga, d)?;
    }
    let f = da.n;
    let comb_strict = (crate::host::s1_aggregate_properties(ga)?.3 & 2) != 0;
    if (sa.n & AGGGEN_NULL) != 0 && comb_strict {
        return Ok(());
    }
    if comb_strict && (f & AGGGEN_NULL) != 0 {
        da.v0 = crate::host::s1_copy_transition_value(ag, ga, sa.v0)?;
        da.n = f & !(AGGGEN_NULL | AGGGEN_NOVAL);
        return Ok(());
    }
    let _ = crate::host::s1_call_combine(
        ag,
        ga,
        (d.cast::<c_void>()) as usize as u64,
        sa.v0,
        u64::from((sa.n & AGGGEN_NULL) != 0),
        f as u64,
    )?;
    Ok(())
}
fn eval_final(
    ag: *mut c_void,
    ga: *mut c_void,
    acc: *mut CAggAcc,
    switch_tmp: bool,
) -> Result<(u64, bool), SiftError> {
    if (unsafe { (*acc).n } & AGGGEN_INIT) == 0 {
        init_acc(ag, ga, acc)?;
    }
    let st = crate::host::s1_begin_final_call(ag, ga, (acc.cast::<c_void>()) as usize as u64)?;
    if st.2 == 0 {
        return Ok((st.0, st.1 != 0));
    }
    let nfinal = (st.0 & 0xffff) as usize;
    let fstrict = ((st.0 >> 32) & 1) != 0;
    let mut anynull = st.1 != 0;
    for i in 1..nfinal {
        if crate::host::s1_set_final_argument(ag, ga, i as u64)? != 0 {
            anynull = true;
        }
    }
    if fstrict && anynull {
        return Ok((0, true));
    }
    let out = crate::host::s1_call_final(
        ag,
        ga,
        (acc.cast::<c_void>()) as usize as u64,
        u64::from(switch_tmp),
    )?;
    Ok((out.0, out.1 != 0))
}
pub fn gen_keep_result(
    ag: *mut c_void,
    ga: *mut c_void,
    acc: *mut CAggAcc,
    mut value: u64,
    isnull: bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut to_file = false;
        let f4 = crate::host::s1_aggregate_properties(ga)?.1;
        let rbyval = (f4 & 1) != 0;
        let rlen = ((f4 >> 16) & 0xffff) as u16 as i16;
        if !isnull && !rbyval {
            let ag = &mut *ag.cast::<CAggGen>();
            let (cx, tmp, res_cx, limit) = (ag.cx, ag.tmp, ag.res, ag.limit);
            let sz = crate::host::s1_datum_size(value, 0, i64::from(rlen as u16 as u64 as i16))?;
            let used = crate::host::s1_allocated(res_cx, 1)?;
            to_file = limit != u64::MAX && (used >= limit || sz > limit - used);
            let dst_cx = if to_file {
                crate::host::s1_tuple_memory(tmp)
            } else {
                res_cx
            };
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(dst_cx.cast());
            if to_file {
                let exp = rlen == -1
                    && crate::host::s1_expanded(crate::abi::pg_leaves::u64_p(value))? != 0;
                let flat = if exp {
                    crate::host::s1_copy_datum(value, 0, i64::from(rlen as u16 as u64 as i16))?
                } else {
                    value
                };
                let n = crate::host::s1_datum_size(flat, 0, i64::from(rlen as u16 as u64 as i16))?
                    as usize;
                let mut rf = ag.results;
                if rf.is_null() {
                    {
                        let _mcxt2 = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
                        rf = crate::host::s1_spill_create()?;
                    }
                    ag.results = rf;
                }
                let pos = crate::host::s1_spill_tell(rf)?;
                let _ = crate::host::s1_spill_write(
                    rf,
                    void_ptr(&raw const n),
                    size_of::<usize>() as u64,
                )?;
                let _ =
                    crate::host::s1_spill_write(rf, crate::abi::pg_leaves::u64_p(flat), n as u64)?;
                if exp {
                    let _ = crate::host::s1_free(crate::abi::pg_leaves::u64_p(flat))?;
                }
                value = (pos.0 << 32) | (pos.1 & 0xffff_ffff);
            } else {
                value = crate::host::s1_copy_datum(
                    value,
                    i64::from(u64::from(rbyval) != 0),
                    i64::from(rlen as u16 as u64 as i16),
                )?;
            }
        }
        let a = &mut *acc;
        a.v0 = value;
        a.n = AGGGEN_DONE
            | if isnull { AGGGEN_RNULL } else { 0 }
            | if to_file { AGGGEN_FILE } else { 0 };
        Ok(())
    }
}
pub fn gen_final(ag: *mut c_void, ga: *mut c_void, acc: *mut CAggAcc) -> Result<(), SiftError> {
    let (res, isnull) = eval_final(ag, ga, acc, true)?;
    gen_keep_result(ag, ga, acc, res, isnull)?;
    unsafe {
        (*acc).n |= AGGGEN_INIT;
        let tmp = (*ag.cast::<CAggGen>()).tmp;
        let _ = crate::host::s1_reset_expression_context(tmp)?;
    }
    Ok(())
}
fn gen_state_put(
    ag: *mut c_void,
    j: c_int,
    acc: *const CAggAcc,
    buf: u64,
) -> Result<(), SiftError> {
    let (a, ga) = unsafe {
        let ag = &*ag.cast::<CAggGen>();
        (&*acc, (*ag.agg.add(j as usize)).cast::<c_void>())
    };
    if !gen_carries_value(a.n) {
        return Ok(());
    }
    let _ = crate::host::s1_serialize_state(ag, ga, a.v0, buf)?;
    Ok(())
}
fn gen_state_take(
    ag_u64: *mut c_void,
    j: c_int,
    dst: *mut CAggAcc,
    src: *const CAggAcc,
    mut tail: u64,
) -> Result<u64, SiftError> {
    unsafe {
        let (ag, ga, mut s) = {
            let ag = &*ag_u64.cast::<CAggGen>();
            (ag, *ag.agg.add(j as usize), *src)
        };
        let ga_u64 = ga.cast::<c_void>();
        if (*ga).sorted {
            return Ok(if s.v1 != 0 {
                crate::host::s1_take_ordered_state(
                    ag_u64,
                    ga_u64,
                    (dst.cast::<c_void>()) as usize as u64,
                    tail,
                )?
            } else {
                tail
            });
        }
        if gen_carries_value(s.n) {
            let out = crate::host::s1_deserialize_state(ag_u64, ga_u64, tail)?;
            s.v0 = out.0;
            tail = out.1;
        }
        gen_combine(ag_u64, j, dst, &s)?;
        let _ = crate::host::s1_reset_expression_context(ag.tmp.cast())?;
        Ok(tail)
    }
}
fn gen_release(ag: *mut c_void) -> Result<(), SiftError> {
    unsafe {
        let (ag, naggs) = {
            let ag = &mut *ag.cast::<CAggGen>();
            let n = (*ag.spec).naggs;
            (ag, n)
        };
        ag.mem_checks = 0;
        for j in 0..naggs {
            let ga = (*ag.agg.add(j as usize)).cast::<c_void>();
            if !ga.is_null() {
                let _ = crate::host::s1_osa_release(ga)?;
            }
        }
        Ok(())
    }
}
pub mod entries;
