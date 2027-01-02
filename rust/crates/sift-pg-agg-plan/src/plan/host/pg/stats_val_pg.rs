use super::ext::{
    ApArrayInfo, ApEvaluation, ApJsonFind, ApJsonKey, ApJsonNext, ApJsonPath, ApJsonPush, ApJsonRoot, ApPacked,
    ApPathString, ApPathVars, ApStep,
};
use super::stats_pg::arr_nitems;
use super::{Ptr, try_pg};
use crate::ile::jsonpath;
use crate::pg::NodeOpt;
use crate::plan::abi::unnest::{CLit, JBV_BOOL, JBV_NUMERIC, JBV_STRING};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, DATEOID, INT4OID, INT8OID, INTERVALOID, NUMERICOID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_base::cstr::cstr_bytes;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg;
use sift_plan_ir::pg_ext_types::{
    ApConstant, ApDouble, ApInteger, ApJsonSizes, ApNumericKey, ApPathArgs, ApPathNext, ApRangeBounds, ApRangeDates,
    ApTimestampBounds, ApTransaction,
};

const INT4RANGE_OID: u32 = 3904;
const DATERANGE_OID: u32 = 3912;
const JBV_ARRAY_CODE: i32 = 0x10;
const JBV_OBJECT_CODE: i32 = 0x11;
const JBV_BINARY_CODE: i32 = 0x12;

const ROUND_DOWN: c_int = 0;
const ROUND_UP: c_int = 1;
const ROUND_NEAREST: c_int = 2;

const _: () = {
    assert!(
        size_of::<pg::JsonPathItem>() <= 8 * size_of::<u64>() && align_of::<pg::JsonPathItem>() <= align_of::<u64>()
    );
};

#[inline]
fn run_in_subxact<T>(body: impl FnOnce() -> T) -> Result<Option<T>, SiftError> {
    let can_run = try_pg(|| {
        // SAFETY: Reads PG backend global transaction/parallel state.
        unsafe { pg::ParallelWorkerNumber < 0 && pg::IsTransactionState() }
    })?;
    if !can_run {
        return Ok(None);
    }
    Ok(sift_pg_base::pg::subxact(|| Ok(body()))?.ok())
}

#[inline]
fn date_not_finite(d: i32) -> bool {
    d == i32::MIN || d == i32::MAX
}

#[inline]
fn ts_not_finite(t: i64) -> bool {
    t == i64::MIN || t == i64::MAX
}

#[inline]
fn interval_not_finite(iv: &pg::Interval) -> bool {
    (iv.time == i64::MIN && iv.day == i32::MIN && iv.month == i32::MIN)
        || (iv.time == i64::MAX && iv.day == i32::MAX && iv.month == i32::MAX)
}

#[inline]
fn range_is_empty(r: &pg::RangeType) -> bool {
    let p = ptr::from_ref(r);
    // SAFETY: `r` is a detoasted `RangeType` whose trailing byte holds range flags.
    unsafe { (*p.cast::<u8>().add(pg::VARSIZE(p.cast()) - 1) & pg::RANGE_EMPTY as u8) != 0 }
}

#[inline]
fn datum_i64(rty: u32, v: pg::Datum) -> i64 {
    if rty == INT4RANGE_OID || rty == DATERANGE_OID { i64::from(v as i32) } else { v as i64 }
}

#[inline]
fn jpi_code(jt: pg::JsonPathItemType) -> i64 {
    use sift_plan_ir::ile_jsonb_records::{
        JPI_AND, JPI_ANY_ARRAY, JPI_CURRENT, JPI_EQUAL, JPI_FILTER, JPI_KEY, JPI_NOT, JPI_NOT_EQUAL, JPI_OR, JPI_ROOT,
    };
    match u64::from(jt.0) {
        JPI_ROOT => 1,
        JPI_KEY => 2,
        JPI_ANY_ARRAY => 3,
        JPI_FILTER => 4,
        JPI_NOT => 5,
        JPI_AND => 6,
        JPI_OR => 7,
        JPI_CURRENT => 8,
        JPI_EQUAL => 9,
        JPI_NOT_EQUAL => 10,
        _ => 0,
    }
}

#[inline]
fn zero_bound(lower: bool) -> pg::RangeBound {
    pg::RangeBound { val: 0, infinite: false, inclusive: false, lower }
}

