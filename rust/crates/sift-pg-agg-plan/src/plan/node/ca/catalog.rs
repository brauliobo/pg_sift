use super::*;
pub fn numeric_datum(
    digits: *const u16,
    len: i32,
    weight: u32,
    sign: u32,
    scale: u32,
) -> Result<u64, SiftError> {
    let mut val = 0u64;
    unsafe {
        sift_pg_base::host_result!(sift_ca_numeric(
            digits as *mut sift_abi::PgNode,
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
    unsafe { sift_pg_base::host_result!(sift_ca_raw_size(&raw mut val))? };
    Ok(val)
}
pub fn detoast_text(val: u64) -> Result<(Ptr, u32), SiftError> {
    let (mut ptr, mut len) = (NULL, 0u32);
    unsafe { sift_pg_base::host_result!(sift_ca_text(&raw mut ptr, val, &raw mut len))? };
    Ok((ptr, len))
}
pub fn type_info(typid: u32, finfos: Ptr, cx: Ptr) -> Result<Type, SiftError> {
    Type {
        oid0: typid,
        arg0: finfos,
        arg1: cx,
        ..Default::default()
    }
    .run()
}
pub fn column_op(
    oid0: u32,
    oid1: u32,
    oid2: u32,
    oid3: u32,
    oid4: u32,
    oid5: u32,
) -> Result<Column, SiftError> {
    Column {
        oid0,
        oid1,
        oid2,
        oid3,
        oid4,
        oid5,
        ..Default::default()
    }
    .run()
}
pub fn image_hash(byval: bool, len: i32, mut val: u64, seed: u32) -> Result<u64, SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_image_hash(byval, len, &raw mut val, seed))? };
    Ok(val)
}
pub fn image_eq(byval: bool, len: i32, mut a: u64, b: u64) -> Result<u64, SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_image_eq(byval, len, &raw mut a, b))? };
    Ok(a)
}
pub fn serialize(
    byval: bool,
    mut arg0: Ptr,
    typlen: i32,
    mut val: u64,
    mut op: u32,
) -> Result<(Ptr, u64, u32), SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_serialize(
            byval,
            &raw mut arg0,
            typlen,
            &raw mut val,
            &raw mut op
        ))?;
    }
    Ok((arg0, val, op))
}
request!(
    Type {
        flag0: bool,
        flag1: bool,
        flag2: bool,
        arg0: Ptr,
        arg1: Ptr,
        index0: i32,
        value0: u64,
        oid0: u32,
        oid1: u32,
        oid2: u32,
        oid3: u32
    } | a,
    err | sift_ca_type(
        &raw mut a.flag0,
        &raw mut a.flag1,
        &raw mut a.flag2,
        a.arg0.cast(),
        a.arg1.cast(),
        &raw mut a.index0,
        &raw mut a.value0,
        &raw mut a.oid0,
        &raw mut a.oid1,
        &raw mut a.oid2,
        &raw mut a.oid3,
        err
    )
);
pub fn sort_support(cx: Ptr, collid: u32, sortop: u32) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_sort_support(
            cx.cast(),
            (&raw mut out).cast(),
            collid,
            sortop
        ))?;
    }
    Ok(out)
}
pub fn tell(f: Ptr) -> Result<(i32, i64), SiftError> {
    let (mut off, mut fno) = (0i64, 0i32);
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_tell(&raw mut off, f.cast(), &raw mut fno)
    })?;
    Ok((fno, off))
}
pub fn compare(order: Ptr, a: u64, b: u64) -> Result<i32, SiftError> {
    let mut cmp = 0i32;
    unsafe { sift_pg_base::host_result!(sift_ca_compare(order.cast(), &raw mut cmp, a, b))? };
    Ok(cmp)
}
pub fn read_file(eof_ok: bool, f: Ptr, dst: Ptr, mut len: u64) -> Result<u64, SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_read(eof_ok, f.cast(), dst, &raw mut len))?;
    }
    Ok(len)
}
pub fn seek(blknum: i64, f: Ptr) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_seek(blknum, f.cast())) }
}
pub fn indexes(heap: Ptr) -> Result<Ptr, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::externs::RelationGetIndexList(heap.cast()).cast()
        })
    }
}
pub fn desc_equal(d1: Ptr, d2: Ptr) -> Result<bool, SiftError> {
    let mut eq = false;
    unsafe { sift_pg_base::host_result!(sift_ca_desc_equal(&raw mut eq, d1.cast(), d2.cast()))? };
    Ok(eq)
}
pub fn catalogs(mut op: u32) -> Result<([i32; 4], u32, u32), SiftError> {
    let (mut i0, mut i1, mut i2, mut i3, mut o1, mut o2, mut o3, mut o4) = (0, 0, 0, 0, 0, 0, 0, 0);
    sift_pg_base::guard::call_host(|_| unsafe {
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
pub fn covers(heap: Ptr, ioid: u32) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe { sift_pg_base::host_result!(sift_ca_covers(&raw mut ok, heap.cast(), ioid))? };
    Ok(ok)
}
pub fn relation_info(
    mut op: u32,
    mut heap: Ptr,
    mut loc_out: Ptr,
    mut desc_out: Ptr,
) -> Result<(u32, u32, u32, Ptr, bool), SiftError> {
    let (mut ok, mut a3, mut o1, mut o2, mut o3) = (false, NULL, 0, 0, 0);
    unsafe {
        sift_pg_base::host_result!(sift_ca_relation(
            &raw mut ok,
            (&raw mut heap).cast(),
            (&raw mut loc_out).cast(),
            (&raw mut desc_out).cast(),
            (&raw mut a3).cast(),
            &raw mut op,
            &raw mut o1,
            &raw mut o2,
            &raw mut o3
        ))?;
    }
    Ok((o1, o2, o3, a3, ok))
}
pub fn locator(
    op: u32,
    ioid: u32,
    mut a0: Ptr,
    a1: Ptr,
    a2: Ptr,
) -> Result<(bool, u32), SiftError> {
    let (mut ok, mut o2) = (false, 0u32);
    unsafe {
        sift_pg_base::host_result!(sift_ca_locator(
            &raw mut ok,
            &raw mut a0,
            a1.cast(),
            a2.cast(),
            op,
            ioid,
            &raw mut o2
        ))?;
    }
    Ok((ok, o2))
}
pub fn procedure_meta(fid: u32) -> Result<(Ptr, Ptr, u32, i32, bool, bool), SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut i0, mut o0, mut o1, mut o2) =
        (false, false, false, false, 0, 0, fid, 0);
    let (mut a0, mut a1) = (NULL, NULL);
    unsafe {
        sift_pg_base::host_result!(sift_ca_procedure(
            &raw mut f0,
            &raw mut f1,
            &raw mut f2,
            &raw mut f3,
            false,
            (&raw mut a0).cast(),
            (&raw mut a1).cast(),
            NULL,
            NULL,
            &raw mut i0,
            &raw mut o0,
            &raw mut o1,
            &raw mut o2,
            0,
            0,
            false
        ))?;
    }
    Ok((a0, a1, o2, i0, f0, f1))
}
#[allow(clippy::too_many_arguments)]
pub fn procedure_quals(
    fid: u32,
    result: u32,
    coll: u32,
    mut args: Ptr,
    mut quals: Ptr,
    rtable: Ptr,
    queries: Ptr,
    ignore_bc: bool,
) -> Result<bool, SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut i0, mut o0, mut o1, mut o2) =
        (false, false, true, false, 0, 0, fid, 0);
    unsafe {
        sift_pg_base::host_result!(sift_ca_procedure(
            &raw mut f0,
            &raw mut f1,
            &raw mut f2,
            &raw mut f3,
            ignore_bc,
            (&raw mut args).cast(),
            (&raw mut quals).cast(),
            rtable.cast(),
            queries.cast(),
            &raw mut i0,
            &raw mut o0,
            &raw mut o1,
            &raw mut o2,
            result,
            coll,
            true
        ))?;
    }
    Ok(f3)
}
pub fn index_meta(
    indexid: u32,
    cls: Ptr,
    mut cls_len: i32,
    allow_sc: bool,
) -> Result<(bool, bool, bool, bool, i32, i32, i32, u32), SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut i0, mut i1, mut o0, mut o1, mut o2) =
        (false, false, false, false, 0, 0, 0, indexid, 0);
    unsafe {
        sift_pg_base::host_result!(sift_ca_index(
            &raw mut f0,
            &raw mut f1,
            &raw mut f2,
            &raw mut f3,
            cls,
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
    unsafe { sift_pg_base::host_result!(sift_ca_attribute(&raw mut bad, attno, indexid))? };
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
pub fn explain_flags(mut es: Ptr) -> Result<(bool, bool, bool, bool), SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut a1, mut a2) = (false, false, false, false, NULL, NULL);
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_explain(
            &raw mut f0,
            &raw mut f1,
            &raw mut f2,
            &raw mut f3,
            (&raw mut es).cast(),
            (&raw mut a1).cast(),
            (&raw mut a2).cast(),
        )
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
    unsafe { sift_pg_base::host_result!(sift_ca_pacer(&raw mut flag0, flag1, &raw mut num0))? };
    Ok((flag0, num0))
}
pub fn apply_stats(p: Ptr) -> Result<(), SiftError> {
    sift_pg_base::guard::call_host(|_| unsafe { sift_ca_stats(p.cast()) })
}
pub fn phase(idx: i32) -> Result<(), SiftError> {
    unsafe { sift_pg_base::host_result!(sift_ca_phase(idx)) }
}
pub fn deparse(prefix: bool, root: Ptr, e: Ptr) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_deparse(
            prefix,
            root.cast(),
            e.cast(),
            (&raw mut out).cast()
        ))?;
    }
    Ok(out)
}
pub fn context(flag0: bool, a0: Ptr, a1: Ptr, mut a2: Ptr, oid1: u32) -> Result<Ptr, SiftError> {
    unsafe {
        sift_pg_base::host_result!(sift_ca_context(
            flag0,
            a0.cast(),
            a1.cast(),
            (&raw mut a2).cast(),
            oid1
        ))?;
    }
    Ok(a2)
}
#[allow(clippy::too_many_arguments)]
pub fn rewrite(
    f0: bool,
    f1: bool,
    f2: bool,
    f3: bool,
    a0: Ptr,
    a1: Ptr,
    a2: Ptr,
    oid1: u32,
    oid2: u32,
) -> Result<Ptr, SiftError> {
    let mut a3 = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_rewrite(
            f0,
            f1,
            f2,
            f3,
            a0.cast(),
            a1.cast(),
            a2,
            &raw mut a3,
            oid1,
            oid2
        ))?;
    }
    Ok(a3)
}
pub fn cut_agg(a0: Ptr, a1: Ptr) -> Result<Ptr, SiftError> {
    let mut out = NULL;
    unsafe {
        sift_pg_base::host_result!(sift_ca_cut(a0.cast(), a1.cast(), (&raw mut out).cast()))?;
    }
    Ok(out)
}
pub fn step(flag0: bool, mut expr: Ptr) -> Result<(i64, Ptr, Ptr), SiftError> {
    let (mut step, mut var, mut label) = (0i64, NULL, NULL);
    unsafe {
        sift_pg_base::host_result!(sift_ca_step(
            flag0,
            &raw mut step,
            (&raw mut expr).cast(),
            &raw mut var,
            (&raw mut label).cast()
        ))?;
    }
    Ok((step, var, label))
}
pub fn walk(mut state: Ptr, mode: u32) -> Result<(Ptr, u64), SiftError> {
    let (mut a1, mut states, mut result) = (NULL, NULL, 0u64);
    unsafe {
        sift_pg_base::host_result!(sift_ca_walk(
            (&raw mut state).cast(),
            &raw mut a1,
            &raw mut states,
            &raw mut result,
            mode
        ))?;
    }
    Ok((states, result))
}
pub fn alias_info(mut op: u32, rti: i32, mut es: Ptr) -> Result<(Ptr, u32), SiftError> {
    let (mut a0, mut a2, mut o1) = (NULL, NULL, 0u32);
    sift_pg_base::guard::call_host(|_| unsafe {
        sift_ca_alias(
            &raw mut a0,
            (&raw mut es).cast(),
            (&raw mut a2).cast(),
            rti,
            &raw mut op,
            &raw mut o1,
        )
    })?;
    Ok((a2, o1))
}
pub fn lookup_reads(state: Ptr) -> Result<(u64, u64, u64, u64), SiftError> {
    let (mut r, mut l, mut i, mut p) = (0, 0, 0, 0);
    unsafe {
        sift_pg_base::host_result!(sift_ca_reads(
            state.cast(),
            &raw mut r,
            &raw mut l,
            &raw mut i,
            &raw mut p
        ))?;
    }
    Ok((r, l, i, p))
}
pub fn param_val(params: Ptr, p: Ptr) -> Result<Option<(u64, bool)>, SiftError> {
    let (mut ok, mut isnull, mut val) = (false, false, 0u64);
    unsafe {
        sift_pg_base::host_result!(sift_ca_param(
            &raw mut ok,
            &raw mut isnull,
            params.cast(),
            p.cast(),
            &raw mut val
        ))?;
    }
    Ok(ok.then_some((val, isnull)))
}
pub fn array_ints(
    mut expr: Ptr,
    vt: u32,
    mut params: Ptr,
    mut input: Ptr,
) -> Result<Option<(Ptr, i32)>, SiftError> {
    let (mut ok, mut out, mut len) = (false, NULL, 0i32);
    unsafe {
        sift_pg_base::host_result!(sift_ca_array(
            &raw mut ok,
            (&raw mut expr).cast(),
            (&raw mut params).cast(),
            (&raw mut input).cast(),
            (&raw mut out).cast(),
            &raw mut len,
            vt
        ))?;
    }
    Ok(ok.then_some((out, len)))
}
request!(
    Restriction {
        flag0: bool,
        case_or_array: bool,
        case_when: bool,
        node: Ptr,
        clause: Ptr,
        arg2: Ptr,
        value: u64
    } | a,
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
    unsafe { sift_pg_base::host_result!(sift_ca_integer(&raw mut n, datum, typid))? };
    Ok(n)
}
pub fn add_var(input: Ptr, var: Ptr) -> Result<(i32, i32), SiftError> {
    let (mut i0, mut i1) = (0i32, 0i32);
    unsafe {
        sift_pg_base::host_result!(sift_ca_add_var(
            input.cast(),
            var.cast(),
            &raw mut i0,
            &raw mut i1
        ))?;
    }
    Ok((i0, i1))
}
pub fn ranges(
    keep: Ptr,
    cl: Ptr,
    relid: u32,
    params: Ptr,
    input: Ptr,
    out: Ptr,
) -> Result<bool, SiftError> {
    let mut ok = false;
    unsafe {
        sift_pg_base::host_result!(sift_ca_ranges(
            &raw mut ok,
            keep.cast(),
            cl.cast(),
            params.cast(),
            input.cast(),
            out.cast(),
            relid
        ))?;
    }
    Ok(ok)
}
pub fn session_flags(sub: i32, node: Ptr) -> Result<(bool, bool, bool, bool), SiftError> {
    let (mut f0, mut f1, mut f2, mut f3, mut f4, mut f5) =
        (false, false, false, false, false, false);
    unsafe {
        sift_pg_base::host_result!(sift_ca_session(
            &raw mut f0,
            &raw mut f1,
            &raw mut f2,
            &raw mut f3,
            &raw mut f4,
            &raw mut f5,
            node.cast(),
            sub
        ))?;
    }
    Ok((f0, f1, f2, f5))
}
