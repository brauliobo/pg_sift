use super::*;
use core::ffi::CStr;
use core::ptr;
use sift_abi::ffi::{CRelFileLocator, CSiftConnStamp};
use sift_abi::handles::SiftAggInput;
use sift_abi::{HostRel, HostSnap, PgCustomScanState, PgExplainState, PgTupleDesc};
use sift_pg_agg_abi::acc::CSiftHugeBytes;
use sift_pg_agg_abi::core_periodic::CSiftAggRangeSet;
use sift_pg_base::guard::call_host;
use sift_pg_base::host_result;
use sift_pg_base::pg::McxtRef;
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::explain::Explain as _;
use sift_pg_sys::pg::{Node, Param, ParamListInfoData, PlanState, PlannerInfo, SortSupportData, Var};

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
            &mut val,
            len as u32,
            weight,
            sign,
            scale
        ))?;
    }
    Ok(val)
}

pub fn raw_size(mut val: u64) -> Result<u64, SiftError> {
    unsafe { host_result!(sift_ca_raw_size(&mut val))? };
    Ok(val)
}

pub fn detoast_text(val: u64) -> Result<(Ptr, u32), SiftError> {
    let (mut ptr, mut len) = (NULL, 0u32);
    unsafe { host_result!(sift_ca_text(&mut ptr, val, &mut len))? };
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
            &mut a.flag0,
            &mut a.flag1,
            &mut a.flag2,
            arg0.cast(),
            arg1.cast(),
            &mut a.index0,
            &mut size,
            &mut typid,
            &mut a.oid1,
            &mut a.oid2,
            &mut a.oid3,
            err,
        )
    })?;
    Ok(a)
}

pub fn column_op(oid0: u32, oid1: u32, oid2: u32, oid3: u32, oid4: u32, oid5: u32) -> Result<Column, SiftError> {
    Column { oid0, oid1, oid2, oid3, oid4, oid5, ..Default::default() }.run()
}

pub fn image_hash(byval: bool, len: i32, mut val: u64, seed: u32) -> Result<u64, SiftError> {
    unsafe { host_result!(sift_ca_image_hash(byval, len, &mut val, seed))? };
    Ok(val)
}

pub fn image_eq(byval: bool, len: i32, mut a: u64, b: u64) -> Result<u64, SiftError> {
    unsafe { host_result!(sift_ca_image_eq(byval, len, &mut a, b))? };
    Ok(a)
}

pub fn append_datum(byval: bool, buffer: &mut CSiftHugeBytes, typlen: i32, mut val: u64) -> Result<(), SiftError> {
    let mut dest = ptr::from_mut(buffer).cast();
    unsafe { host_result!(sift_ca_serialize(byval, &mut dest, typlen, &mut val, &mut 0)) }
}

pub fn write_datum(
    byval: bool,
    typlen: i32,
    mut val: u64,
    write: impl FnOnce(&[u8]) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let (mut buf, mut len) = (NULL, 2u32);
    unsafe {
        host_result!(sift_ca_serialize(byval, &mut buf, typlen, &mut val, &mut len))?;
        let bytes = ptr::slice_from_raw_parts_mut(buf.cast::<u8>(), len as usize);
        let data =
            sift_pg_base::pg::PgBox::from_raw(bytes).ok_or_else(|| SiftError::invariant("missing serialized datum"))?;
        write(&data)
    }
}

pub unsafe fn deserialize_datum(at: PgRef<'_, u8>) -> Result<(usize, u64), SiftError> {
    let (mut arg0, mut val, mut op) = (at.as_ptr().cast(), 0u64, 1u32);
    unsafe {
        host_result!(sift_ca_serialize(false, &mut arg0, 0, &mut val, &mut op))?;
        Ok((arg0.cast::<u8>().offset_from_unsigned(at.as_ptr()), val))
    }
}

pub fn sort_support<'a>(cx: McxtRef<'a>, collid: u32, sortop: u32) -> Result<PgRef<'a, SortSupportData>, SiftError> {
    let mut out = NULL;
    unsafe {
        host_result!(sift_ca_sort_support(cx.as_ptr().cast(), &mut out, collid, sortop))?;
        sift_pg_base::pg::planner::live(out)
    }
}
pub fn compare(order: PgRef<'_, SortSupportData>, a: u64, b: u64) -> Result<i32, SiftError> {
    let mut cmp = 0i32;
    unsafe { host_result!(sift_ca_compare(order.as_ptr().cast(), &mut cmp, a, b))? };
    Ok(cmp)
}
pub fn indexes(heap: &HostRel) -> Result<sift_pg_base::pg::borrow::PgOidList<'_>, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::borrow::PgOidList::from_raw(
                sift_pg_base::pg::externs::RelationGetIndexList(heap.as_ptr().cast()).cast(),
            )
        })
    }
}

pub fn desc_equal(d1: &PgTupleDesc, d2: &PgTupleDesc) -> Result<bool, SiftError> {
    let mut eq = false;
    unsafe { host_result!(sift_ca_desc_equal(&mut eq, d1.as_ptr().cast(), d2.as_ptr().cast()))? };
    Ok(eq)
}

