use super::*;
use core::ffi::c_char;
use core::ptr;
use sift_abi::ffi::{CRelFileLocator, CSiftConnStamp};
use sift_abi::handles::SiftAggInput;
use sift_abi::{HostRel, HostSnap, PgCustomScanState, PgExplainState, PgList, PgTupleDesc};
use sift_pg_agg_abi::acc::CSiftHugeBytes;
use sift_pg_agg_abi::core_periodic::CSiftAggRangeSet;
use sift_pg_base::guard::call_host;
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_sys::pg::{Node, Param, ParamListInfoData, PlanState, PlannerInfo, SortSupportData, Var};

#[derive(Debug)]
pub enum SerializeOut<'a> {
    Into(&'a mut CSiftHugeBytes),
    Alloc,
}

#[derive(Debug)]
pub enum LocatorOp<'a> {
    Info,
    Unchanged(&'a HostRel, &'a CSiftConnStamp, &'a HostSnap),
    Take(&'a HostRel, &'a mut CSiftConnStamp, &'a HostSnap),
}

#[derive(Debug)]
pub enum DeparseContext<'a> {
    Plan(&'a PgExplainState, &'a PgCustomScanState, PgListRef<'a, Node>),
    Relation(&'a PgExplainState, &'a HostRel),
    Oid(&'a PgExplainState, u32),
}

#[derive(Debug)]
pub enum RewriteSrc<'a> {
    None,
    Index(Option<&'a HostRel>),
    Params(Option<PgRef<'a, ParamListInfoData>>),
}

pub fn numeric_datum(digits: &[u16], weight: u32, sign: u32, scale: u32) -> Result<u64, SiftError> {
    if digits.len() > 21 {
        return Err(SiftError::invariant("numeric digit count exceeds wire buffer"));
    }
    let mut val = 0u64;
    let len = digits.len() as i32;
    unsafe {
        host_result!(sift_ca_numeric(
            digits.as_ptr().cast_mut().cast(),
            len,
            &raw mut val,
            len as u32,
            weight,
            sign,
            scale
        ))?;
    }
    Ok(val)
}

pub fn raw_size(mut val: u64) -> Result<u64, SiftError> {
    unsafe { host_result!(sift_ca_raw_size(&raw mut val))? };
    Ok(val)
}

pub fn detoast_text(val: u64) -> Result<(Ptr, u32), SiftError> {
    let (mut ptr, mut len) = (NULL, 0u32);
    unsafe { host_result!(sift_ca_text(&raw mut ptr, val, &raw mut len))? };
    Ok((ptr, len))
}

#[derive(Default, Debug)]
pub struct Type {
    pub flag0: bool,
    pub flag1: bool,
    pub flag2: bool,
    pub index0: i32,
    pub oid1: u32,
    pub oid2: u32,
    pub oid3: u32,
}

pub fn type_info(
    mut typid: u32,
    init: Option<(&mut [sift_pg_sys::pg::FmgrInfo; 3], McxtRef<'_>)>,
) -> Result<Type, SiftError> {
    let (arg0, arg1) = match init {
        Some((finfos, cx)) => (finfos.as_mut_ptr().cast(), cx.as_ptr().cast()),
        None => (NULL, NULL),
    };
    let mut a = Type::default();
    let mut size = 0;
    call_host(|err| unsafe {
        sift_ca_type(
            &raw mut a.flag0,
            &raw mut a.flag1,
            &raw mut a.flag2,
            arg0.cast(),
            arg1.cast(),
            &raw mut a.index0,
            &raw mut size,
            &raw mut typid,
            &raw mut a.oid1,
            &raw mut a.oid2,
            &raw mut a.oid3,
            err,
        )
    })?;
    Ok(a)
}

pub fn column_op(oid0: u32, oid1: u32, oid2: u32, oid3: u32, oid4: u32, oid5: u32) -> Result<Column, SiftError> {
    Column { oid0, oid1, oid2, oid3, oid4, oid5, ..Default::default() }.run()
}

pub fn image_hash(byval: bool, len: i32, mut val: u64, seed: u32) -> Result<u64, SiftError> {
    unsafe { host_result!(sift_ca_image_hash(byval, len, &raw mut val, seed))? };
    Ok(val)
}

pub fn image_eq(byval: bool, len: i32, mut a: u64, b: u64) -> Result<u64, SiftError> {
    unsafe { host_result!(sift_ca_image_eq(byval, len, &raw mut a, b))? };
    Ok(a)
}

pub fn serialize(byval: bool, out: SerializeOut<'_>, typlen: i32, mut val: u64) -> Result<(*mut u8, u32), SiftError> {
    let (mut arg0, mut op) = match out {
        SerializeOut::Into(buf) => (ptr::from_mut(buf).cast(), 0u32),
        SerializeOut::Alloc => (NULL, 2u32),
    };
    unsafe { host_result!(sift_ca_serialize(byval, &raw mut arg0, typlen, &raw mut val, &raw mut op))? };
    Ok((arg0.cast(), op))
}

/// # Safety
/// `at` must point to a valid PostgreSQL `datumSerialize` byte sequence readable until its end.
pub unsafe fn deserialize_datum(at: *const u8) -> Result<(*const u8, u64), SiftError> {
    let (mut arg0, mut val, mut op) = (at.cast_mut().cast(), 0u64, 1u32);
    unsafe { host_result!(sift_ca_serialize(false, &raw mut arg0, 0, &raw mut val, &raw mut op))? };
    Ok((arg0.cast_const().cast(), val))
}

pub fn sort_support(cx: McxtRef<'_>, collid: u32, sortop: u32) -> Result<*mut SortSupportData, SiftError> {
    let mut out = NULL;
    unsafe { host_result!(sift_ca_sort_support(cx.as_ptr().cast(), &raw mut out, collid, sortop))? };
    Ok(out.cast())
}
pub fn compare(order: PgRef<'_, SortSupportData>, a: u64, b: u64) -> Result<i32, SiftError> {
    let mut cmp = 0i32;
    unsafe { host_result!(sift_ca_compare(order.as_ptr().cast(), &raw mut cmp, a, b))? };
    Ok(cmp)
}
pub fn indexes(heap: &HostRel) -> Result<*mut PgList, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| sift_pg_base::pg::externs::RelationGetIndexList(heap.as_ptr().cast()).cast())
    }
}

pub fn desc_equal(d1: &PgTupleDesc, d2: &PgTupleDesc) -> Result<bool, SiftError> {
    let mut eq = false;
    unsafe { host_result!(sift_ca_desc_equal(&raw mut eq, d1.as_ptr().cast(), d2.as_ptr().cast()))? };
    Ok(eq)
}

pub fn catalogs(mut op: u32) -> Result<([i32; 4], u32, u32), SiftError> {
    let (mut i0, mut i1, mut i2, mut i3, mut o1, mut o2, mut o3, mut o4) = (0, 0, 0, 0, 0, 0, 0, 0);
    call_host(|_| unsafe {
        sift_ca_catalogs(
            &raw mut i0,
            &raw mut i1,
            &raw mut i2,
            &raw mut i3,
            &raw mut op,
            &raw mut o1,
            &raw mut o2,
            &raw mut o3,
            &raw mut o4,
        )
    })?;
    Ok(([i0, i1, i2, i3], o3, o4))
}

pub fn covers(heap: &HostRel, ioid: u32) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { host_result!(sift_ca_covers(&raw mut ok, heap.as_ptr().cast(), ioid))? };
    Ok(ok)
}

