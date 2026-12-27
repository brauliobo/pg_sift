//! Ergonomic Rust wrappers around the 6 `SIFT_HOST_TRY`-guarded C leaf
//! functions in `src/host_pg/agg_plan_pg_unnest.c`.

use crate::plan::host::{client, pg_leaf};
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostPlannerInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::plan::abi::unnest::CLit;
pub use crate::plan::host::unnest::node_inspect_hint;
pub use crate::plan::unnest::host_plan::*;
use sift_pg_agg_abi::agg::CSiftAggSpec;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;

/* Normalized node tags returned by `sift_pg_un_node_inspect`. */
pub const UNNEST_TAG_VAR: u16 = 1;
pub const UNNEST_TAG_CONST: u16 = 2;
pub const UNNEST_TAG_PARAM: u16 = 3;
pub const UNNEST_TAG_OPEXPR: u16 = 4;
pub const UNNEST_TAG_FUNCEXPR: u16 = 5;
pub const UNNEST_TAG_BOOLEXPR: u16 = 6;
pub const UNNEST_TAG_NULLTEST: u16 = 7;
pub const UNNEST_TAG_BOOLEANTEST: u16 = 8;
pub const UNNEST_TAG_CASEEXPR: u16 = 9;
pub const TAG_CASETESTEXPR: u16 = 11;
pub const UNNEST_TAG_SAOP: u16 = 12;
pub const UNNEST_TAG_DISTINCTEXPR: u16 = 13;
pub const TAG_RELABELTYPE: u16 = 14;
pub const UNNEST_TAG_COERCEVIAIO: u16 = 15;
pub const UNNEST_TAG_PHV: u16 = 16;
pub const UNNEST_TAG_SUBLINK: u16 = 17;
pub const UNNEST_TAG_SUBPLAN: u16 = 18;
pub const TAG_ALTSUBPLAN: u16 = 19;
pub const UNNEST_TAG_AGGREF: u16 = 20;
pub const UNNEST_TAG_WINDOWFUNC: u16 = 21;
pub const UNNEST_TAG_TARGETENTRY: u16 = 22;
pub const UNNEST_TAG_RESTRICTINFO: u16 = 23;
pub const UNNEST_TAG_QUERY: u16 = 24;
pub const UNNEST_TAG_FROMEXPR: u16 = 25;
pub const UNNEST_TAG_JOINEXPR: u16 = 26;
pub const UNNEST_TAG_RTE: u16 = 27;
pub const UNNEST_TAG_RTR: u16 = 29;
pub const UNNEST_TAG_LIST: u16 = 30;
pub const UNNEST_TAG_COALESCE: u16 = 32;
pub const UNNEST_TAG_MINMAX: u16 = 33;
pub const TAG_ROWCOMPARE: u16 = 34;
pub const TAG_JSONEXPR: u16 = 35;
pub const TAG_ARRAYEXPR: u16 = 36;
pub const TAG_SUBSCRIPTING: u16 = 37;

/// Matches `SiftUnPgNode` in `src/host_pg/agg_plan_pg_unnest.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftUnPgNode {
    pub u64s: [u64; 2],
    pub f64: f64,
    pub ptrs: [*mut c_void; 8],
    pub cstr: *const c_char,
    pub u32s: [u32; 4],
    pub i32s: [i32; 8],
    pub tag: u16,
    pub _pad: [u16; 3],
}

impl Default for SiftUnPgNode {
    fn default() -> Self {
        Self {
            u64s: [0; 2],
            f64: 0.0,
            ptrs: [ptr::null_mut(); 8],
            cstr: ptr::null(),
            u32s: [0; 4],
            i32s: [0; 8],
            tag: 0,
            _pad: [0; 3],
        }
    }
}