pub fn catalogs(mut op: u32) -> Result<([i32; 4], u32, u32), SiftError> {
    let (mut i0, mut i1, mut i2, mut i3, mut o1, mut o2, mut o3, mut o4) = (0, 0, 0, 0, 0, 0, 0, 0);
    call_host(|_| unsafe {
        sift_ca_catalogs(&mut i0, &mut i1, &mut i2, &mut i3, &mut op, &mut o1, &mut o2, &mut o3, &mut o4)
    })?;
    Ok(([i0, i1, i2, i3], o3, o4))
}

pub fn covers(heap: &HostRel, ioid: u32) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { host_result!(sift_ca_covers(&mut ok, heap.as_ptr().cast(), ioid))? };
    Ok(ok)
}

pub fn relation_info<'a>(
    heap: &'a HostRel,
    loc_out: Option<&mut CRelFileLocator>,
    desc_copy_out: Option<&mut Option<ptr::NonNull<PgTupleDesc>>>,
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
            &mut ok,
            &mut h,
            &mut loc_p,
            &mut desc_p,
            &mut a3,
            &mut op,
            &mut o1,
            &mut o2,
            &mut o3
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
    unsafe { host_result!(sift_ca_locator(&mut ok, &mut a0, a1, a2, code, ioid, &mut o2))? };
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
        host_result!(sift_ca_procedure(oid, &mut name, &mut source, &mut result, &mut volatility, &mut gives_set))?;
        let [name, source] = [name, source].map(|text| {
            let owned = sift_pg_base::guard::cstr_or_empty(text.cast_const()).to_owned();
            sift_pg_base::guard::free_opt(text);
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
            &mut f0,
            &mut f1,
            &mut f2,
            &mut f3,
            cls.as_mut_ptr().cast(),
            &mut i0,
            &mut i1,
            &mut cls_len,
            &mut o0,
            &mut o1,
            &mut o2,
            allow_sc,
            indexid
        ))?;
    }
    Ok((f0, f1, f2, f3, i0, i1, cls_len, o2))
}

pub fn attribute_bad(indexid: u32, attno: i32) -> Result<bool, SiftError> {
    let mut bad = false;
    unsafe { host_result!(sift_ca_attribute(&mut bad, attno, indexid))? };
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
    err | {
        let oid2 = a.oid2;
        let oid3 = a.oid3;
        let oid4 = a.oid4;
        sift_ca_column(
            &mut a.flag0,
            &mut a.flag1,
            &mut a.flag2,
            (&raw mut a.arg0).cast(),
            (&raw mut a.arg1).cast(),
            (&raw mut a.arg2).cast(),
            a.index0,
            &mut a.oid0,
            &mut a.oid1,
            &mut a.oid2,
            &mut a.oid3,
            &mut a.oid4,
            oid2,
            oid3,
            oid4,
            a.oid5,
            err,
        )
    }
);

pub fn explain_flags(es: &PgExplainState) -> Result<(bool, bool, bool, bool), SiftError> {
    // SAFETY: the state is the live one of this EXPLAIN.
    let wanted = unsafe { crate::hooks::sift_explain_wanted(es.as_ptr()) };
    Ok((es.is_text(), es.verbose(), es.analyze(), wanted))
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
        &mut a.flag0,
        &mut a.flag1,
        &mut a.flag2,
        &mut a.flag3,
        &mut a.flag4,
        &mut a.cost0,
        &mut a.cost1,
        &mut a.cost2,
        &mut a.cost3,
        &mut a.index0,
        &mut a.index1,
        &mut a.value0,
        &mut a.value1,
        &mut a.value2,
        &mut a.value3,
        &mut a.value4,
        &mut a.value5
    )
);

pub fn pacer(flag1: bool, mut num0: i64) -> Result<(bool, i64), SiftError> {
    let mut flag0 = false;
    unsafe { host_result!(sift_ca_pacer(&mut flag0, flag1, &mut num0))? };
    Ok((flag0, num0))
}

pub fn apply_stats(vals: &[i64; 13]) -> Result<(), SiftError> {
    call_host(|_| unsafe { sift_ca_stats(vals.as_ptr().cast_mut().cast()) })
}

pub fn phase(idx: i32) -> Result<(), SiftError> {
    unsafe { host_result!(sift_ca_phase(idx)) }
}

pub fn deparse<'a>(
    prefix: bool,
    root: PgRef<'a, PlannerInfo>,
    e: PgRef<'a, Node>,
) -> Result<Option<&'a CStr>, SiftError> {
    let mut out = NULL;
    unsafe { host_result!(sift_ca_deparse(prefix, root.as_ptr().cast(), e.as_ptr().cast(), &mut out))? };
    Ok((!out.is_null()).then(|| unsafe { CStr::from_ptr(out.cast()) }))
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
        host_result!(sift_ca_context(flag0, a0, a1, &mut a2, oid1))?;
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
            &mut a3,
            oid1,
            oid2
        ))?;
    }
    Ok(a3)
}