pub fn relation_info<'a>(
    heap: &'a HostRel,
    loc_out: Option<&mut CRelFileLocator>,
    desc_copy_out: Option<&mut *mut PgTupleDesc>,
) -> Result<(u32, u32, u32, Option<&'a PgTupleDesc>, bool), SiftError> {
    let (mut op, mut h, mut loc_p, mut desc_p) = (
        2u32,
        heap.as_ptr().cast(),
        loc_out.map_or(NULL, |p| ptr::from_mut(p).cast()),
        desc_copy_out.map_or(NULL, |p| ptr::from_mut(p).cast()),
    );
    let (mut ok, mut a3, mut o1, mut o2, mut o3) = (false, NULL, 0, 0, 0);
    unsafe {
        host_result!(sift_ca_relation(
            &raw mut ok,
            &raw mut h,
            &raw mut loc_p,
            &raw mut desc_p,
            &raw mut a3,
            &raw mut op,
            &raw mut o1,
            &raw mut o2,
            &raw mut o3
        ))?;
        Ok((o1, o2, o3, a3.cast::<PgTupleDesc>().as_ref(), ok))
    }
}

pub fn locator(ioid: u32, op: LocatorOp<'_>) -> Result<(bool, CRelFileLocator, u32), SiftError> {
    let mut loc = CRelFileLocator::default();
    let (code, mut a0, a1, a2) = match op {
        LocatorOp::Info => (3u32, ptr::from_mut(&mut loc).cast(), NULL, NULL),
        LocatorOp::Unchanged(heap, stamp, snap) => {
            (4u32, heap.as_ptr().cast(), ptr::from_ref(stamp).cast_mut().cast(), snap.as_ptr().cast())
        }
        LocatorOp::Take(heap, stamp, snap) => {
            (5u32, heap.as_ptr().cast(), ptr::from_mut(stamp).cast(), snap.as_ptr().cast())
        }
    };
    let (mut ok, mut o2) = (false, 0u32);
    unsafe { host_result!(sift_ca_locator(&raw mut ok, &raw mut a0, a1, a2, code, ioid, &raw mut o2))? };
    Ok((ok, loc, o2))
}