pg_direct!(pub(crate) constant_value(node: Ptr, mode: i64) -> ApConstant => {
    let mut out = ApConstant::default();
    if node.is_null() || (*node.cast::<pg::Node>()).type_ != pg::NodeTag::T_Const {
        return out;
    }
    let c = &*node.cast::<pg::Const>();
    out.is_null = u64::from(c.constisnull);
    out.ty = u64::from(c.consttype);
    if c.constisnull {
        return out;
    }
    match c.consttype {
        INT4OID => out.value = i64::from(c.constvalue as i32) as u64,
        INT8OID => out.value = c.constvalue as u64,
        BOOLOID => out.value = u64::from(c.constvalue != 0),
        DATEOID => {
            let d = c.constvalue as i32;
            out.value = i64::from(d) as u64;
            out.finite = u64::from(!date_not_finite(d));
        }
        TIMESTAMPOID | TIMESTAMPTZOID => {
            let ts = c.constvalue as i64;
            out.value = ts as u64;
            out.finite = u64::from(!ts_not_finite(ts));
            if out.finite != 0 {
                let dt = pg::DirectFunctionCall1Coll(Some(pg::timestamp_date), 0, c.constvalue) as i32;
                out.date_or_sign = i64::from(dt) as u64;
            }
        }
        INTERVALOID => {
            let iv = &*(c.constvalue as *const pg::Interval);
            let z = pg::Interval { time: 0, day: 0, month: 0 };
            out.finite = u64::from(!interval_not_finite(iv));
            if out.finite != 0 {
                let cmp = pg::DirectFunctionCall2Coll(Some(pg::interval_cmp), 0, c.constvalue, pg::PointerGetDatum(&raw const z)) as i32;
                out.date_or_sign = i64::from(cmp) as u64;
            }
            out.months_days = (u64::from(iv.month as u32) << 32) | u64::from(iv.day as u32);
            out.time = iv.time as u64;
        }
        NUMERICOID => {
            let num = pg::pg_detoast_datum(c.constvalue as *mut pg::varlena).cast::<pg::NumericData>();
            out.finite = u64::from(!(pg::numeric_is_nan(num) || pg::numeric_is_inf(num)));
        }
        TEXTOID if mode == 1 => {
            let txt = pg::pg_detoast_datum_packed(c.constvalue as *mut pg::varlena);
            out.value = pg::PointerGetDatum(pg::text_to_cstring(txt)) as u64;
        }
        _ if mode == 2 => {
            let elem = pg::get_base_element_type(c.consttype);
            out.value = u64::from(elem);
            if elem != 0 {
                let arr = &*pg::pg_detoast_datum(c.constvalue as *mut pg::varlena).cast::<pg::ArrayType>();
                out.finite = u64::from(arr_nitems(arr) > 0);
            }
        }
        _ => {}
    }
    out
});

pg_direct!(pub copy_datum(value: u64, byval: i64, len: i64) -> u64 => pg::datumCopy(value as usize, byval != 0, len as c_int) as u64);
pg_direct!(pub(crate) image_hash(value: u64, byval: i64, len: i64) -> u64 => u64::from(pg::datum_image_hash(value as usize, byval != 0, len as c_int)));
pg_direct!(pub(crate) image_equal(lhs: u64, rhs: u64, byval: i64, len: i64) -> u64 => u64::from(pg::datum_image_eq(lhs as usize, rhs as usize, byval != 0, len as c_int)));

pg_direct!(pub(crate) datum_hash(value: u64, byval: i64, len: i64) -> u64 => {
    let d = value as usize;
    let tl = len as i16;
    if byval != 0 {
        let bytes = d.to_ne_bytes();
        u64::from(pg::hash_bytes(bytes.as_ptr(), bytes.len() as c_int) as u32)
    } else if tl == -1 {
        let v = pg::pg_detoast_datum_packed(d as *mut pg::varlena);
        let h = pg::hash_bytes(pg::VARDATA_ANY(v.cast()).cast(), pg::VARSIZE_ANY_EXHDR(v.cast()) as c_int) as u32;
        if pg::PointerGetDatum(v) != d {
            pg::pfree(v.cast());
        }
        u64::from(h)
    } else if tl == -2 {
        let s = cstr_bytes(d as *const c_char);
        u64::from(pg::hash_bytes(s.as_ptr(), s.len() as c_int) as u32)
    } else {
        u64::from(pg::hash_bytes(d as *const u8, c_int::from(tl)) as u32)
    }
});

pg_direct!(pub(crate) packed_bytes(value: u64) -> ApPacked => {
    let t = pg::pg_detoast_datum_packed(value as usize as *mut pg::varlena);
    ApPacked {
        data: pg::VARDATA_ANY(t.cast()).cast_mut().cast(),
        packed: t.cast(),
        len: pg::VARSIZE_ANY_EXHDR(t.cast()) as u64,
    }
});