pub(crate) mod requests {
    use core::ffi::c_void;
    macro_rules! request {
    ($name:ident { $($field:ident: $ty:ty),* }) => {
        #[derive(Default, Copy, Clone, Debug)]
        pub(crate) struct $name { $(pub(crate) $field:$ty,)* }
    };
}
    request!(Equal { arg0: *mut c_void, arg1: *mut c_void, u64s: [u64;4] });
    request!(CopyNode { arg0: *mut c_void });
    request!(ExpressionInfo { arg0: *mut c_void, u64s: [u64;4] });
    request!(StripRelabel { arg0: *mut c_void });
    request!(FunctionArgs { arg0: *mut c_void });
    request!(MakeValue { arg0: *mut c_void, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(BooleanConstant { arg0: *mut c_void, i32s: [i32;8] });
    request!(NullConstant { arg0: *mut c_void, u32s: [u32;8], i32s: [i32;8] });
    request!(BooleanExpression { arg0: *mut c_void, i32s: [i32;8] });
    request!(MakeOperator { arg0: *mut c_void, arg1: *mut c_void, u32s: [u32;8], i32s: [i32;8] });
    request!(ImplicitAnd { arg0: *mut c_void });
    request!(ExplicitAnd { arg0: *mut c_void });
    request!(FromExpression { arg0: *mut c_void, arg1: *mut c_void });
    request!(TargetEntry { arg0: *mut c_void, arg1: *mut c_void, i32s: [i32;8] });
    request!(MakeString { arg0: *mut c_void });
    request!(VarClause { arg0: *mut c_void, i32s: [i32;8] });
    request!(VarNumbers { arg0: *mut c_void, arg1: *mut c_void });
    request!(LevelVars { arg0: *mut c_void, arg1: *mut c_void, i32s: [i32;8] });
    request!(EntryByNumber { arg0: *mut c_void, i32s: [i32;8] });
    request!(ChangeVars { arg0: *mut c_void, u32s: [u32;8], i32s: [i32;8] });
    request!(FixOperators { arg0: *mut c_void });
    request!(Volatile { arg0: *mut c_void, u64s: [u64;4] });
    request!(Subplans { arg0: *mut c_void, u64s: [u64;4] });
    request!(Aggregates { arg0: *mut c_void, u64s: [u64;4] });
    request!(Windows { arg0: *mut c_void, u64s: [u64;4] });
    request!(Sublinks { arg0: *mut c_void, u64s: [u64;4] });
    request!(Children { arg0: *mut c_void });
    request!(Mutate { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut sift_abi::HostPlannerInfo, arg4: *mut c_void, i32s: [i32;8] });
    request!(Walk { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, u64s: [u64;4], i32s: [i32;8] });
    request!(EditNode { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, u32s: [u32;8], i32s: [i32;8] });
    request!(CheckStack {});
    request!(ExpandRte { arg0: *mut c_void, arg1: *mut c_void, i32s: [i32;8] });
    request!(Permissions { arg0: *mut c_void, arg1: *mut c_void });
    request!(BaseType {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(ElementType {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(ArrayType {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(OperatorInfo { arg0: *mut c_void, u64s: [u64;4], u32s: [u32;8] });
    request!(FunctionInfo {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(Deterministic {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(JoinSupport {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(TypeLayout {
        u32s: [u32; 8],
        i32s: [i32; 8]
    });
    request!(TypeCache {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(BtreeClass {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(BtreeFamily {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(OperatorStrategy {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(FamilyMember {
        u64s: [u64; 4],
        u32s: [u32; 8],
        i32s: [i32; 8]
    });
    request!(AttributeLayout {
        u32s: [u32; 8],
        i32s: [i32; 8]
    });
    request!(AttributeName { arg0: *mut c_void, u64s: [u64;4], u32s: [u32;8] });
    request!(PageCost {
        f64s: [f64; 4],
        u32s: [u32; 8]
    });
    request!(HasSubclass {
        u64s: [u64; 4],
        u32s: [u32; 8]
    });
    request!(RelationInfo { arg0: *mut c_void, u64s: [u64;4] });
    request!(IndexPredicate { arg0: *mut c_void });
    request!(Strategies { arg0: *mut c_void, u32s: [u32;8] });
    request!(WorkLimit { u64s: [u64; 4] });
    request!(PlannerSettings {
        i64s: [i64; 4],
        f64s: [f64; 4],
        u32s: [u32; 8]
    });
    request!(ClampRows { f64s: [f64; 4] });
    request!(QualCost { arg0: *mut c_void, arg1: *mut sift_abi::HostPlannerInfo, f64s: [f64;4] });
    request!(Selectivity { arg0: *mut sift_abi::HostPlannerInfo, arg1: *mut c_void, f64s: [f64;4], i32s: [i32;8] });
    request!(VariableStats { arg0: *mut c_void, arg1: *mut c_void, f64s: [f64;4] });
    request!(CatalogCheck { arg0: *mut c_void, arg1: *mut c_void, u64s: [u64;4], u32s: [u32;8] });
    request!(PlanFields { arg0: *mut c_void, arg1: *mut c_void, u32s: [u32;8] });
    request!(AllocatePlan { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void });
    request!(PlannerInfo { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, arg6: *mut c_void, arg7: *mut c_void, u64s: [u64;4], i32s: [i32;8] });
    request!(PlannerRelation { arg0: *mut c_void, arg1: *mut c_void, u32s: [u32;8], i32s: [i32;8] });
    request!(RelationPaths { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, arg6: *mut c_void, arg7: *mut c_void, f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(SetRows { arg0: *mut c_void, f64s: [f64;4] });
    request!(PathRows { arg0: *mut c_void, u64s: [u64;4], f64s: [f64;4], i32s: [i32;8] });
    request!(PathInfo { arg0: *mut c_void, arg1: *mut c_void, u32s: [u32;8], i32s: [i32;8] });
    request!(PathTarget { arg0: *mut c_void });
    request!(Sources { arg0: *mut c_void, arg1: *mut c_void, i32s: [i32;8] });
    request!(SourceInfo { arg0: *mut c_void, u32s: [u32;8], i32s: [i32;8] });
    request!(CloseSource { arg0: *mut c_void, i32s: [i32;8] });
    request!(JoinPath { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, f64s: [f64;4] });
    request!(PlanTarget { arg0: *mut c_void, arg1: *mut c_void, i32s: [i32;8] });
    request!(PlanCosts { arg0: *mut c_void, arg1: *mut c_void, u64s: [u64;4], i32s: [i32;8] });
    request!(PricePlan { arg0: *mut c_void, arg1: *mut c_void, u64s: [u64;4], f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(PlanInput { arg0: *mut c_void, arg1: *mut c_void, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(PlanOutput { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, u64s: [u64;4], f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(PlanAction { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(SwitchContext { arg0: *mut c_void });
    request!(Allocate { arg0: *mut c_void, arg1: *mut c_void, u64s: [u64;4], i32s: [i32;8] });
    request!(Datum { arg0: *mut c_void, u64s: [u64;4], f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(Array { arg0: *mut c_void, arg1: *mut c_void, u64s: [u64;4], i64s: [i64;4], f64s: [f64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(VectorExpr { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(PipeExec { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, i32s: [i32;8] });
    request!(TupleExec { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, arg3: *mut c_void, arg4: *mut c_void, arg5: *mut c_void, u64s: [u64;4], i32s: [i32;8] });
    request!(RecordFunction { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(JsonValue { arg0: *mut c_void, arg1: *mut c_void, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
    request!(JsonPath { arg0: *mut c_void, arg1: *mut c_void, arg2: *mut c_void, u64s: [u64;4], u32s: [u32;8], i32s: [i32;8] });
}

#[inline]
pub fn node_inspect(n: *const c_void) -> Result<SiftUnPgNode, SiftError> {
    node_inspect_hint(n, 0)
}

/* ---- List & Bitmapset convenience wrappers ---- */

pub fn list_len(l: *const c_void) -> Result<i32, SiftError> {
    Ok(client::list_length(l.cast()) as i32)
}

pub fn list_nth(l: *const c_void, i: i32) -> Result<*mut c_void, SiftError> {
    Ok(client::list_ptr(l.cast(), i.into()) as *mut c_void)
}

pub fn list_nth_int(l: *const c_void, i: i32) -> Result<i32, SiftError> {
    Ok(crate::plan::host::client::list_int(l.cast(), i.into()) as i32)
}

pub fn list_nth_oid(l: *const c_void, i: i32) -> Result<u32, SiftError> {
    Ok(crate::plan::host::client::list_oid(l.cast(), i.into()) as u32)
}

pub fn list_nth_cell_ptr_addr(l: *const c_void, i: i32) -> Result<*mut *mut c_void, SiftError> {
    Ok(crate::plan::host::client::list_slot(l.cast(), i.into()) as *mut *mut c_void)
}

pub fn list_set_nth(l: *mut c_void, i: i32, val: *mut c_void) -> Result<(), SiftError> {
    crate::plan::host::client::list_replace(l.cast(), i.into(), val);
    Ok(())
}

pub fn lappend(l: *mut c_void, x: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_leaf::append(l, x)
}

pub fn lappend_int(l: *mut c_void, x: i32) -> Result<*mut c_void, SiftError> {
    pg_leaf::append_int(l, x.into())
}

pub fn lappend_oid(l: *mut c_void, x: u32) -> Result<*mut c_void, SiftError> {
    pg_leaf::append_oid(l, x.into())
}

pub fn list_make1(a: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_leaf::list1(a)
}

pub fn list_make2(a: *mut c_void, b: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_leaf::list2(a, b)
}

pub fn list_make3(
    a: *mut c_void,
    b: *mut c_void,
    c: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    pg_leaf::list3(a, b, c)
}

pub fn list_copy(l: *const c_void) -> Result<*mut c_void, SiftError> {
    pg_leaf::copy_list(l.cast_mut())
}

pub fn list_concat(a: *mut c_void, b: *const c_void) -> Result<*mut c_void, SiftError> {
    pg_leaf::concat(a, b.cast_mut())
}

pub fn list_concat_copy(a: *const c_void, b: *const c_void) -> Result<*mut c_void, SiftError> {
    pg_leaf::concat_copy(a.cast_mut(), b.cast_mut())
}

pub fn list_insert_nth(l: *mut c_void, pos: i32, x: *mut c_void) -> Result<*mut c_void, SiftError> {
    pg_leaf::insert(l, pos.into(), x)
}

pub fn list_free(l: *mut c_void) -> Result<(), SiftError> {
    pg_leaf::free_list(l)?;
    Ok(())
}

pub fn list_member(l: *const c_void, x: *const c_void) -> Result<bool, SiftError> {
    Ok(pg_leaf::list_member(l.cast_mut(), x.cast_mut())? != 0)
}

pub fn list_member_ptr(l: *const c_void, x: *const c_void) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_ptr(l.cast(), x.cast_mut()) != 0)
}

pub fn list_member_int(l: *const c_void, x: i32) -> Result<bool, SiftError> {
    Ok(crate::plan::host::client::contains_int(l.cast(), x.into()) != 0)
}

pub fn bms_is_empty(a: *const c_void) -> Result<bool, SiftError> {
    Ok(a.is_null())
}

pub fn bms_is_member(x: i32, a: *const c_void) -> Result<bool, SiftError> {
    Ok(client::bitmap(a.cast()).member(x))
}

pub fn bms_equal(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    Ok(client::bitmap(a.cast()).equals(client::bitmap(b.cast())))
}

pub fn bms_is_subset(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    Ok(client::bitmap(a.cast()).subset(client::bitmap(b.cast())))
}

pub fn bms_overlap(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    Ok(client::bitmap(a.cast()).overlaps(client::bitmap(b.cast())))
}

pub fn bms_num_members(a: *const c_void) -> Result<i32, SiftError> {
    Ok(client::bitmap(a.cast()).count() as i32)
}

pub fn bms_next_member(a: *const c_void, prev: i32) -> Result<i32, SiftError> {
    Ok(client::bitmap(a.cast()).next(prev))
}

pub fn bms_singleton_member(a: *const c_void) -> Result<i32, SiftError> {
    Ok(client::bitmap(a.cast()).next(-1))
}

pub fn bms_make_singleton(x: i32) -> Result<*mut c_void, SiftError> {
    pg_leaf::bms_singleton(x.into())
}

pub fn bms_add_member(a: *mut c_void, x: i32) -> Result<*mut c_void, SiftError> {
    pg_leaf::bms_add_member(a, x.into())
}

pub fn bms_free(a: *mut c_void) -> Result<(), SiftError> {
    if !a.is_null() {
        pg_leaf::bms_free(a)?;
    }
    Ok(())
}

/* ---- AST helpers ---- */

pub fn pg_equal(a: *const c_void, b: *const c_void) -> Result<bool, SiftError> {
    let mut r = requests::Equal::default();
    r.arg0 = a.cast_mut();
    r.arg1 = b.cast_mut();
    Ok(r.execute()?.u64s[0] != 0)
}

pub fn pg_copy(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = requests::CopyNode::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute()?.arg0)
}

pub fn expr_type(n: *const c_void) -> Result<u32, SiftError> {
    let mut r = requests::ExpressionInfo::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute(3)?.u64s[0] as u32)
}

pub fn expr_typmod(n: *const c_void) -> Result<i32, SiftError> {
    let mut r = requests::ExpressionInfo::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute(4)?.u64s[0] as i32)
}

pub fn expr_collation(n: *const c_void) -> Result<u32, SiftError> {
    let mut r = requests::ExpressionInfo::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute(5)?.u64s[0] as u32)
}

pub fn expr_input_collation(n: *const c_void) -> Result<u32, SiftError> {
    let mut r = requests::ExpressionInfo::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute(6)?.u64s[0] as u32)
}

pub fn strip_relabel(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = requests::StripRelabel::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute()?.arg0)
}

pub fn strip_relabel_const(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = requests::StripRelabel::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute()?.arg0)
}

pub fn func_args(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = requests::FunctionArgs::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute()?.arg0)
}

pub fn make_var(
    varno: u32,
    attno: i32,
    vartype: u32,
    typmod: i32,
    collid: u32,
    levelsup: u32,
) -> Result<*mut c_void, SiftError> {
    let mut r = requests::MakeValue::default();
    r.u32s[0] = varno;
    r.i32s[0] = attno;
    r.u32s[1] = vartype;
    r.i32s[1] = typmod;
    r.u32s[2] = collid;
    r.u32s[3] = levelsup;
    Ok(r.execute(10)?.arg0)
}

pub fn make_const(
    typid: u32,
    typmod: i32,
    collid: u32,
    len: i32,
    val: u64,
    isnull: bool,
    byval: bool,
) -> Result<*mut c_void, SiftError> {
    let mut r = requests::MakeValue::default();
    r.u32s[0] = typid;
    r.i32s[0] = typmod;
    r.u32s[1] = collid;
    r.i32s[1] = len;
    r.u64s[0] = val;
    r.i32s[2] = i32::from(isnull);
    r.i32s[3] = i32::from(byval);
    Ok(r.execute(11)?.arg0)
}

pub fn make_bool_const(val: bool, isnull: bool) -> Result<*mut c_void, SiftError> {
    let mut r = requests::BooleanConstant::default();
    r.i32s[0] = i32::from(val);
    r.i32s[1] = i32::from(isnull);
    Ok(r.execute()?.arg0)
}

pub fn make_null_const(typid: u32, typmod: i32, collid: u32) -> Result<*mut c_void, SiftError> {
    let mut r = requests::NullConstant::default();
    r.u32s[0] = typid;
    r.i32s[0] = typmod;
    r.u32s[1] = collid;
    Ok(r.execute()?.arg0)
}

pub fn make_bool_expr(boolop: i32, args: *mut c_void, loc: i32) -> Result<*mut c_void, SiftError> {
    let mut r = requests::BooleanExpression::default();
    r.i32s[0] = boolop;
    r.arg0 = args;
    r.i32s[1] = loc;
    Ok(r.execute()?.arg0)
}

#[allow(clippy::too_many_arguments)]
pub fn make_opclause(
    opno: u32,
    resulttype: u32,
    retset: bool,
    left: *mut c_void,
    right: *mut c_void,
    opcollid: u32,
    inputcollid: u32,
    set_funcid: bool,
) -> Result<*mut c_void, SiftError> {
    let mut r = requests::MakeOperator::default();
    r.u32s[0] = opno;
    r.u32s[1] = resulttype;
    r.i32s[0] = i32::from(retset);
    r.arg0 = left;
    r.arg1 = right;
    r.u32s[2] = opcollid;
    r.u32s[3] = inputcollid;
    r.i32s[1] = i32::from(set_funcid);
    Ok(r.execute()?.arg0)
}

pub fn make_ands_implicit(e: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = requests::ImplicitAnd::default();
    r.arg0 = e.cast_mut();
    Ok(r.execute()?.arg0)
}

pub fn make_ands_explicit(l: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut r = requests::ExplicitAnd::default();
    r.arg0 = l;
    Ok(r.execute()?.arg0)
}

pub fn make_string_cstr(s: *const c_char) -> Result<*mut c_void, SiftError> {
    let mut r = requests::MakeString::default();
    r.arg0 = s.cast_mut().cast();
    Ok(r.execute()?.arg0)
}

pub fn pull_var_clause(n: *const c_void, flags: i32) -> Result<*mut c_void, SiftError> {
    let mut r = requests::VarClause::default();
    r.arg0 = n.cast_mut();
    r.i32s[0] = flags;
    Ok(r.execute()?.arg0)
}

pub fn pull_varnos(root: *mut HostPlannerInfo, n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = requests::VarNumbers::default();
    r.arg0 = root.cast();
    r.arg1 = n.cast_mut();
    Ok(r.execute()?.arg0)
}

pub fn pull_varnos_of_level(
    root: *mut HostPlannerInfo,
    n: *const c_void,
    level: i32,
) -> Result<*mut c_void, SiftError> {
    let mut r = requests::LevelVars::default();
    r.arg0 = root.cast();
    r.arg1 = n.cast_mut();
    r.i32s[0] = level;
    Ok(r.execute()?.arg0)
}

pub fn get_tle_by_resno(tlist: *const c_void, resno: i32) -> Result<*mut c_void, SiftError> {
    let mut r = requests::EntryByNumber::default();
    r.arg0 = tlist.cast_mut();
    r.i32s[0] = resno;
    Ok(r.execute()?.arg0)
}

pub fn contain_volatile(n: *const c_void) -> Result<bool, SiftError> {
    let mut r = requests::Volatile::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute()?.u64s[0] != 0)
}

pub fn contain_subplans(n: *const c_void) -> Result<bool, SiftError> {
    let mut r = requests::Subplans::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute()?.u64s[0] != 0)
}

pub fn node_children(n: *const c_void) -> Result<*mut c_void, SiftError> {
    let mut r = requests::Children::default();
    r.arg0 = n.cast_mut();
    Ok(r.execute()?.arg0)
}

pub fn check_stack_and_interrupts() -> Result<(), SiftError> {
    requests::CheckStack::default().execute()?;
    Ok(())
}

/* ---- Catalog helpers ---- */

pub fn get_base_type(oid: u32) -> Result<u32, SiftError> {
    let mut r = requests::BaseType::default();
    r.u32s[0] = oid;
    Ok(r.execute()?.u64s[0] as u32)
}

pub fn get_element_type(oid: u32) -> Result<u32, SiftError> {
    let mut r = requests::ElementType::default();
    r.u32s[0] = oid;
    Ok(r.execute()?.u64s[0] as u32)
}

pub fn get_opcode(opno: u32) -> Result<u32, SiftError> {
    let mut r = requests::OperatorInfo::default();
    r.u32s[0] = opno;
    Ok(r.execute(4)?.u64s[0] as u32)
}

pub fn get_commutator(opno: u32) -> Result<u32, SiftError> {
    let mut r = requests::OperatorInfo::default();
    r.u32s[0] = opno;
    Ok(r.execute(5)?.u64s[0] as u32)
}

pub fn get_negator(opno: u32) -> Result<u32, SiftError> {
    let mut r = requests::OperatorInfo::default();
    r.u32s[0] = opno;
    Ok(r.execute(6)?.u64s[0] as u32)
}

pub fn get_typlenbyvalalign(oid: u32) -> Result<(i16, bool, i8), SiftError> {
    let mut r = requests::TypeLayout::default();
    r.u32s[0] = oid;
    let out = r.execute()?;
    Ok((out.i32s[0] as i16, out.i32s[1] != 0, out.i32s[2] as i8))
}

pub fn pg_globals() -> Result<(f64, f64, i64, bool, bool), SiftError> {
    let out = requests::PlannerSettings::default().execute()?;
    Ok((
        out.f64s[0],
        out.f64s[1],
        out.i64s[0],
        (out.u32s[0] & 1) != 0,
        (out.u32s[0] & 2) != 0,
    ))
}

pub fn agg_type_native(oid: u32) -> Result<bool, SiftError> {
    let mut r = requests::CatalogCheck::default();
    r.u32s[0] = oid;
    Ok(r.execute(35)?.u64s[0] != 0)
}

pub fn agg_key_generic(
    spec: *const CSiftAggSpec,
    k: *const CSiftAggCol,
) -> Result<bool, SiftError> {
    let mut r = requests::CatalogCheck::default();
    r.arg0 = spec.cast_mut().cast();
    r.arg1 = k.cast_mut().cast();
    Ok(r.execute(36)?.u64s[0] != 0)
}

pub fn text_bytes_equal(collid: u32) -> Result<bool, SiftError> {
    let mut r = requests::CatalogCheck::default();
    r.u32s[0] = collid;
    Ok(r.execute(34)?.u64s[0] != 0)
}

/* ---- Shared callback, AST mutation, memory, array & JSONB helpers ---- */

/// Marshals a Rust `Result` back into C mutator/walker `(st, err)` slots.
#[inline]
pub unsafe fn cb_finish<T>(
    res: Result<T, SiftError>,
    fallback: T,
    st: *mut SiftStatus,
    err: *mut SiftErrBuf,
) -> T {
    match res {
        Ok(v) => v,
        Err(e) => {
            // SAFETY: `st` and `err` are valid C callback error slots.
            unsafe {
                if let Some(eb) = err.as_mut() {
                    e.write_to_buf(eb);
                }
                *st = e.status();
            }
            fallback
        }
    }
}

/// Calls `expression_tree_mutator` via `ast_op(33)` with `(n, cb, ctx)`.
#[inline]
pub fn mutator_recurse(
    n: *mut c_void,
    cb: *mut c_void,
    ctx: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let mut mr = requests::Mutate::default();
    mr.arg0 = n;
    mr.arg1 = cb;
    mr.arg2 = ctx;
    Ok(mr.execute()?.arg0)
}

/// Sets the LHS / operand of a copied PG node via `ast_op(36)` sub-op `kind`.
#[inline]
pub fn ast_set_lhs(kind: i32, node: *mut c_void, val: *mut c_void) -> Result<(), SiftError> {
    let mut sr = requests::EditNode::default();
    sr.i32s[0] = kind;
    sr.arg0 = node;
    sr.arg1 = val;
    sr.execute(36)?;
    Ok(())
}

/// Deconstructs an already-detoasted PG `ArrayType *` pointer via `exec_op(4)`.
pub(crate) fn deconstruct_array_datum(
    arr_ptr: *mut c_void,
    elem_oid: u32,
) -> Result<(requests::Array, i16, bool), SiftError> {
    let (len, byval, align) = get_typlenbyvalalign(elem_oid)?;
    let mut dr = requests::Array::default();
    dr.i32s[0] = 1;
    dr.i32s[1] = i32::from(len);
    dr.i32s[2] = i32::from(byval);
    dr.i32s[3] = i32::from(align as u8);
    dr.u32s[0] = elem_oid;
    dr.arg0 = arr_ptr;
    Ok((dr.execute()?, len, byval))
}

#[inline]
pub fn jb_iter_init(container: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut ir = requests::JsonValue::default();
    ir.i32s[0] = 1;
    ir.arg0 = container;
    Ok(ir.execute()?.arg0)
}

#[inline]
pub(crate) fn jb_iter_next(
    it: *mut c_void,
    out_jbv: *mut c_void,
    skip_nested: bool,
) -> Result<requests::JsonValue, SiftError> {
    let mut r = requests::JsonValue::default();
    r.i32s[0] = 2;
    r.i32s[1] = i32::from(skip_nested);
    r.arg0 = it;
    r.arg1 = out_jbv;
    r.execute()
}

pub fn mcxt_switch(cx: *mut HostMemCtx) -> Result<*mut HostMemCtx, SiftError> {
    let mut r = requests::SwitchContext::default();
    r.arg0 = cx.cast();
    Ok(r.execute()?.arg0.cast())
}

pub fn mcxt_alloc(cx: *mut HostMemCtx, sz: usize, zero: bool) -> Result<*mut c_void, SiftError> {
    let mut r = requests::Allocate::default();
    r.i32s[0] = i32::from(zero);
    r.arg0 = cx.cast();
    r.u64s[0] = sz as u64;
    Ok(r.execute()?.arg0)
}

pub fn alloc_if<T>(
    cx: *mut HostMemCtx,
    cond: bool,
    count: usize,
    zero: bool,
) -> Result<*mut T, SiftError> {
    if !cond {
        return Ok(ptr::null_mut());
    }
    Ok(mcxt_alloc(cx, count * core::mem::size_of::<T>(), zero)?.cast())
}

pub fn mcxt_alloc_aligned(
    cx: *mut HostMemCtx,
    sz: usize,
    align: usize,
    flags: i32,
) -> Result<*mut c_void, SiftError> {
    let mut r = requests::Allocate::default();
    r.i32s[0] = 2;
    r.i32s[1] = flags;
    r.arg0 = cx.cast();
    r.u64s[0] = sz as u64;
    r.u64s[1] = align as u64;
    Ok(r.execute()?.arg0)
}

pub fn mcxt_repalloc(ptr: *mut c_void, sz: usize) -> Result<*mut c_void, SiftError> {
    let mut r = requests::Allocate::default();
    r.i32s[0] = 3;
    r.arg1 = ptr;
    r.u64s[0] = sz as u64;
    Ok(r.execute()?.arg0)
}

pub fn mcxt_pfree(ptr: *mut c_void) -> Result<(), SiftError> {
    if ptr.is_null() {
        return Ok(());
    }
    // SAFETY: `sift_host_free` is a non-throwing wrapper around `pfree`.
    unsafe { crate::c_host::sift_host_free(ptr) };
    Ok(())
}

pub fn mcxt_current() -> Result<*mut HostMemCtx, SiftError> {
    let mut r = requests::Allocate::default();
    r.i32s[0] = 9;
    Ok(r.execute()?.arg0.cast())
}

pub fn text_datum_to_cstr(d: u64) -> Result<*mut c_char, SiftError> {
    let mut r = requests::Datum::default();
    r.i32s[0] = 2;
    r.u64s[0] = d;
    Ok(r.execute()?.arg0.cast())
}

pub fn cstr_to_text_datum(s: &CStr) -> Result<u64, SiftError> {
    let mut r = requests::Datum::default();
    r.i32s[0] = 1;
    r.arg0 = s.as_ptr().cast_mut().cast();
    Ok(r.execute()?.u64s[0])
}

pub fn jb_lit(jbv: *const c_void, out: *mut CLit) -> Result<bool, SiftError> {
    let mut r = requests::JsonValue::default();
    r.i32s[0] = 6;
    r.arg0 = jbv.cast_mut();
    r.arg1 = out.cast();
    Ok(r.execute()?.u64s[0] != 0)
}

pub fn rs_own(
    cx: *mut HostMemCtx,
    ptr: *mut c_void,
    drop_fn: unsafe extern "C" fn(*mut c_void),
) -> Result<*mut c_void, SiftError> {
    let mut r = requests::PipeExec::default();
    r.i32s[0] = 13;
    r.arg0 = cx.cast();
    r.arg1 = ptr;
    r.arg2 = drop_fn as *mut c_void;
    Ok(r.execute()?.arg0)
}