#[derive(Debug)]
pub struct Procedure {
    pub name: String,
    pub source: String,
    pub result: u32,
    pub volatility: u8,
    pub gives_set: bool,
}

pub fn procedure(oid: u32) -> Result<Procedure, SiftError> {
    let (mut name, mut source) = (ptr::null_mut(), ptr::null_mut());
    let (mut result, mut volatility, mut gives_set) = (0, 0, false);
    // SAFETY: the call takes any OID, and gives two new strings.
    unsafe {
        host_result!(sift_ca_procedure(
            oid,
            &raw mut name,
            &raw mut source,
            &raw mut result,
            &raw mut volatility,
            &raw mut gives_set
        ))?;
        let [name, source] = [name, source].map(|text| {
            let owned = sift_pg_base::guard::cstr_or_empty(text.cast_const()).to_owned();
            super::super::pg_free(text.cast());
            owned
        });
        Ok(Procedure { name, source, result, volatility: volatility as u8, gives_set })
    }
}

pub fn index_meta(
    indexid: u32,
    cls: &mut [u32],
    allow_sc: bool,
) -> Result<(bool, bool, bool, bool, i32, i32, i32, u32), SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut i0, mut i1, mut cls_len, mut o0, mut o1, mut o2) =
        (false, false, false, false, 0, 0, cls.len() as i32, 0, indexid, 0);
    unsafe {
        host_result!(sift_ca_index(
            &raw mut f0,
            &raw mut f1,
            &raw mut f2,
            &raw mut f3,
            cls.as_mut_ptr().cast(),
            &raw mut i0,
            &raw mut i1,
            &raw mut cls_len,
            &raw mut o0,
            &raw mut o1,
            &raw mut o2,
            allow_sc,
            indexid
        ))?;
    }
    Ok((f0, f1, f2, f3, i0, i1, cls_len, o2))
}

pub fn attribute_bad(indexid: u32, attno: i32) -> Result<bool, SiftError> {
    let mut bad = false;
    unsafe { host_result!(sift_ca_attribute(&raw mut bad, attno, indexid))? };
    Ok(bad)
}

request!(
    Column {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: Ptr,
        arg1: Ptr,
        arg2: Ptr,
        index0: i32,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32,
        oid4: u32,
        oid5: u32
    } | a,
    err | sift_ca_column(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        (&raw mut a.arg0).cast(),
        (&raw mut a.arg1).cast(),
        (&raw mut a.arg2).cast(),
        a.index0,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        &raw mut a.oid4,
        a.oid2,
        a.oid3,
        a.oid4,
        a.oid5,
        err
    )
);

pub fn explain_flags(es: &PgExplainState) -> Result<(bool, bool, bool, bool), SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut es_p, mut a1, mut a2) =
        (false, false, false, false, es.as_ptr().cast(), NULL, NULL);
    call_host(|_| unsafe {
        sift_ca_explain(&raw mut f0, &raw mut f1, &raw mut f2, &raw mut f3, &raw mut es_p, &raw mut a1, &raw mut a2)
    })?;
    Ok((f0, f1, f2, f3))
}

request!(
    Budgets {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        flag3: bool,
        flag4: bool,
        cost0: f64,
        cost1: f64,
        cost2: f64,
        cost3: f64,
        index0: i32,
        index1: i32,
        value0: u64,
        value1: u64,
        value2: u64,
        value3: u64,
        value4: u64,
        value5: u64
    } | a,
    _err | sift_ca_budgets(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        &raw mut a.flag3,
        &raw mut a.flag4,
        &raw mut a.cost0,
        &raw mut a.cost1,
        &raw mut a.cost2,
        &raw mut a.cost3,
        &raw mut a.index0,
        &raw mut a.index1,
        &raw mut a.value0,
        &raw mut a.value1,
        &raw mut a.value2,
        &raw mut a.value3,
        &raw mut a.value4,
        &raw mut a.value5
    )
);