pg_direct!(pub(crate) bytea_const(len: u64, data: NodeOpt<'_>) -> Ptr => {
    let total = size_of::<pg::varlena>() + len as usize;
    let b = pg::palloc(total);
    pg::SET_VARSIZE(b, total);
    if len > 0 {
        sift_pg_base::guard::copy_opt(data.as_ptr().cast::<u8>(), b.cast::<pg::varlena>().add(1).cast::<u8>(), len as usize);
    }
    pg::makeConst(BYTEAOID, -1, 0, -1, pg::PointerGetDatum(b), false, false).cast()
});

pg_direct!(pub(crate) copy_interval(value: u64, dest: Ptr) -> () => {
    *dest.cast::<pg::Interval>() = *(value as usize as *const pg::Interval);
});

pg_direct!(pub(crate) text_datum(value: Ptr) -> u64 => pg::PointerGetDatum(pg::cstring_to_text(value.cast())) as u64);
pg_direct!(pub(crate) text_to_cstring(value: u64) -> *mut c_char => pg::text_to_cstring(pg::pg_detoast_datum_packed(value as usize as *mut pg::varlena)));

pg_direct!(pub(crate) compare_range(cache: NodeOpt<'_>, lhs: u64, rhs: u64) -> i64 => {
    let tc = &mut *cache.as_ptr().cast::<pg::TypeCacheEntry>();
    i64::from(pg::FunctionCall2Coll(&raw mut tc.rng_cmp_proc_finfo, tc.rng_collation, lhs as usize, rhs as usize) as i32)
});

pg_direct!(pub(crate) timezone(name: Ptr) -> Ptr => {
    let nm = name.cast::<c_char>();
    let (mut ty, mut off, mut tz) = (0 as c_int, 0 as c_int, ptr::null_mut());
    let mut ex = pg::DateTimeErrorExtra::new_zeroed();
    let down = pg::downcase_truncate_identifier(nm, cstr_bytes(nm).len() as c_int, false);
    if pg::DecodeTimezoneAbbrev(0, down, &raw mut ty, &raw mut off, &raw mut tz, &raw mut ex) != 0 {
        ptr::null_mut()
    } else if ty == pg::TZ as c_int || ty == pg::DTZ as c_int {
        pg::pg_tzset_offset((-off).into()).cast()
    } else if ty == pg::DYNTZ as c_int {
        tz.cast()
    } else {
        pg::pg_tzset(nm).cast()
    }
});

pg_direct!(pub(crate) pages_fetched(tuples: f64, pages: f64, index_pages: f64, root: Ptr) -> f64 => pg::index_pages_fetched(tuples, pages as u32, index_pages, root.cast()));
pg_direct!(pub datum_size(value: u64, byval: u64, len: i64) -> u64 => pg::datumGetSize(value as usize, byval != 0, len as c_int) as u64);
pg_direct!(pub(crate) expanded(value: u64) -> u64 => u64::from(pg::VARATT_IS_EXTERNAL_EXPANDED(value as usize as *const c_void)));
pg_direct!(pub(crate) numeric(value: i64) -> u64 => pg::PointerGetDatum(pg::int64_to_numeric(value)) as u64);

pg_direct!(pub(crate) array_info(value: u64) -> ApArrayInfo => {
    let ar = &*pg::pg_detoast_datum(value as usize as *mut pg::varlena).cast::<pg::ArrayType>();
    let ndim = ar.ndim;
    ApArrayInfo {
        array: ptr::from_ref(ar).cast_mut().cast(),
        element: u64::from(ar.elemtype),
        dimensions: i64::from(ndim),
        count: i64::from(arr_nitems(ar)),
        has_nulls: i64::from(pg::array_contains_nulls(ptr::from_ref(ar).cast_mut())),
    }
});

pg_direct!(pub(crate) construct_array(values: Ptr, nulls: Ptr, ty: u64, layout: u64, count: i64, len: i64) -> Ptr => {
    let (mut dims, mut lbs) = (count as c_int, 1 as c_int);
    let (byval, align) = ((layout & 1) != 0, (layout >> 8) as u8 as c_char);
    if !nulls.is_null() {
        pg::construct_md_array(values.cast(), nulls.cast(), 1, &raw mut dims, &raw mut lbs, ty as u32, len as c_int, byval, align).cast()
    } else {
        pg::construct_array(values.cast(), dims, ty as u32, len as c_int, byval, align).cast()
    }
});

pg_direct!(pub(crate) exact_integer(value: Ptr) -> ApInteger => {
    let (iv, ne) = sift_pg_sys::version::numeric_int8(value.cast());
    let exact = !ne
        && pg::DirectFunctionCall2Coll(Some(pg::numeric_eq), 0, pg::PointerGetDatum(value), pg::PointerGetDatum(pg::int64_to_numeric(iv))) != 0;
    ApInteger { exact: u64::from(exact), integer: iv }
});