pub fn cut_agg<'a>(agg: PgRef<'a, Node>, dpctx: PgListRef<'a, Node>) -> Result<Option<&'a CStr>, SiftError> {
    let mut out = NULL;
    unsafe { host_result!(sift_ca_cut(agg.as_ptr().cast(), dpctx.as_ptr().cast(), &mut out))? };
    Ok((!out.is_null()).then(|| unsafe { CStr::from_ptr(out.cast()) }))
}

pub fn step<'a>(
    flag0: bool,
    expr: PgRef<'a, Node>,
) -> Result<(i64, Option<PgRef<'a, Node>>, Option<&'a CStr>), SiftError> {
    let (mut step, mut e, mut var, mut label) = (0i64, expr.as_ptr().cast(), NULL, NULL);
    unsafe {
        host_result!(sift_ca_step(flag0, &mut step, &mut e, &mut var, &mut label))?;
        Ok((step, PgRef::from_raw(var.cast()), (!label.is_null()).then(|| CStr::from_ptr(label.cast()))))
    }
}

pub fn walk(state: PgRef<'_, PlanState>, mode: u32) -> Result<(Ptr, u64), SiftError> {
    let (mut st, mut a1, mut states, mut result) = (state.as_ptr().cast(), NULL, NULL, 0u64);
    unsafe { host_result!(sift_ca_walk(&mut st, &mut a1, &mut states, &mut result, mode))? };
    Ok((states, result))
}

pub fn alias_info(mut op: u32, rti: i32, es: &PgExplainState) -> Result<(&CStr, u32), SiftError> {
    let (mut a0, mut es_p, mut a2, mut o1) = (NULL, es.as_ptr().cast(), NULL, 0u32);
    call_host(|_| unsafe { sift_ca_alias(&mut a0, &mut es_p, &mut a2, rti, &mut op, &mut o1) })?;
    Ok((if a2.is_null() { c"" } else { unsafe { CStr::from_ptr(a2.cast()) } }, o1))
}

pub fn lookup_reads(state: PgRef<'_, PlanState>) -> Result<(u64, u64, u64, u64), SiftError> {
    let (mut r, mut l, mut i, mut p) = (0, 0, 0, 0);
    unsafe { host_result!(sift_ca_reads(state.as_ptr().cast(), &mut r, &mut l, &mut i, &mut p))? };
    Ok((r, l, i, p))
}

pub fn param_val(params: PgRef<'_, ParamListInfoData>, p: PgRef<'_, Param>) -> Result<Option<(u64, bool)>, SiftError> {
    let (mut ok, mut isnull, mut val) = (false, false, 0u64);
    unsafe { host_result!(sift_ca_param(&mut ok, &mut isnull, params.as_ptr().cast(), p.as_ptr().cast(), &mut val))? };
    Ok(ok.then_some((val, isnull)))
}

pub fn array_ints<'a>(
    expr: PgRef<'a, Node>,
    vt: u32,
    params: Option<PgRef<'a, ParamListInfoData>>,
    input: Option<&SiftAggInput>,
) -> Result<Option<&'a [i64]>, SiftError> {
    let (mut ok, mut e, mut p, mut inp, mut out, mut len) = (
        false,
        expr.as_ptr().cast(),
        params.map_or(NULL, |x| x.as_ptr().cast()),
        input.map_or(NULL, |x| x.as_ptr().cast()),
        NULL,
        0i32,
    );
    unsafe { host_result!(sift_ca_array(&mut ok, &mut e, &mut p, &mut inp, &mut out, &mut len, vt))? };
    Ok(ok.then(|| unsafe { sift_pg_base::guard::opt_slice(out.cast(), len as usize) }))
}

request!(
    Restriction { flag0: bool, case_or_array: bool, case_when: bool, node: Ptr, clause: Ptr, arg2: Ptr, value: u64 }
        | a,
    _err | {
        let flag0 = a.flag0;
        sift_ca_restriction(
            &mut a.flag0,
            &mut a.case_or_array,
            &mut a.case_when,
            (&raw mut a.node).cast(),
            &mut a.clause,
            (&raw mut a.arg2).cast(),
            &mut a.value,
            flag0,
        )
    }
);

pub fn integer_val(typid: u32, datum: u64) -> Result<i64, SiftError> {
    let mut n = 0i64;
    unsafe { host_result!(sift_ca_integer(&mut n, datum, typid))? };
    Ok(n)
}

pub fn add_var(input: &SiftAggInput, var: PgRef<'_, Var>) -> Result<(i32, i32), SiftError> {
    let (mut i0, mut i1) = (0i32, 0i32);
    unsafe { host_result!(sift_ca_add_var(input.as_ptr().cast(), var.as_ptr().cast(), &mut i0, &mut i1))? };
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
            &mut ok,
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
    unsafe { host_result!(sift_ca_session(&mut f0, &mut f1, &mut f2, &mut f3, &mut f4, &mut f5, p, sub))? };
    Ok((f0, f1, f2, f5))
}