pub fn pacer(flag1: bool, mut num0: i64) -> Result<(bool, i64), SiftError> {
    let mut flag0 = false;
    unsafe { host_result!(sift_ca_pacer(&raw mut flag0, flag1, &raw mut num0))? };
    Ok((flag0, num0))
}

pub fn apply_stats(vals: &[i64; 13]) -> Result<(), SiftError> {
    call_host(|_| unsafe { sift_ca_stats(vals.as_ptr().cast_mut().cast()) })
}

pub fn phase(idx: i32) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_phase(idx)) }
}

pub fn deparse(prefix: bool, root: PgRef<'_, PlannerInfo>, e: PgRef<'_, Node>) -> Result<*mut c_char, SiftError> {
    let mut out = NULL;
    unsafe { host_result!(sift_ca_deparse(prefix, root.as_ptr().cast(), e.as_ptr().cast(), &raw mut out))? };
    Ok(out.cast())
}

pub fn context<'a>(op: DeparseContext<'a>) -> Result<PgListRef<'a, Node>, SiftError> {
    let (flag0, a0, a1, mut a2, oid1) = match op {
        DeparseContext::Plan(es, css, ancestors) => {
            (true, es.as_ptr().cast(), css.as_ptr().cast(), ancestors.as_ptr().cast(), 0)
        }
        DeparseContext::Relation(_, heap) => (false, heap.as_ptr().cast(), NULL, NULL, 0),
        DeparseContext::Oid(_, oid) => (false, NULL, NULL, NULL, oid),
    };
    unsafe {
        host_result!(sift_ca_context(flag0, a0, a1, &raw mut a2, oid1))?;
        Ok(PgListRef::from_raw(a2.cast()))
    }
}

#[allow(clippy::too_many_arguments)]
pub fn rewrite(
    f0: bool,
    f1: bool,
    f2: bool,
    f3: bool,
    node: PgRef<'_, Node>,
    dpctx: PgListRef<'_, Node>,
    src: RewriteSrc<'_>,
    oid1: u32,
    oid2: u32,
) -> Result<Ptr, SiftError> {
    let a2 = match src {
        RewriteSrc::None => NULL,
        RewriteSrc::Index(rel) => rel.map_or(NULL, |r| r.as_ptr().cast()),
        RewriteSrc::Params(p) => p.map_or(NULL, |p| p.as_ptr().cast()),
    };
    let mut a3 = NULL;
    unsafe {
        host_result!(sift_ca_rewrite(
            f0,
            f1,
            f2,
            f3,
            node.as_ptr().cast(),
            dpctx.as_ptr().cast(),
            a2,
            &raw mut a3,
            oid1,
            oid2
        ))?;
    }
    Ok(a3)
}

pub fn cut_agg(agg: PgRef<'_, Node>, dpctx: PgListRef<'_, Node>) -> Result<*mut c_char, SiftError> {
    let mut out = NULL;
    unsafe { host_result!(sift_ca_cut(agg.as_ptr().cast(), dpctx.as_ptr().cast(), &raw mut out))? };
    Ok(out.cast())
}

pub fn step<'a>(
    flag0: bool,
    expr: PgRef<'a, Node>,
) -> Result<(i64, Option<PgRef<'a, Node>>, *const c_char), SiftError> {
    let (mut step, mut e, mut var, mut label) = (0i64, expr.as_ptr().cast(), NULL, NULL);
    unsafe {
        host_result!(sift_ca_step(flag0, &raw mut step, &raw mut e, &raw mut var, &raw mut label))?;
        Ok((step, PgRef::from_raw(var.cast()), label.cast()))
    }
}

pub fn walk(state: PgRef<'_, PlanState>, mode: u32) -> Result<(Ptr, u64), SiftError> {
    let (mut st, mut a1, mut states, mut result) = (state.as_ptr().cast(), NULL, NULL, 0u64);
    unsafe { host_result!(sift_ca_walk(&raw mut st, &raw mut a1, &raw mut states, &raw mut result, mode))? };
    Ok((states, result))
}