pg_direct!(pub(crate) finite_double(value: Ptr) -> ApDouble => {
    let num = value.cast::<pg::NumericData>();
    let v = if !pg::numeric_is_nan(num) && !pg::numeric_is_inf(num) {
        f64::from_bits(pg::DirectFunctionCall1Coll(Some(pg::numeric_float8_no_overflow), 0, pg::PointerGetDatum(num)) as u64)
    } else {
        f64::NAN
    };
    ApDouble { finite: u64::from(v.is_finite()), value: v }
});

pg_direct!(pub(crate) numeric_compare(lhs: u64, rhs: u64, integer: i64) -> i64 => {
    let r = if rhs != 0 {
        rhs as usize
    } else {
        pg::DirectFunctionCall1Coll(Some(pg::int8_numeric), 0, integer as usize)
    };
    i64::from(pg::DirectFunctionCall2Coll(Some(pg::numeric_cmp), 0, lhs as usize, r) as i32)
});

pg_direct!(pub(crate) numeric_out(value: u64) -> Ptr => pg::DirectFunctionCall1Coll(Some(pg::numeric_out), 0, value as usize) as Ptr);

pg_direct!(pub(crate) truncate_date(unit: u64, date: i64) -> i64 => {
    let tz = pg::DirectFunctionCall1Coll(Some(pg::date_timestamptz), 0, pg::Int32GetDatum(date as i32));
    let tr = pg::DirectFunctionCall2Coll(Some(pg::timestamptz_trunc), 0, unit as usize, tz);
    i64::from(pg::DirectFunctionCall1Coll(Some(pg::timestamptz_date), 0, tr) as i32)
});

pg_direct!(pub(crate) timestamp_bounds(kind: u64, unit: Ptr, step: Ptr, start: i64, end: i64) -> ApTimestampBounds => {
    let ts = kind == 1;
    let u = (*unit.cast::<pg::Const>()).constvalue;
    let (trunc_fn, date_fn, add_fn): (pg::PGFunction, pg::PGFunction, pg::PGFunction) = if ts {
        (Some(pg::timestamp_trunc), Some(pg::date_timestamp), Some(pg::timestamp_pl_interval))
    } else {
        (Some(pg::timestamptz_trunc), Some(pg::date_timestamptz), Some(pg::timestamptz_pl_interval))
    };
    let t1 = pg::DirectFunctionCall2Coll(trunc_fn, 0, u, pg::DirectFunctionCall1Coll(date_fn, 0, pg::Int32GetDatum(start as i32)));
    let t2 = pg::DirectFunctionCall2Coll(trunc_fn, 0, u, pg::DirectFunctionCall1Coll(date_fn, 0, pg::Int32GetDatum(end as i32)));
    let next = pg::DirectFunctionCall2Coll(add_fn, 0, t1, (*step.cast::<pg::Const>()).constvalue);
    ApTimestampBounds { lo: t1 as u64, hi: t2 as u64, next: next as u64 }
});

macro_rules! pg_res {
    ($vis:vis $name:ident($($arg:ident: $ty:ty),+) -> $ret:ty => $body:expr) => {
        #[inline]
        $vis fn $name($($arg: $ty),+) -> Result<$ret, SiftError> {
            $body
        }
    };
}

pg_res!(pub(crate) evaluate_node(kind: i64, node: Ptr) -> ApEvaluation => {
    let res = run_in_subxact(|| {
        // SAFETY: Called inside a PostgreSQL subtransaction with a live planner `Node`.
        unsafe {
            let n = node.cast::<pg::Node>();
            if kind == 0 {
                pg::eval_const_expressions(ptr::null_mut(), n).cast()
            } else {
                pg::evaluate_expr(n.cast(), pg::exprType(n), pg::exprTypmod(n), pg::exprCollation(n)).cast()
            }
        }
    })?;
    Ok(match res {
        Some(out) => ApEvaluation { ok: 1, node: out },
        None => ApEvaluation { ok: 0, node },
    })
});

