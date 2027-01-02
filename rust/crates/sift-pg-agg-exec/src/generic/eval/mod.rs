use crate::abi::agg::CSiftHugeBytes;
use crate::abi::pg_leaves::c_try;
use crate::abi::pg_leaves::p_u64;
use crate::abi::pg_sys::BufFileWrite;
use crate::abi::spec::{CSiftAggCall, CSiftAggSpec, SIFT_AGG_MAX_DCOLS};
use crate::consts::{AGGGEN_INIT, AGGGEN_NULL};
use crate::generic::agg::{gen_carries_value, gen_sort_share_kb, gen_tmp_reset_thresh, gen_unbounded_builtin};
use crate::generic::exports::{gen_agg_new, gen_attr_step};
use crate::host::{gensort_begin, gensort_drain, gensort_end, gensort_put_weighted};
use sift_abi::acc::Acc;
use sift_pg_sys::pg::BufFileTell;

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
const WHY_UNBOUNDED: &CStr = c"its state grows with the rows of a group, and a record of the workers carries one state";
const WHY_NO_COMBINE: &CStr = c"its partial states cannot be carried and combined";
const WHY_UNSAFE: &CStr = c"a function of it is not parallel safe";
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
    pub(super) spec: *const CSiftAggSpec,
    pub cx: *mut c_void,
    pub r#as: *mut c_void,
    pub(super) slot: *mut c_void,
    pub(super) natts: c_int,
    pub tmp: *mut c_void,
    pub(super) res: *mut c_void,
    pub(super) results: *mut c_void,
    pub agg: *mut *mut CAggGenAggHead,
    pub limit: u64,
    pub sorted: bool,
    pub(super) nested_bytes: core::cell::Cell<u64>,
    pub(super) last_direct: core::cell::Cell<u64>,
    pub(super) mem_checks: core::cell::Cell<u32>,
}
impl CAggGen {
    pub fn spec(&self) -> &CSiftAggSpec {
        // SAFETY: the executor keeps the spec and one call slot per aggregate until teardown.
        unsafe { &*self.spec }
    }