pub fn alias_info(mut op: u32, rti: i32, es: &PgExplainState) -> Result<(*const c_char, u32), SiftError> {
    let (mut a0, mut es_p, mut a2, mut o1) = (NULL, es.as_ptr().cast(), NULL, 0u32);
    call_host(|_| unsafe { sift_ca_alias(&raw mut a0, &raw mut es_p, &raw mut a2, rti, &raw mut op, &raw mut o1) })?;
    Ok((a2.cast(), o1))
}

pub fn lookup_reads(state: PgRef<'_, PlanState>) -> Result<(u64, u64, u64, u64), SiftError> {
    let (mut r, mut l, mut i, mut p) = (0, 0, 0, 0);
    unsafe { host_result!(sift_ca_reads(state.as_ptr().cast(), &raw mut r, &raw mut l, &raw mut i, &raw mut p))? };
    Ok((r, l, i, p))
}

pub fn param_val(params: PgRef<'_, ParamListInfoData>, p: PgRef<'_, Param>) -> Result<Option<(u64, bool)>, SiftError> {
    let (mut ok, mut isnull, mut val) = (false, false, 0u64);
    unsafe {
        host_result!(sift_ca_param(
            &raw mut ok,
            &raw mut isnull,
            params.as_ptr().cast(),
            p.as_ptr().cast(),
            &raw mut val
        ))?
    };
    Ok(ok.then_some((val, isnull)))
}

pub fn array_ints(
    expr: PgRef<'_, Node>,
    vt: u32,
    params: Option<PgRef<'_, ParamListInfoData>>,
    input: Option<&SiftAggInput>,
) -> Result<Option<(*const i64, i32)>, SiftError> {
    let (mut ok, mut e, mut p, mut inp, mut out, mut len) = (
        false,
        expr.as_ptr().cast(),
        params.map_or(NULL, |x| x.as_ptr().cast()),
        input.map_or(NULL, |x| x.as_ptr().cast()),
        NULL,
        0i32,
    );
    unsafe {
        host_result!(sift_ca_array(&raw mut ok, &raw mut e, &raw mut p, &raw mut inp, &raw mut out, &raw mut len, vt))?
    };
    Ok(ok.then_some((out.cast(), len)))
}

request!(
    Restriction { flag0: bool, case_or_array: bool, case_when: bool, node: Ptr, clause: Ptr, arg2: Ptr, value: u64 }
        | a,
    _err | sift_ca_restriction(
        &raw mut a.flag0,
        &raw mut a.case_or_array,
        &raw mut a.case_when,
        (&raw mut a.node).cast(),
        &raw mut a.clause,
        (&raw mut a.arg2).cast(),
        &raw mut a.value,
        a.flag0
    )
);

pub fn integer_val(typid: u32, datum: u64) -> Result<i64, SiftError> {
    let mut n = 0i64;
    unsafe { host_result!(sift_ca_integer(&raw mut n, datum, typid))? };
    Ok(n)
}

pub fn add_var(input: &SiftAggInput, var: PgRef<'_, Var>) -> Result<(i32, i32), SiftError> {
    let (mut i0, mut i1) = (0i32, 0i32);
    unsafe { host_result!(sift_ca_add_var(input.as_ptr().cast(), var.as_ptr().cast(), &raw mut i0, &raw mut i1))? };
    Ok((i0, i1))
}

pub fn ranges(
    keep: McxtRef<'_>,
    cl: PgRef<'_, Node>,
    relid: u32,
    params: Option<PgRef<'_, ParamListInfoData>>,
    input: &SiftAggInput,
    out: &mut CSiftAggRangeSet,
) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe {
        host_result!(sift_ca_ranges(
            &raw mut ok,
            keep.as_ptr().cast(),
            cl.as_ptr().cast(),
            params.map_or(NULL, |x| x.as_ptr().cast()),
            input.as_ptr().cast(),
            ptr::from_mut(out).cast(),
            relid
        ))?;
    }
    Ok(ok)
}

pub fn session_flags(sub: i32, node: Option<PgRef<'_, Node>>) -> Result<(bool, bool, bool, bool), SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut f4, mut f5) = (false, false, false, false, false, false);
    let p = node.map_or(NULL, |n| n.as_ptr().cast());
    unsafe {
        host_result!(sift_ca_session(
            &raw mut f0,
            &raw mut f1,
            &raw mut f2,
            &raw mut f3,
            &raw mut f4,
            &raw mut f5,
            p,
            sub
        ))?
    };
    Ok((f0, f1, f2, f5))
}