pg_res!(pub(crate) evaluate_step(flags: u64, temporal: i64, start: Ptr, end: Ptr, step: Ptr) -> ApStep => {
    let mut out = ApStep { ok: 0, comparison: flags, node: start, next: 0 };
    let num = temporal == 0;
    let (c0_val, c0_type, c1_val, d2) = try_pg(|| {
        // SAFETY: `start`, `end`, and optional `step` are live `Const` nodes.
        unsafe {
            let (c0, c1) = (&*start.cast::<pg::Const>(), &*end.cast::<pg::Const>());
            let d2 = if !step.is_null() {
                (*step.cast::<pg::Const>()).constvalue
            } else {
                pg::DirectFunctionCall1Coll(Some(pg::int8_numeric), 0, 1)
            };
            (c0.constvalue, c0.consttype, c1.constvalue, d2)
        }
    })?;
    let func: pg::PGFunction = if num {
        Some(pg::numeric_add)
    } else if (flags & 2) != 0 {
        Some(pg::timestamp_pl_interval)
    } else {
        Some(pg::timestamptz_pl_interval)
    };
    let compute_nxt = (flags & 1) != 0;
    let Some(nxt) = run_in_subxact(|| {
        // SAFETY: Executes `func` inside a PostgreSQL subtransaction.
        unsafe {
            pg::DirectFunctionCall2Coll(func, 0, c1_val, d2);
            if compute_nxt { pg::DirectFunctionCall2Coll(func, 0, c0_val, d2) } else { 0 }
        }
    })?
    else {
        return Ok(out);
    };
    out.ok = 1;
    if compute_nxt {
        try_pg(|| {
            // SAFETY: Builds result `Const` and compares `nxt` with `c1_val` on PG backend.
            unsafe {
                out.comparison = if num {
                    i64::from(pg::DirectFunctionCall2Coll(Some(pg::numeric_cmp), 0, nxt, c1_val) as i32) as u64
                } else {
                    let (a, b) = (nxt as i64, c1_val as i64);
                    (if a < b {
                        -1i64
                    } else if a > b {
                        1i64
                    } else {
                        0i64
                    }) as u64
                };
                out.node = pg::makeConst(
                    if num { NUMERICOID } else { c0_type },
                    -1,
                    0,
                    if num { -1 } else { size_of::<pg::Timestamp>() as c_int },
                    nxt,
                    false,
                    !num,
                )
                .cast();
                out.next = if num { 0 } else { nxt as u64 };
            }
        })?;
    }
    Ok(out)
});

pg_direct!(pub(crate) numeric_key(value: u64, nearest: u64, digits: i64) -> ApNumericKey => {
    let mut out = ApNumericKey { key: 0, lo: digits };
    let d = value as usize;
    let scale = digits as c_int;
    if scale < 0 {
        let num = pg::pg_detoast_datum(d as *mut pg::varlena).cast::<pg::NumericData>();
        out.key = u64::from(pg::numeric_is_nan(num));
    } else if nearest == 1 {
        out.key = sift_pg_col::types::sift_col_numeric_key(scale, d, ROUND_NEAREST) as u64;
    } else if pg::numeric_is_nan(pg::pg_detoast_datum(d as *mut pg::varlena).cast::<pg::NumericData>()) {
        out.key = 4;
    } else if !crate::hooks::sift_col_numeric_key_fits(scale, d) {
        let cmp = pg::DirectFunctionCall2Coll(Some(pg::numeric_cmp), 0, d, pg::PointerGetDatum(pg::int64_to_numeric(0))) as i32;
        out.key = if cmp > 0 { 2 } else { 3 };
    } else {
        let lo = sift_pg_col::types::sift_col_numeric_key(scale, d, ROUND_DOWN);
        out.lo = lo;
        out.key = u64::from(lo != sift_pg_col::types::sift_col_numeric_key(scale, d, ROUND_UP));
    }
    out
});

pg_direct!(pub(crate) range_empty(value: u64) -> u64 => u64::from(range_is_empty(&*pg::pg_detoast_datum(value as usize as *mut pg::varlena).cast::<pg::RangeType>())));

pg_direct!(pub(crate) make_range(cache: Ptr, lower: u64, upper: u64, flags: u64) -> u64 => {
    let mut lo = pg::RangeBound { val: lower as usize, infinite: (flags & 1) != 0, inclusive: (flags & 2) != 0, lower: true };
    let mut hi = pg::RangeBound { val: upper as usize, infinite: (flags & 4) != 0, inclusive: (flags & 8) != 0, lower: false };
    pg::PointerGetDatum(pg::range_serialize(cache.cast(), &raw mut lo, &raw mut hi, (flags & 16) != 0, ptr::null_mut())) as u64
});

pg_direct!(pub(crate) range_bounds(ty: u64, value: u64) -> ApRangeBounds => {
    let (mut lo, mut hi, mut em) = (zero_bound(true), zero_bound(false), false);
    let tc = pg::lookup_type_cache(ty as u32, pg::TYPECACHE_RANGE_INFO as c_int);
    let r = pg::pg_detoast_datum(value as usize as *mut pg::varlena).cast::<pg::RangeType>();
    pg::range_deserialize(tc, r, &raw mut lo, &raw mut hi, &raw mut em);
    ApRangeBounds {
        flags: u64::from(em)
            | (u64::from(lo.infinite) << 1)
            | (u64::from(lo.inclusive) << 2)
            | (u64::from(hi.infinite) << 3)
            | (u64::from(hi.inclusive) << 4),
        lo: if lo.infinite { 0 } else { datum_i64(ty as u32, lo.val) as u64 },
        hi: if hi.infinite { 0 } else { datum_i64(ty as u32, hi.val) as u64 },
    }
});