    pub fn calls(&self) -> &[*mut CAggGenAggHead] {
        unsafe { sift_pg_base::guard::opt_slice(self.agg, self.spec().calls.len()) }
    }
}
#[inline]
fn is_gen_call(a: &CSiftAggCall) -> bool {
    a.kind == SAGG_GEN_PG || a.kind == SAGG_OSA
}
pub fn spec_has_gen(spec: &CSiftAggSpec) -> bool {
    for j in 0..spec.calls.len() {
        if is_gen_call(&spec.calls[j]) {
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
    Ok(!tree_has_any_tag(e, &[TAG_PARAM, TAG_AGGREF, TAG_WINDOWFUNC])?)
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
fn init_acc(ag: &mut CAggGen, ga: *mut c_void, a: &mut Acc) -> Result<(), SiftError> {
    let f4 = crate::host::s1_aggregate_properties(ga)?;
    let initnull = ((f4.1 >> 32) & 1) != 0;
    let strict = (f4.3 & 1) != 0;
    a.n = AGGGEN_INIT;
    if initnull {
        a.n |= AGGGEN_NULL | if strict { AGGGEN_NOVAL } else { 0 };
    } else {
        let initval = crate::host::s1_aggregate_transition_state(ga)?.2;
        a.v0 = crate::host::s1_copy_transition_value(ptr::from_mut(ag).cast(), ga, initval)?;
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
    let sort = crate::abi::pg_leaves::u64_p::<c_void>(gensort_begin(ga as usize as u64, cx as usize as u64, kb)?);
    let _ = crate::host::s1_open_mode_table(ga, sort, cx as usize as u64, kb as u32 as u64)?;
    Ok(())
}
macro_rules! ensure_acc_init_and_strict {
    ($ag:expr, $ga:expr, $acc:expr, $bit:expr) => {{
        if ($acc.n & AGGGEN_INIT) == 0 {
            init_acc($ag, $ga, $acc)?;
        }
        ($acc.n, (crate::host::s1_aggregate_properties($ga)?.3 & $bit) != 0)
    }};
}
macro_rules! copy_first_trans_val {
    ($ag:expr, $ga:expr, $acc:expr, $f:expr, $val:expr) => {{
        $acc.v0 = crate::host::s1_copy_transition_value(ptr::from_mut($ag).cast(), $ga, $val)?;
        $acc.n = $f & !(AGGGEN_NOVAL | AGGGEN_NULL);
        return Ok(());
    }};
}
pub unsafe fn gen_advance(
    ag: &mut CAggGen,
    ga: *mut c_void,
    acc: &mut Acc,
    args: *const u64,
    nulls: *const bool,
) -> Result<(), SiftError> {
    unsafe {
        let gah = &*ga.cast::<CAggGenAggHead>();
        let (f, strict) = ensure_acc_init_and_strict!(ag, ga, acc, 1);
        let ntrans = gah.ntrans as usize;
        if strict {
            for k in 0..ntrans {
                if *nulls.add(k) {
                    return Ok(());
                }
            }
            if (f & AGGGEN_NOVAL) != 0 {
                copy_first_trans_val!(ag, ga, acc, f, *args);
            }
            if (f & AGGGEN_NULL) != 0 {
                return Ok(());
            }
        }
        for k in 0..ntrans {
            let (av, an) = (*args.add(k), *nulls.add(k));
            let _ = crate::host::s1_set_transition_argument(
                ptr::from_mut(ag).cast(),
                ga,
                (k + 1) as u64,
                av,
                u64::from(an),
            )?;
        }
        let _ = crate::host::s1_call_transition(ptr::from_mut(ag).cast(), ga, p_u64(ptr::from_mut(acc)), f as u64)?;
        Ok(())
    }
}
pub fn gen_combine(ag: &mut CAggGen, j: c_int, da: &mut Acc, sa: &Acc) -> Result<(), SiftError> {
    let ga = unsafe { (*ag.agg.add(j as usize)).cast::<c_void>() };
    if (sa.n & AGGGEN_INIT) == 0 {
        return Ok(());
    }
    let (f, comb_strict) = ensure_acc_init_and_strict!(ag, ga, da, 2);
    if (sa.n & AGGGEN_NULL) != 0 && comb_strict {
        return Ok(());
    }
    if comb_strict && (f & AGGGEN_NULL) != 0 {
        copy_first_trans_val!(ag, ga, da, f, sa.v0);
    }
    let _ = crate::host::s1_call_combine(
        ptr::from_mut(ag).cast(),
        ga,
        p_u64(ptr::from_mut(da)),
        sa.v0,
        u64::from((sa.n & AGGGEN_NULL) != 0),
        f as u64,
    )?;
    Ok(())
}
fn eval_final(ag: &mut CAggGen, ga: *mut c_void, acc: &mut Acc, switch_tmp: bool) -> Result<(u64, bool), SiftError> {
    if (acc.n & AGGGEN_INIT) == 0 {
        init_acc(ag, ga, acc)?;
    }
    let st = crate::host::s1_begin_final_call(ptr::from_mut(ag).cast(), ga, p_u64(ptr::from_mut(acc)))?;
    if st.2 == 0 {
        return Ok((st.0, st.1 != 0));
    }
    let nfinal = (st.0 & 0xffff) as usize;
    let fstrict = ((st.0 >> 32) & 1) != 0;
    let mut anynull = st.1 != 0;
    for i in 1..nfinal {
        if crate::host::s1_set_final_argument(ptr::from_mut(ag).cast(), ga, i as u64)? != 0 {
            anynull = true;
        }
    }
    if fstrict && anynull {
        return Ok((0, true));
    }
    let out =
        crate::host::s1_call_final(ptr::from_mut(ag).cast(), ga, p_u64(ptr::from_mut(acc)), u64::from(switch_tmp))?;
    Ok((out.0, out.1 != 0))
}
pub unsafe fn gen_keep_result(
    ag: &mut CAggGen,
    ga: *mut c_void,
    acc: &mut Acc,
    mut value: u64,
    isnull: bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut to_file = false;
        let f4 = crate::host::s1_aggregate_properties(ga)?.1;
        let rbyval = (f4 & 1) != 0;
        let rlen = ((f4 >> 16) & 0xffff) as u16 as i16;
        if !isnull && !rbyval {
            let (cx, tmp, res_cx, limit) = (ag.cx, ag.tmp, ag.res, ag.limit);
            let sz = crate::host::s1_datum_size(value, 0, i64::from(rlen as u16 as u64 as i16))?;
            let used = crate::host::s1_allocated(res_cx, 1)?;
            to_file = limit != u64::MAX && (used >= limit || sz > limit - used);
            let dst_cx = if to_file { crate::host::s1_tuple_memory(tmp) } else { res_cx };
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(dst_cx.cast());
            if to_file {
                let exp = rlen == -1 && crate::host::s1_expanded(crate::abi::pg_leaves::u64_p(value))? != 0;
                let flat = if exp {
                    crate::host::s1_copy_datum(value, 0, i64::from(rlen as u16 as u64 as i16))?
                } else {
                    value
                };
                let n = crate::host::s1_datum_size(flat, 0, i64::from(rlen as u16 as u64 as i16))? as usize;
                let mut rf = ag.results;
                if rf.is_null() {
                    {
                        let _mcxt2 = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
                        rf = crate::host::s1_spill_create()?;
                    }
                    ag.results = rf;
                }
                let (mut part, mut offset) = (0i32, 0i64);
                c_try(|| BufFileTell(rf.cast(), &raw mut part, &raw mut offset))?;
                c_try(|| BufFileWrite(rf.cast(), (&raw const n).cast(), size_of::<usize>()))?;
                c_try(|| BufFileWrite(rf.cast(), crate::abi::pg_leaves::u64_p(flat), n))?;
                if exp {
                    let _ = crate::host::s1_free(crate::abi::pg_leaves::u64_p(flat))?;
                }
                value = ((part as u64) << 32) | (offset as u64 & 0xffff_ffff);
            } else {
                value = crate::host::s1_copy_datum(
                    value,
                    i64::from(u64::from(rbyval) != 0),
                    i64::from(rlen as u16 as u64 as i16),
                )?;
            }
        }
        acc.v0 = value;
        acc.n = AGGGEN_DONE | if isnull { AGGGEN_RNULL } else { 0 } | if to_file { AGGGEN_FILE } else { 0 };
        Ok(())
    }
}
pub unsafe fn gen_final(ag: &mut CAggGen, ga: *mut c_void, acc: &mut Acc) -> Result<(), SiftError> {
    let (res, isnull) = eval_final(ag, ga, acc, true)?;
    unsafe {
        gen_keep_result(ag, ga, acc, res, isnull)?;
    }
    acc.n |= AGGGEN_INIT;
    crate::host::s1_reset_expression_context(ag.tmp)?;
    Ok(())
}
pub fn gen_state_put(ag: &mut CAggGen, j: c_int, acc: &Acc, buf: &mut CSiftHugeBytes) -> Result<(), SiftError> {
    if gen_carries_value(acc.n) {
        let ga = unsafe { *ag.agg.add(j as usize) };
        crate::host::s1_serialize_state(ptr::from_mut(ag).cast(), ga.cast(), acc.v0, p_u64(ptr::from_mut(buf)))?;
    }
    Ok(())
}
pub unsafe fn gen_state_take(
    ag: &mut CAggGen,
    j: c_int,
    dst: &mut Acc,
    src: &Acc,
    tail: *const c_char,
) -> Result<*const c_char, SiftError> {
    unsafe {
        let ga = *ag.agg.add(j as usize);
        let mut s = *src;
        let mut at = p_u64(tail);
        if (*ga).sorted {
            if s.v1 != 0 {
                at = crate::host::s1_take_ordered_state(
                    ptr::from_mut(ag).cast(),
                    ga.cast(),
                    p_u64(ptr::from_mut(dst)),
                    at,
                )?;
            }
        } else {
            if gen_carries_value(s.n) {
                (s.v0, at) = crate::host::s1_deserialize_state(ptr::from_mut(ag).cast(), ga.cast(), at)?;
            }
            gen_combine(ag, j, dst, &s)?;
            crate::host::s1_reset_expression_context(ag.tmp)?;
        }
        Ok(crate::abi::pg_leaves::u64_p(at))
    }
}
pub fn gen_release(ag: &mut CAggGen) -> Result<(), SiftError> {
    ag.mem_checks.set(0);
    for &ga in ag.calls() {
        if !ga.is_null() {
            crate::host::s1_osa_release(ga.cast())?;
        }
    }
    Ok(())
}
pub mod entries;
