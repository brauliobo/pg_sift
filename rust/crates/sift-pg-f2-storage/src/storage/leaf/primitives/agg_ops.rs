use core::ffi::{c_char, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::pg::{borrow::PgRef, mcxt_current};
use sift_pg_sys::pg::{
    self, ATTSTATSSLOT_VALUES, ArrayMetaState, ArrayType, AttStatsSlot, BTEqualStrategyNumber, BTREE_AM_OID, BoolExpr,
    BoolExprType, C_COLLATION_OID, DATEOID, DEFAULT_COLLATION_OID, FmgrInfo, FunctionCallInfoBaseData, Interval,
    InvalidOid, JB_FOBJECT, Jsonb, JsonbValue, List, ListCell, MAXIMUM_ALIGNOF, Node, NodeTag, NullableDatum,
    PointerGetDatum, Relation, STATISTIC_KIND_HISTOGRAM, SysCacheIdentifier, TIMESTAMPOID, TIMESTAMPTZOID,
    USECS_PER_DAY, VARDATA_ANY, VARSIZE, VARSIZE_ANY_EXHDR, jbvType, varlena,
};

#[repr(C)]
struct LocalFcinfo1 {
    base: FunctionCallInfoBaseData,
    arg0: NullableDatum,
}

macro_rules! detoast {
    ($d:expr) => {
        pg::pg_detoast_datum(pg::DatumGetPointer::<varlena>($d as usize))
    };
}
macro_rules! dc1 {
    ($f:expr, $a:expr) => {
        pg::DirectFunctionCall1Coll(Some($f), InvalidOid, $a)
    };
}
macro_rules! dc2 {
    ($f:expr, $a:expr, $b:expr) => {
        pg::DirectFunctionCall2Coll(Some($f), InvalidOid, $a, $b)
    };
}
macro_rules! agg {
    ($f:ident) => {
        (crate::host::bindings().agg.$f)
    };
}

leaf_try!(AggQualPrivateStrategy, |r| {
    let fam = if r.flag0 { pg::get_opclass_family(pg::GetDefaultOpClass(r.oid1, BTREE_AM_OID)) } else { r.oid1 };
    let st = if !r.flag2 && fam != InvalidOid { pg::get_op_opfamily_strategy(r.oid2, fam) } else { 0 };
    r.index0 =
        if st == 0 && r.flag1 && fam != InvalidOid { agg!(sift_agg_qual_private_strategy)(r.oid2, fam) } else { st };
    r.oid0 = fam;
});
leaf_try!(AggQualPrivateStrategy3011, |r| {
    let fam = pg::get_opclass_family(pg::GetDefaultOpClass(r.oid1, BTREE_AM_OID));
    let (mut st, mut lt, mut rt) = (0, r.oid1, r.oid1);
    r.flag0 = if pg::op_in_opfamily(r.oid2, fam) {
        pg::get_op_opfamily_properties(r.oid2, fam, false, &raw mut st, &raw mut lt, &raw mut rt);
        true
    } else if r.flag1 {
        st = agg!(sift_agg_qual_private_strategy)(r.oid2, fam);
        st != 0
    } else {
        false
    };
    (r.index0, r.oid0, r.oid1) = (st, lt, rt);
});
leaf_try!(OpStrategies, |r| {
    r.arg0 = agg!(sift_op_strategies)(r.oid1)?;
    Ok(())
});
leaf_try!(OidIsValid3013, |r| {
    r.oid0 = if !r.arg1.is_null() {
        *(*r.arg1.cast::<sift_pg_table::types::CSiftF2Store>()).opfamily.add(r.index0 as usize)
    } else {
        *(*r.arg0.cast::<pg::RelationData>()).rd_opfamily.add((r.index0 - 1) as usize)
    };
    r.index1 = if r.oid0 != InvalidOid { pg::get_op_opfamily_strategy(r.oid1, r.oid0) } else { 0 };
});
leaf_try!(GetOpcode3014, |r| {
    let rel: Relation = r.arg0.cast();
    r.oid0 = *(*rel).rd_opcintype;
    let op = pg::get_opfamily_member(*(*rel).rd_opfamily, r.oid0, r.oid0, BTEqualStrategyNumber as i16);
    r.oid1 = pg::get_opcode(op);
});
leaf_try!(DatumGetSize, |r| {
    let tl = c_int::from(r.index0 as i16);
    r.value1 = if r.flag0 { 0 } else { pg::datumGetSize(r.value0 as usize, false, tl) as u64 + MAXIMUM_ALIGNOF as u64 };
    r.value0 = pg::datumCopy(r.value0 as usize, r.flag0, tl) as u64;
});
leaf_try!(DatumImageEq, |r| {
    r.flag0 = pg::datum_image_eq(r.value0 as usize, r.value1 as usize, r.flag0, c_int::from(r.index0 as i16));
});
leaf_try!(CstringToText, |r| {
    let t = if r.flag0 { pg::cstring_to_text(r.arg0) } else { pg::cstring_to_text_with_len(r.arg0, r.index0) };
    r.value0 = PointerGetDatum(t) as u64;
});
leaf_plain!(PgDetoastDatumPacked, |r| {
    let raw = pg::DatumGetPointer::<varlena>(r.value0 as usize);
    let b0 = raw.cast::<u8>().read();
    if b0 != 0x01 && (b0 & 0x03) != 0x02 {
        (r.arg0, r.oid0, r.value0) = (VARDATA_ANY(raw.cast()).cast_mut(), VARSIZE_ANY_EXHDR(raw.cast()) as u32, 0);
        SiftStatus::Ok
    } else {
        sift_pg_base::pg::pg_try_eb(ptr::null_mut(), || {
            let t = pg::pg_detoast_datum_packed(raw);
            (r.arg0, r.oid0, r.value0) = (VARDATA_ANY(t.cast()).cast_mut(), VARSIZE_ANY_EXHDR(t.cast()) as u32, 0);
        })
    }
});
leaf_try!(AggJsonTextUnambiguous, |r| {
    let t = pg::pg_detoast_datum_packed(pg::DatumGetPointer::<varlena>(r.value0 as usize));
    let cs = if r.flag0 { pg::text_to_cstring(t) } else { ptr::null_mut() };
    r.flag1 = !cs.is_null() && agg!(sift_agg_json_text_unambiguous)(cs);
    r.arg0 = if !cs.is_null() { cs } else { VARDATA_ANY(t.cast()).cast_mut() };
    (r.oid0, r.value0) = (VARSIZE_ANY_EXHDR(t.cast()) as u32, 0);
});
leaf_plain!(ReadInterval, |r| {
    let iv = &*pg::DatumGetPointer::<Interval>(r.datum as usize);
    let inf = (iv.month == i32::MIN && iv.day == i32::MIN && iv.time == i64::MIN)
        || (iv.month == i32::MAX && iv.day == i32::MAX && iv.time == i64::MAX);
    (r.time, r.months, r.days, r.finite, r.datum) = (iv.time, iv.month, iv.day, !inf, 0);
    SiftStatus::Ok
});
leaf_try!(DatumGetJsonbP, |r| {
    let jb = detoast!(r.value0).cast::<Jsonb>();
    (r.arg0, r.oid0, r.value0) = (jb, VARSIZE(jb.cast()) as u32, 0);
});
leaf_try!(DatumGetArrayTypeP, |r| {
    let ar = detoast!(r.value0).cast::<ArrayType>();
    let (et, mut tl, mut bv, mut al) = ((*ar).elemtype, 0i16, false, 0 as c_char);
    pg::get_typlenbyvalalign(et, &raw mut tl, &raw mut bv, &raw mut al);
    pg::deconstruct_array(
        ar,
        et,
        c_int::from(tl),
        bv,
        al,
        (&raw mut r.arg0).cast(),
        &raw mut r.arg1,
        &raw mut r.index0,
    );
    r.oid0 = et;
});
leaf_try!(StoreDeconstructArray, |r| {
    let ar = detoast!(r.value0).cast();
    agg!(sift_store_deconstruct_array)(ar, r.oid1, (&raw mut r.arg0).cast(), &raw mut r.arg1, &raw mut r.index0);
});
leaf_try!(ConstructArray, |r| {
    let (mut tl, mut bv, mut al) = (0i16, false, 0 as c_char);
    pg::get_typlenbyvalalign(r.oid1, &raw mut tl, &raw mut bv, &raw mut al);
    r.value0 = PointerGetDatum(pg::construct_array(r.arg0.cast(), r.index0, r.oid1, c_int::from(tl), bv, al)) as u64;
});
leaf_try!(ArrayGetNitems, |r| {
    let ar = detoast!(r.value0).cast::<ArrayType>();
    (r.index0, r.flag0) = (pg::ArrayGetNItems((*ar).ndim, ar.add(1).cast()), pg::array_contains_nulls(ar));
});
leaf_try!(ArrayCreateIterator, |r| {
    let mut m = MaybeUninit::<ArrayMetaState>::uninit();
    let mp = m.as_mut_ptr();
    (&raw mut (*mp).element_type).write(r.oid1);
    (&raw mut (*mp).typlen).write(r.index0 as i16);
    (&raw mut (*mp).typbyval).write(r.flag0);
    (&raw mut (*mp).typalign).write(r.index1 as c_char);
    r.arg0 = pg::array_create_iterator(detoast!(r.value0).cast(), 0, mp);
});
leaf_try!(ArrayIterate, |r| {
    let mut d = 0usize;
    r.flag0 = pg::array_iterate(r.arg0, &raw mut d, &raw mut r.flag1);
    r.value0 = d as u64;
});
leaf_try!(DatumGetUint32, |r| {
    let coll = if r.oid1 != InvalidOid { r.oid1 } else { DEFAULT_COLLATION_OID };
    r.oid0 = pg::FunctionCall1Coll(r.arg0, coll, r.value0 as usize) as u32;
});
leaf_try!(EqualDatums, |r| {
    let coll = if r.collation != InvalidOid { r.collation } else { DEFAULT_COLLATION_OID };
    r.equal = pg::FunctionCall2Coll(r.function, coll, r.left as usize, r.right as usize) != 0;
});
leaf_try!(DatumGetInt32, |r| {
    let coll = if r.oid1 != InvalidOid { r.oid1 } else { C_COLLATION_OID };
    r.index0 = pg::FunctionCall2Coll(r.arg0, coll, r.value0 as usize, r.value1 as usize) as i32;
});
leaf_try!(TransformText, |r| {
    let mut fl = MaybeUninit::<FmgrInfo>::uninit();
    let arg_t = pg::cstring_to_text_with_len(r.text, r.bytes);
    pg::fmgr_info_cxt(r.function, fl.as_mut_ptr(), mcxt_current().cast());
    let mut fc = LocalFcinfo1 {
        base: FunctionCallInfoBaseData {
            flinfo: fl.as_mut_ptr(),
            context: ptr::null_mut(),
            resultinfo: ptr::null_mut(),
            fncollation: r.collation,
            isnull: false,
            nargs: 1,
            args: pg::__IncompleteArrayField::new(),
        },
        arg0: NullableDatum { value: PointerGetDatum(arg_t), isnull: false },
    };
    let res = ((*fl.as_ptr()).fn_addr.unwrap_unchecked())(&raw mut fc.base);
    pg::pfree(arg_t.cast());
    r.is_null = fc.base.isnull;
    if !fc.base.isnull {
        let out_t = pg::pg_detoast_datum_packed(pg::DatumGetPointer::<varlena>(res));
        (r.text, r.length) = (VARDATA_ANY(out_t.cast()).cast_mut(), VARSIZE_ANY_EXHDR(out_t.cast()) as u64);
    }
});
leaf_try!(CalendarUnitName, |r| {
    if !agg!(zone_is_utc)(pg::session_timezone.cast()) {
        let nm = match r.number0 {
            86_400_000_000 => c"day",
            -2 => c"week",
            -3 => c"quarter",
            -4 => c"year",
            _ => c"month",
        };
        let unit = PointerGetDatum(pg::cstring_to_text(nm.as_ptr()));
        let trunc = |d: i32| {
            dc1!(pg::timestamptz_date, dc2!(pg::timestamptz_trunc, unit, dc1!(pg::date_timestamptz, d as usize))) as i32
        };
        r.flag0 = trunc(r.index0) == r.index0 && trunc(r.index1) == r.index0;
        pg::pfree(pg::DatumGetPointer(unit));
    } else {
        r.flag0 = true;
    }
});
leaf_try!(DatumGetJsonbP337, |r| {
    let s = if r.flag0 { c"{}" } else { c"null" };
    let jb = detoast!(dc1!(pg::jsonb_in, PointerGetDatum(s.as_ptr()))).cast::<Jsonb>();
    (r.arg0, r.oid0) = (jb, VARSIZE(jb.cast()) as u32);
});
leaf_try!(NumericInt8, |r| {
    let (mut val, jb) = (MaybeUninit::<JsonbValue>::uninit(), r.arg0);
    let found = ((*jb).root.header & JB_FOBJECT as u32) != 0
        && !pg::getKeyJsonValueFromContainer(&raw mut (*jb).root, r.arg1, r.oid1 as c_int, val.as_mut_ptr()).is_null();
    r.flag0 = false;
    if found && (*val.as_ptr()).type_ == jbvType(2) {
        let num = (*val.as_ptr()).val.numeric;
        if dc1!(pg::numeric_scale, PointerGetDatum(num)) as i32 == 0 {
            let (n, nerr) = agg!(sift_numeric_int8)(PgRef::from_raw(num))?;
            (r.number0, r.flag0) = (n, !nerr);
        }
    }
    Ok(())
});
leaf_try!(DatumGetBool337, |r| r.flag0 = dc2!(pg::jsonb_exists, PointerGetDatum(r.arg0), PointerGetDatum(r.arg1)) != 0);
leaf_try!(TextBytesEqual, |r| r.flag0 = agg!(sift_text_bytes_equal)(r.oid1));
leaf_try!(IsOrclause404, |r| {
    let n = r.arg0.cast::<Node>();
    r.flag0 =
        !n.is_null() && (*n).type_ == NodeTag::T_BoolExpr && (*n.cast::<BoolExpr>()).boolop == BoolExprType::OR_EXPR;
    r.arg0 = if r.flag0 { (*n.cast::<BoolExpr>()).args.cast() } else { ptr::null_mut() };
});
leaf_try!(PredicateImpliedBy, |r| {
    let pred: *mut List = if r.flag0 {
        pg::list_make1_impl(NodeTag::T_List, ListCell { ptr_value: r.arg0.cast() })
    } else {
        r.arg0.cast()
    };
    r.flag0 = pg::predicate_implied_by(pred, r.arg1.cast(), false);
});
leaf_try!(EvalConstExpressions, |r| {
    let evaled = pg::eval_const_expressions(ptr::null_mut(), pg::make_ands_explicit(r.arg0.cast()).cast());
    r.arg0 =
        if r.flag0 { evaled.cast() } else { pg::make_ands_implicit(pg::canonicalize_qual(evaled.cast(), true)).cast() };
});
leaf_try!(FixOpfuncids, |r| pg::fix_opfuncids(r.arg0.cast()));
leaf_try!(QuietNode, |r| r.result = agg!(agg_node_quiet)(r.node));
leaf_try!(RaisingNode, |r| r.result = agg!(agg_node_may_raise)(PgRef::from_raw(r.node.cast())));
leaf_try!(HasExecParam, |r| r.result = agg!(agg_node_has_exec_param)(r.node));
leaf_try!(StandaloneNode, |r| r.result = agg!(agg_node_alone)(r.node));
leaf_try!(CellExprAllowed, |r| r.result = agg!(sift_agg_cells_pgexpr_ok)(PgRef::from_raw(r.node)));
leaf_try!(DeterministicCollation, |r| {
    r.result = agg!(agg_coll_det)(r.collation)?;
    Ok(())
});
leaf_try!(ContainsVariable, |r| r.result = pg::contain_var_clause(r.node.cast()));
leaf_try!(AggDateInRange, |r| r.flag0 =
    agg!(agg_date_in_range)(PgRef::from_raw(r.arg0.cast()), r.number0 as i32, r.number1 as i32));
leaf_try!(MakeAndsImplicit, |r| r.arg0 = pg::make_ands_implicit(pg::canonicalize_qual(r.arg0, true)).cast());
leaf_try!(TupleDescAttr421, |r| {
    r.flag0 = sift_pg_sys::version::att_notnull_xmin(r.arg0.cast(), r.arg1.cast(), r.index0 as i16)
        .is_some_and(|(xmin, snap_xmin)| sift_abi::xid::xid_precedes(xmin, snap_xmin));
});
leaf_try!(SearchSysCache3, |r| {
    let (mut slot, mut days) = (MaybeUninit::<AttStatsSlot>::uninit(), 0.0f64);
    let tp = pg::SearchSysCache3(
        SysCacheIdentifier::STATRELATTINH,
        pg::ObjectIdGetDatum(r.oid1),
        pg::Int16GetDatum(r.index0 as i16),
        0,
    );
    if !tp.is_null() {
        if pg::get_attstatsslot(
            slot.as_mut_ptr(),
            tp,
            STATISTIC_KIND_HISTOGRAM as c_int,
            InvalidOid,
            ATTSTATSSLOT_VALUES,
        ) {
            let sp = slot.as_mut_ptr();
            if (*sp).nvalues >= 2 {
                let (lo, hi) = (*(*sp).values, *(*sp).values.add(((*sp).nvalues - 1) as usize));
                days = if (*sp).valuetype == DATEOID {
                    f64::from(hi as i32) - f64::from(lo as i32) + 1.0
                } else if (*sp).valuetype == TIMESTAMPOID || (*sp).valuetype == TIMESTAMPTZOID {
                    ((hi as i64) as f64 / USECS_PER_DAY as f64).floor()
                        - ((lo as i64) as f64 / USECS_PER_DAY as f64).floor()
                        + 1.0
                } else {
                    0.0
                };
            }
            pg::free_attstatsslot(sp);
        }
        pg::ReleaseSysCache(tp);
    }
    r.cost0 = days;
});

pub fn f2s_pg_datum_op(
    op: i32,
    fval: f64,
    lo: u64,
    hi: i64,
    i0: i32,
    i1: i32,
    k0: i64,
) -> Result<usize, sift_host::SiftError> {
    unsafe {
        if op == 6 {
            sift_pg_base::guard::call_host(|err| super::relations::sift_pg_f2agg_ereport_25_5(err))?;
            return Ok(lo as usize);
        }
        sift_pg_base::pg::pg_try_call(|| {
            let mut iv = Interval { time: k0, day: i1, month: i0 };
            let (ivp, f8) = (PointerGetDatum(&raw mut iv), fval.to_bits() as usize);
            let scaled = || agg!(sift_agg_scaled_numeric)(sift_abi::ffi::CSiftI128 { lo, hi }, i0) as usize;
            match op {
                0 => dc1!(pg::dtof, f8),
                1 => (fval as f32).to_bits() as usize,
                2 => dc1!(pg::float8_numeric, f8),
                3 => dc2!(pg::numeric_div, dc1!(pg::float8_numeric, f8), PointerGetDatum(pg::int64_to_numeric(k0))),
                4 => scaled(),
                5 => dc2!(pg::numeric_div, scaled(), PointerGetDatum(pg::int64_to_numeric(k0))),
                8 => dc1!(pg::date_timestamptz, (hi as i32) as usize),
                9 => dc1!(pg::timestamptz_date, dc2!(pg::timestamptz_pl_interval, hi as usize, ivp)),
                10 => dc1!(pg::timestamp_date, dc2!(pg::date_pl_interval, (hi as i32) as usize, ivp)),
                11 => dc2!(pg::timestamptz_pl_interval, hi as usize, ivp),
                12 => dc2!(pg::timestamptz_pl_interval, dc1!(pg::date_timestamptz, (hi as i32) as usize), ivp),
                13 => dc1!(pg::int4_numeric, 0),
                _ => dc2!(pg::timestamp_pl_interval, hi as usize, ivp),
            }
        })
    }
}

pub fn f2s_pg_tz_op(op: i32, value: i64) -> Result<(i64, i64, i64, i32), sift_host::SiftError> {
    unsafe {
        if !(0..=3).contains(&op) {
            let Some(tz) = PgRef::from_raw(pg::session_timezone) else { return Ok((0, 0, 0, -1)) };
            use sift_pg_base::pg::McxtOps;
            return agg!(zone_day_window)(tz, sift_pg_base::pg::McxtRef::from_raw(mcxt_current()), value);
        }
        sift_pg_base::pg::pg_try_call(|| match op {
            0..=2 => {
                let (v, ovf) = sift_pg_sys::version::time_to_tz(op, value);
                (v, 0, 0, ovf)
            }
            _ => (i64::from(dc1!(pg::timestamptz_date, value as usize) as i32), 0, 0, 0),
        })
    }
}