pg_direct!(pub(crate) range_dates(node: NodeOpt<'_>) -> ApRangeDates => {
    let c = &*node.as_ptr().cast::<pg::Const>();
    let rt = pg::lookup_type_cache(c.consttype, pg::TYPECACHE_RANGE_INFO as c_int);
    if c.constisnull || (*rt).rngelemtype.is_null() {
        return ApRangeDates::default();
    }
    let (mut lo, mut hi, mut em) = (zero_bound(true), zero_bound(false), false);
    let r = pg::pg_detoast_datum(c.constvalue as *mut pg::varlena).cast::<pg::RangeType>();
    pg::range_deserialize(rt, r, &raw mut lo, &raw mut hi, &raw mut em);
    let et = (*(*rt).rngelemtype).type_id;
    if !em && !lo.infinite && !hi.infinite && matches!(et, DATEOID | TIMESTAMPOID | TIMESTAMPTZOID) {
        let day = pg::USECS_PER_DAY as f64;
        let lo_d = if et == DATEOID { f64::from(lo.val as i32) } else { ((lo.val as i64) as f64 / day).floor() }
            + f64::from(u8::from(!lo.inclusive));
        let hi_d = if et == DATEOID { f64::from(hi.val as i32) } else { ((hi.val as i64) as f64 / day).floor() }
            - f64::from(u8::from(!hi.inclusive));
        ApRangeDates { valid: 1, lo: lo_d, hi: hi_d }
    } else {
        ApRangeDates::default()
    }
});

pg_direct!(pub(crate) range_value(value: u64) -> Ptr => pg::pg_detoast_datum(value as usize as *mut pg::varlena).cast());

pg_direct!(pub(crate) transaction_info(oid: u64) -> ApTransaction => {
    let in_tx = pg::IsTransactionState();
    let ts = if in_tx { pg::GetCurrentTransactionStartTimestamp() } else { 0 };
    ApTransaction {
        subclass: if oid != 0 { u64::from(pg::has_subclass(oid as u32)) } else { 0 },
        user_id: u64::from(pg::GetUserId()),
        finite: u64::from(in_tx && !ts_not_finite(ts)),
        timestamp: ts as u64,
    }
});

pg_direct!(pub(crate) range_compare(cache: NodeOpt<'_>, lhs: NodeOpt<'_>, rhs: NodeOpt<'_>) -> i64 => {
    let (mut la, mut ua, mut ea) = (zero_bound(true), zero_bound(false), false);
    let (mut lb, mut ub, mut eb) = (zero_bound(true), zero_bound(false), false);
    pg::range_deserialize(cache.as_ptr().cast(), lhs.as_ptr().cast(), &raw mut la, &raw mut ua, &raw mut ea);
    pg::range_deserialize(cache.as_ptr().cast(), rhs.as_ptr().cast(), &raw mut lb, &raw mut ub, &raw mut eb);
    i64::from(pg::range_cmp_bounds(cache.as_ptr().cast(), &raw const la, &raw const lb))
});

pg_direct!(pub(crate) range_overlap(cache: NodeOpt<'_>, lhs: NodeOpt<'_>, rhs: NodeOpt<'_>) -> u64 => u64::from(pg::range_overlaps_internal(cache.as_ptr().cast(), lhs.as_ptr().cast(), rhs.as_ptr().cast())));

pg_direct!(pub(crate) json_root(datum: u64, scalar: NodeOpt<'_>) -> ApJsonRoot => {
    let j = pg::pg_detoast_datum(datum as usize as *mut pg::varlena).cast::<pg::Jsonb>();
    let root = &raw mut (*j).root;
    let mut v = pg::JsonbValue::new_zeroed();
    let sc = pg::JsonbExtractScalar(root, &raw mut v);
    if sc && let Some(dst) = scalar {
        *dst.as_ptr().cast::<pg::JsonbValue>() = v;
    }
    let hdr = (*root).header;
    let is_arr = (hdr & pg::JB_FARRAY as u32) != 0;
    let is_obj = (hdr & pg::JB_FOBJECT as u32) != 0;
    let is_sc = (hdr & pg::JB_FSCALAR as u32) != 0;
    ApJsonRoot {
        root: root.cast(),
        numeric: if sc && v.type_.0 as i32 == JBV_NUMERIC { v.val.numeric.cast() } else { ptr::null_mut() },
        flags: u64::from(is_arr) | (u64::from(is_obj) << 1) | (u64::from(is_sc) << 2) | (u64::from(sc) << 3),
        count: i64::from((hdr & pg::JB_CMASK as u32) as i32),
        kind: i64::from(if sc {
            v.type_.0 as i32
        } else if is_arr && !is_sc {
            JBV_ARRAY_CODE
        } else {
            JBV_OBJECT_CODE
        }),
    }
});

pg_direct!(pub(crate) json_next(iterator: Ptr, value: Ptr, skip: i64) -> ApJsonNext => {
    let mut it = iterator.cast::<pg::JsonbIterator>();
    let mut lv = pg::JsonbValue::new_zeroed();
    let d = if value.is_null() { &raw mut lv } else { value.cast::<pg::JsonbValue>() };
    let tok = pg::JsonbIteratorNext(&raw mut it, d, skip != 0).0 as i32;
    let dv = &*d;
    let ty = dv.type_.0 as i32;
    let data = match ty {
        JBV_STRING => dv.val.string.val.cast(),
        JBV_NUMERIC => dv.val.numeric.cast(),
        JBV_BINARY_CODE => dv.val.binary.data.cast(),
        _ => ptr::null_mut(),
    };
    let flags = if ty == JBV_BINARY_CODE {
        let hdr = (*dv.val.binary.data).header;
        u64::from((hdr & pg::JB_FOBJECT as u32) != 0) | (u64::from((hdr & pg::JB_FARRAY as u32) != 0) << 1)
    } else {
        0
    };
    let len = match ty {
        JBV_STRING => i64::from(dv.val.string.len),
        JBV_BOOL => i64::from(dv.val.boolean),
        JBV_BINARY_CODE => i64::from(dv.val.binary.len),
        _ => 0,
    };
    ApJsonNext { iterator: it.cast(), data, flags, token: i64::from(tok), kind: i64::from(ty), len }
});

pg_direct!(pub(crate) json_key(json: Ptr, key: Ptr, len: i64) -> ApJsonKey => {
    let mut fv = pg::JsonbValue::new_zeroed();
    let hit = pg::getKeyJsonValueFromContainer(json.cast(), key.cast(), len as c_int, &raw mut fv);
    if hit.is_null() {
        return ApJsonKey { data: ptr::null_mut(), kind: -1, len: 0 };
    }
    let ty = fv.type_.0 as i32;
    let data = match ty {
        JBV_STRING => fv.val.string.val.cast(),
        JBV_NUMERIC => pg::DirectFunctionCall1Coll(Some(pg::numeric_out), 0, pg::PointerGetDatum(fv.val.numeric)) as Ptr,
        JBV_BINARY_CODE => pg::JsonbToCString(ptr::null_mut(), fv.val.binary.data, fv.val.binary.len).cast(),
        _ => ptr::null_mut(),
    };
    let out_len = match ty {
        JBV_STRING => i64::from(fv.val.string.len),
        JBV_BOOL => i64::from(fv.val.boolean),
        _ => 0,
    };
    ApJsonKey { data, kind: i64::from(ty), len: out_len }
});

pg_direct!(pub(crate) json_push(build: Ptr, token: i64, value: Ptr) -> ApJsonPush => {
    let o = sift_pg_sys::version::jsonb_push(build.cast(), pg::JsonbIteratorToken(token as u32), value.cast());
    let pairs = if !o.is_null() && (*o).type_.0 as i32 == JBV_OBJECT_CODE { i64::from((*o).val.object.nPairs) } else { 0 };
    ApJsonPush { value: o.cast(), pairs }
});

pub(crate) fn json_sizes() -> Result<ApJsonSizes, SiftError> {
    Ok(ApJsonSizes {
        value: size_of::<pg::JsonbValue>() as u64,
        build: sift_pg_sys::version::jsonb_build_size() as u64,
        item: size_of::<pg::JsonPathItem>() as u64,
    })
}

pg_direct!(pub(crate) json_path(datum: u64) -> ApJsonPath => {
    let path = pg::pg_detoast_datum(datum as usize as *mut pg::varlena).cast::<pg::JsonPath>();
    ApJsonPath { path: path.cast(), header: u64::from((*path).header) }
});

pg_direct!(pub(crate) json_find(json: Ptr, name: Ptr) -> ApJsonFind => {
    let jb = json.cast::<pg::Jsonb>();
    let ks = name.cast::<c_char>();
    let mut key = pg::JsonbValue::new_zeroed();
    key.type_ = pg::jbvType(JBV_STRING as u32);
    key.val.string.val = ks;
    key.val.string.len = cstr_bytes(ks).len() as c_int;
    let is_obj = ((*jb).root.header & pg::JB_FOBJECT as u32) != 0;
    let v = if is_obj { pg::findJsonbValueFromContainer(&raw mut (*jb).root, pg::JB_FOBJECT as u32, &raw mut key) } else { ptr::null_mut() };
    let nj = if !v.is_null() { pg::JsonbValueToJsonb(v) } else { ptr::null_mut() };
    ApJsonFind {
        value: nj.cast(),
        size: if !nj.is_null() { ptr::without_provenance_mut(pg::VARSIZE(nj.cast())) } else { ptr::null_mut() },
    }
});

pg_direct!(pub(crate) json_iter(root: Ptr) -> Ptr => pg::JsonbIteratorInit(root.cast()).cast());
pg_direct!(pub(crate) json_datum(value: Ptr) -> u64 => pg::PointerGetDatum(pg::JsonbValueToJsonb(value.cast())) as u64);

pg_direct!(pub(crate) json_literal(value: Ptr, lit: Ptr) -> u64 => {
    let (Some(v), Some(out)) = (value.cast::<pg::JsonbValue>().as_ref(), lit.cast::<CLit>().as_mut()) else {
        return 0;
    };
    let Some(parsed) = jsonpath::json_literal(v) else { return 0 };
    *out = parsed;
    1
});

pg_direct!(pub(crate) path_init(path: Ptr, item: Ptr) -> i64 => {
    pg::jspInit(item.cast(), path.cast());
    jpi_code((*item.cast::<pg::JsonPathItem>()).type_)
});

pg_direct!(pub(crate) path_next(item: Ptr, next: Ptr) -> ApPathNext => {
    let current = jpi_code((*item.cast::<pg::JsonPathItem>()).type_);
    let found = pg::jspGetNext(item.cast(), next.cast());
    ApPathNext { found: u64::from(found), current, kind: jpi_code((*next.cast::<pg::JsonPathItem>()).type_) }
});

pg_direct!(pub(crate) path_arg(item: Ptr, arg: Ptr) -> i64 => {
    pg::jspGetArg(item.cast(), arg.cast());
    jpi_code((*arg.cast::<pg::JsonPathItem>()).type_)
});

pg_direct!(pub(crate) path_args(item: Ptr, lhs: Ptr, rhs: Ptr) -> ApPathArgs => {
    pg::jspGetLeftArg(item.cast(), lhs.cast());
    pg::jspGetRightArg(item.cast(), rhs.cast());
    ApPathArgs { lhs: jpi_code((*lhs.cast::<pg::JsonPathItem>()).type_), rhs: jpi_code((*rhs.cast::<pg::JsonPathItem>()).type_) }
});

pg_direct!(pub(crate) path_string(item: Ptr) -> ApPathString => {
    let mut len = 0i32;
    let data = pg::jspGetString(item.cast(), &raw mut len);
    ApPathString { data: data.cast(), len: i64::from(len) }
});

pg_res!(pub(crate) path_key(item: Ptr) -> Ptr => {
    // SAFETY: `item` is a live `JsonPathItem` or null.
    let Some(it) = (unsafe { item.cast::<pg::JsonPathItem>().as_ref() }) else {
        return Ok(ptr::null_mut());
    };
    Ok(jsonpath::path_key(it)?.as_ptr().cast())
});

pg_res!(pub(crate) path_vars(node: Ptr) -> ApPathVars => {
    // SAFETY: `node` is a live PG `Node` or null.
    let object = jsonpath::variables(unsafe { PgRef::from_raw(node.cast()) })?;
    Ok(ApPathVars { vars: object.flatten().as_ptr().cast(), ok: u64::from(object.is_some()) })
});

pg_direct!(pub(crate) path_has_next(item: Ptr) -> u64 => u64::from((*item.cast::<pg::JsonPathItem>()).nextPos > 0));
pg_direct!(pub(crate) path_compare(item: Ptr) -> u64 => i64::from(sift_pg_agg_exec::abi::misc::jsonpath_cmp_op((*item.cast::<pg::JsonPathItem>()).type_.0 as c_int)) as u64);

pg_res!(pub(crate) path_literal(item: Ptr, vars: Ptr, lit: Ptr) -> u64 => {
    // SAFETY: `item`, `vars`, and `lit` are live PG/ABI pointers from the planner.
    let (Some(it), Some(out), vars_ref) = (unsafe {
        (item.cast::<pg::JsonPathItem>().as_ref(), lit.cast::<CLit>().as_mut(), PgRef::from_raw(vars.cast()))
    }) else {
        return Ok(0);
    };
    let Some(parsed) = jsonpath::path_literal(it, vars_ref)? else {
        return Ok(0);
    };
    *out = parsed;
    Ok(1)
});
