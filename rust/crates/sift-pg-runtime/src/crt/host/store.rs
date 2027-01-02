use crate::abi::pg_types::CStripVarOut;
use crate::crt::cstr_or_empty;
use crate::crt::host::pg_syms::{GetCurrentCommandId, get_op_opfamily_strategy, sift_catalog, sift_format_version};
use crate::crt::host::{ERRCODE_OBJECT_NOT_IN_PREREQ, pg, pg_err};
use crate::csys::store::{COrderOps, CStoreOps, OwnsRelFn, register, require_store_of, store_of};
use crate::csys::store_qual::{CTableColInfo, sift_rs_store_table_qual};
use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::handles::{SiftColSchema, SiftStoreSchema};
use sift_host::SiftError;
use sift_pg_agg_plan_cold::plan::quarantine::pg_entry::quarantine_state;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::sys::runtime::quarantine::QuarState;
use sift_pg_sys::pg::{ArrayType, SharedInvalidMessageCounter};
use sift_pg_sys::pg::{IsTransactionState, get_element_type};
pub(crate) fn sift_store_host_catalog_am(is_table: bool) -> u32 {
    // SAFETY: the catalog of our access methods is null or set up.
    let cat = unsafe { sift_catalog().as_ref() };
    cat.map_or(0, |c| if is_table { c.tbl_am } else { c.col_am })
}
pub(crate) unsafe fn sift_store_host_raise_no_owner(relid: u32) -> SiftError {
    let lbl = unsafe { cstr_or_empty(sift_pg_sys::pg::get_rel_name(relid)) };
    let msg = format!("relation {lbl} is no longer stored by a format of pg_sift");
    pg_err(
        ERRCODE_OBJECT_NOT_IN_PREREQ as u32,
        &msg,
        None,
        Some("Run the statement again: its plan was made before the access method of the relation changed."),
    )
}
pub(crate) unsafe fn sift_store_host_call_owns_rel(
    f: OwnsRelFn,
    relid: u32,
    is_table: bool,
) -> Result<bool, SiftError> {
    unsafe { sift_pg_base::pg::pg_try_call(|| f(relid, is_table)) }
}
pub(crate) fn sift_qual_host_col_info(schema: &SiftColSchema, attno: i16) -> CTableColInfo {
    let schema = ptr::from_ref(schema).cast();
    // SAFETY: the schema is one of a store, and a column it gives is read at once.
    unsafe {
        let col = pg::sift_crt_pg_schema_column(schema, attno).cast::<sift_abi::ffi::CSiftColDef>();
        col.as_ref().map_or_else(CTableColInfo::default, |d| CTableColInfo {
            holds: true,
            flags: d.flags,
            lanes: d.lanes,
            store: d.store,
            col_type: d.col_type,
            scale: c_int::from(d.scale),
            opfamily: pg::sift_crt_pg_opfamily(schema, attno) as u32,
            is_varlena_timetz_other: matches!(d.col_type, 0 | 19 | 22),
        })
    }
}
/// A node of an expression of the planner.
pub(crate) type Node<'a> = PgRef<'a, PgNode>;
/// The node behind a pointer that PostgreSQL wrote, if any.
fn node_of<'a>(address: u64) -> Option<Node<'a>> {
    // SAFETY: the record that PostgreSQL filled holds null or a node of the expression it was asked about.
    unsafe { PgRef::from_raw(ptr::with_exposed_provenance(address as usize)) }
}
pub(crate) fn sift_qual_host_node_expr_type(node: Node<'_>) -> Result<u32, SiftError> {
    // SAFETY: a live expression.
    unsafe { pg::sift_crt_pg_expr_type(node.as_ptr()) }
}
/// A constant of an expression, when the node is one.
pub(crate) struct ExprConst {
    pub(crate) datum: usize,
    pub(crate) typid: u32,
    pub(crate) is_const: bool,
    pub(crate) is_null: bool,
}
pub(crate) fn sift_qual_host_const_info(node: Node<'_>) -> ExprConst {
    let mut raw = [0u64; 4];
    // SAFETY: a live expression, and the record is writable.
    unsafe { pg::sift_crt_pg_const_fields(node.as_ptr(), raw.as_mut_ptr().cast()) };
    ExprConst { is_const: raw[0] != 0, is_null: raw[1] != 0, typid: raw[2] as u32, datum: raw[3] as usize }
}
pub(crate) unsafe fn sift_qual_host_numeric_exact(scale: c_int, datum: usize, eq: bool) -> Result<bool, SiftError> {
    pg::sift_crt_pg_key_fits(datum as u64, u64::from(eq), i64::from(scale)).map(|v| v != 0)
}
pub(crate) fn sift_qual_host_strip_var(node: Node<'_>) -> CStripVarOut {
    let mut raw = [0u64; 4];
    // SAFETY: a live expression, and the record is writable.
    unsafe { pg::sift_crt_pg_var_fields(node.as_ptr(), raw.as_mut_ptr().cast()) };
    CStripVarOut { is_var: raw[0] != 0, levelsup: raw[1] as u32, attno: raw[2] as u16 as i16 }
}
pub(crate) fn sift_qual_host_clause_kind(clause: Node<'_>) -> u32 {
    // SAFETY: a live expression.
    unsafe { pg::sift_crt_pg_clause_kind(clause.as_ptr()) as u32 }
}
/// A `Var` or a boolean test written as the comparison it stands for.
pub(crate) fn sift_qual_host_bool_qual<'a>(clause: Node<'a>) -> Result<Option<Node<'a>>, SiftError> {
    let qual = unsafe { store_bool_qual(clause.as_ptr())? };
    Ok(node_of(qual.expose_provenance() as u64))
}
/// A copy of an operator expression, and its operands.
pub(crate) struct OpCopy<'a> {
    pub(crate) q: Node<'a>,
    pub(crate) left: Option<Node<'a>>,
    pub(crate) right: Option<Node<'a>>,
    pub(crate) nargs: c_int,
}
/// # Safety
/// `op` is an `OpExpr`.
pub(crate) unsafe fn sift_qual_host_copy_opexpr<'a>(op: Node<'a>) -> Result<Option<OpCopy<'a>>, SiftError> {
    let (q, left, right, _, nargs) = unsafe { pg::sift_crt_pg_copy_opexpr(op.as_ptr())? };
    let node = |p: *mut PgNode| node_of(p.expose_provenance() as u64);
    Ok(node(q).map(|q| OpCopy { q, left: node(left), right: node(right), nargs: nargs as c_int }))
}
/// Puts the column of a comparison on its left.
///
/// # Safety
/// `q` is a copy of an `OpExpr`.
pub(crate) unsafe fn sift_qual_host_commute_opexpr<'a>(copy: &mut OpCopy<'a>) -> Result<bool, SiftError> {
    let Some((left, right)) = (unsafe { commute_opexpr_raw(&mut *copy.q.as_ptr().cast(), copy.left, copy.right)? })
    else {
        return Ok(false);
    };
    (copy.left, copy.right) = (left, right);
    Ok(true)
}
/// # Safety
/// `q` is an `OpExpr`.
pub(crate) unsafe fn sift_qual_host_opexpr_opno(q: Node<'_>) -> u32 {
    unsafe { pg::sift_crt_pg_opno(q.as_ptr()) as u32 }
}
pub(crate) fn sift_qual_host_op_strategy(opno: u32, opfamily: u32) -> c_int {
    // SAFETY: a lookup in the system cache by two object ids.
    unsafe { get_op_opfamily_strategy(opno, opfamily) }
}
/// # Safety
/// `q` is a copy of an `OpExpr` and `left` its left operand.
pub(crate) unsafe fn sift_qual_host_opexpr_strip_lhs(q: Node<'_>, left: Node<'_>) {
    unsafe { pg::sift_crt_pg_strip_lhs(q.as_ptr(), left.as_ptr()) };
}
/// The parts of `x op ANY (array)`.
pub(crate) struct SaopParts<'a> {
    pub(crate) l: Option<Node<'a>>,
    pub(crate) r: Option<Node<'a>>,
    pub(crate) opno: u32,
    pub(crate) use_or: bool,
}
/// # Safety
/// `sa` is a `ScalarArrayOpExpr`.
pub(crate) unsafe fn sift_qual_host_saop_inspect<'a>(sa: Node<'a>) -> SaopParts<'a> {
    let mut raw = [0u64; 4];
    unsafe { pg::sift_crt_pg_array_fields(sa.as_ptr(), raw.as_mut_ptr().cast()) };
    SaopParts { l: node_of(raw[0]), r: node_of(raw[1]), opno: raw[2] as u32, use_or: (raw[2] >> 32) != 0 }
}
pub(crate) fn sift_qual_host_elem_type(arr_type: u32) -> u32 {
    // SAFETY: a lookup in the system cache by an object id.
    unsafe { get_element_type(arr_type) }
}
/// The values, null flags and length that PostgreSQL makes of an array.
struct Deconstructed {
    values: *mut u64,
    nulls: *mut bool,
    len: c_int,
}
/// Takes apart the array `datum`, or with `array` the detoasted one behind it.
fn deconstruct(array: Option<&mut ArrayType>, datum: u64, elemtype: u32) -> Result<Deconstructed, SiftError> {
    let (mut values, mut nulls, mut n) = (ptr::null_mut(), ptr::null_mut(), 0 as c_int);
    let array = array.map_or(ptr::null_mut(), ptr::from_mut);
    // SAFETY: the array or the datum is one of `elemtype`, and the outputs are writable.
    sift_pg_base::pg::guard(|| unsafe {
        let arr = if !array.is_null() {
            array
        } else {
            sift_pg_sys::pg::pg_detoast_datum(ptr::with_exposed_provenance_mut(datum as usize)).cast()
        };
        let (mut len, mut bv, mut al) = (0i16, false, 0 as core::ffi::c_char);
        sift_pg_sys::pg::get_typlenbyvalalign(elemtype, &raw mut len, &raw mut bv, &raw mut al);
        sift_pg_sys::pg::deconstruct_array(
            arr,
            elemtype,
            c_int::from(len),
            bv,
            al,
            &raw mut values,
            &raw mut nulls,
            &raw mut n,
        );
    })?;
    Ok(Deconstructed { values: values.cast(), nulls, len: n })
}
/// The elements of the array `datum` that are not null.
pub(crate) unsafe fn sift_qual_host_deconstruct_datum_array(
    datum: usize,
    elemtype: u32,
) -> Result<Vec<usize>, SiftError> {
    // SAFETY: PostgreSQL gives `n` values and null flags.
    unsafe {
        let Deconstructed { values, nulls, len } = deconstruct(None, datum as u64, elemtype)?;
        let n = len.max(0) as usize;
        let values = sift_pg_base::guard::opt_slice(values, n);
        let nulls = sift_pg_base::guard::opt_slice(nulls, n);
        Ok(values.iter().zip(nulls).filter(|&(_, &null)| !null).map(|(&v, _)| v as usize).collect())
    }
}
/// # Safety
/// `sa` is a `ScalarArrayOpExpr` and `left` its left operand.
pub(crate) unsafe fn sift_qual_host_copy_saop_strip_lhs<'a>(
    sa: Node<'a>,
    left: Node<'a>,
) -> Result<Option<Node<'a>>, SiftError> {
    let qual = unsafe { pg::sift_crt_pg_qual_left(sa.as_ptr(), left.as_ptr())? };
    Ok(node_of(qual.expose_provenance() as u64))
}
/// Whether `IS [NOT] NULL` tests a whole row, and what it tests.
///
/// # Safety
/// `nt` is a `NullTest`.
pub(crate) unsafe fn sift_qual_host_nulltest_inspect<'a>(nt: Node<'a>) -> (bool, Option<Node<'a>>) {
    let mut arg: *mut u8 = ptr::null_mut();
    let isrow = unsafe { pg::sift_crt_pg_null_test(nt.as_ptr(), (&raw mut arg).cast()) != 0 };
    (isrow, node_of(arg.expose_provenance() as u64))
}
/// # Safety
/// `nt` is a `NullTest`.
pub(crate) unsafe fn sift_qual_host_copy_nulltest_strip<'a>(nt: Node<'a>) -> Result<Option<Node<'a>>, SiftError> {
    let qual = sift_pg_base::pg::guard(|| unsafe {
        let cp = sift_pg_sys::pg::copyObjectImpl(nt.as_ptr().cast()).cast::<sift_pg_sys::pg::NullTest>();
        (*cp).arg = sift_pg_base::pg::ast::strip_relabel((*cp).arg.cast()).cast();
        cp.cast::<PgNode>()
    })?;
    Ok(node_of(qual.expose_provenance() as u64))
}
#[derive(Copy, Clone)]
struct StoreOpsMemo {
    relid: u32,
    is_table: bool,
    inval: u64,
    cid: u32,
    qgen: u64,
    fmt: i32,
    ops: *const CStoreOps,
}
impl StoreOpsMemo {
    const EMPTY_SLOT: Self = Self { relid: 0, is_table: false, inval: 0, cid: 0, qgen: 0, fmt: 0, ops: ptr::null() };
}
struct StoreMemoRing {
    slots: [StoreOpsMemo; 8],
    next: usize,
}
sift_pg_base::pg_backend_local! {
    static STORE_MEMO: RefCell<StoreMemoRing> = const {
        RefCell::new(StoreMemoRing {
            slots: [StoreOpsMemo::EMPTY_SLOT; 8],
            next: 0,
        })
    };
}
struct CStoreMemoEnv {
    inval: u64,
    qgen: u64,
    cid: u32,
    fmt: i32,
    in_tx: bool,
    quar: bool,
}
fn read_store_memo_env() -> CStoreMemoEnv {
    // SAFETY: only this backend writes its counters and reads its quarantine state.
    unsafe {
        let quarantine = pg_global::result_out(QuarState::default(), |state| {
            *state = quarantine_state()?;
            Ok(())
        });
        let in_tx = IsTransactionState();
        CStoreMemoEnv {
            inval: SharedInvalidMessageCounter,
            qgen: quarantine.generation,
            cid: if in_tx { GetCurrentCommandId(false) } else { 0 },
            fmt: sift_format_version,
            in_tx,
            quar: quarantine.local,
        }
    }
}
pub extern "C" fn sift_store_ops_register(ops: Option<&CStoreOps>) {
    let Some(ops) = ops else { return };
    unsafe { pg_global::result(|| register(ops)) };
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_ops_for_oid(relid: u32, is_table: bool) -> *const CStoreOps {
    let env = read_store_memo_env();
    if env.in_tx && relid != 0 && !env.quar {
        let hit = STORE_MEMO.with(|c| {
            let s = c.borrow();
            s.slots.iter().find_map(|m| {
                (m.relid == relid
                    && m.is_table == is_table
                    && m.inval == env.inval
                    && m.cid == env.cid
                    && m.qgen == env.qgen
                    && m.fmt == env.fmt)
                    .then_some(m.ops)
            })
        });
        if let Some(ops) = hit {
            return ops;
        }
    }
    let ops = unsafe {
        pg_global::result_out(ptr::null(), |out| {
            *out = store_of(relid, is_table)?.map_or(ptr::null(), ptr::from_ref);
            Ok(())
        })
    };
    if env.in_tx && relid != 0 && !env.quar && !ops.is_null() {
        let env2 = read_store_memo_env();
        if env2.inval == env.inval && (is_table || (!env2.quar && env2.qgen == env.qgen)) {
            STORE_MEMO.with(|c| {
                let mut s = c.borrow_mut();
                let idx = s.next;
                if let Some(slot) = s.slots.get_mut(idx) {
                    *slot = StoreOpsMemo {
                        relid,
                        is_table,
                        inval: env.inval,
                        cid: env.cid,
                        qgen: env.qgen,
                        fmt: env.fmt,
                        ops,
                    };
                }
                s.next = (idx + 1) & 7;
            });
        }
    }
    ops
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_ops_require(relid: u32, is_table: bool) -> *const CStoreOps {
    unsafe {
        pg_global::result_out(ptr::null(), |out| {
            *out = require_store_of(relid, is_table)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_order_ops(relid: u32, is_table: bool) -> *const COrderOps {
    unsafe {
        let ops = sift_store_ops_for_oid(relid, is_table);
        if ops.is_null() { ptr::null() } else { (*ops).order }
    }
}
fn commute_opexpr_raw<'a>(
    op: &mut sift_pg_sys::pg::OpExpr,
    left: Option<Node<'a>>,
    right: Option<Node<'a>>,
) -> Result<Option<(Option<Node<'a>>, Option<Node<'a>>)>, SiftError> {
    use sift_pg_sys::pg::{self as sp, ListCell, NodeTag};
    Ok(sift_pg_base::pg::guard(|| unsafe {
        let (l, r) = (
            left.map_or(ptr::null_mut(), Node::as_ptr).cast::<sp::Node>(),
            right.map_or(ptr::null_mut(), Node::as_ptr).cast::<sp::Node>(),
        );
        if !r.is_null() && (*r).type_ == NodeTag::T_Var && !l.is_null() && (*l).type_ == NodeTag::T_Const {
            op.opno = sp::get_commutator(op.opno);
            if op.opno == 0 {
                return None;
            }
            op.opfuncid = sp::get_opcode(op.opno);
            op.args = sp::list_make2_impl(
                NodeTag::T_List,
                ListCell { ptr_value: r.cast() },
                ListCell { ptr_value: l.cast() },
            );
            return Some((right, node_of((*sp::list_nth_cell(op.args, 1)).ptr_value.expose_provenance() as u64)));
        }
        Some((left, right))
    })?)
}
pub unsafe extern "C" fn sift_store_commute_opexpr(q: *mut PgNode, lp: *mut *mut PgNode, rp: *mut *mut PgNode) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            let (l, r) = (node_of((*lp).expose_provenance() as u64), node_of((*rp).expose_provenance() as u64));
            if let Some((nl, nr)) = commute_opexpr_raw(&mut *q.cast(), l, r)? {
                (*lp, *rp, *out) =
                    (nl.map_or(ptr::null_mut(), Node::as_ptr), nr.map_or(ptr::null_mut(), Node::as_ptr), true);
            }
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_store_deconstruct_array(
    arr: *mut ArrayType,
    elemtype: u32,
    el: *mut *mut usize,
    nl: *mut *mut bool,
    n: *mut c_int,
) {
    unsafe {
        pg_global::result(|| {
            let parts = deconstruct(arr.as_mut(), 0, elemtype)?;
            *el = parts.values.cast();
            *nl = parts.nulls;
            *n = parts.len;
            Ok(())
        });
    }
}
/// # Safety
/// `clause` is an expression.
pub unsafe fn store_bool_qual(clause: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    use sift_pg_sys::pg::{self as sp, BoolExpr, NodeTag};
    Ok(sift_pg_base::pg::guard(|| unsafe {
        let n = clause.cast::<sp::Node>();
        let neg = !n.is_null()
            && (*n).type_ == NodeTag::T_BoolExpr
            && (*n.cast::<BoolExpr>()).boolop == sp::BoolExprType::NOT_EXPR;
        let inner = if neg { (*sp::list_nth_cell((*n.cast::<BoolExpr>()).args, 0)).ptr_value.cast() } else { n };
        let arg = sift_pg_base::pg::ast::strip_relabel(inner.cast()).cast::<sp::Node>();
        if !arg.is_null() && (*arg).type_ == NodeTag::T_Var && sp::exprType(arg) == sp::BOOLOID {
            let rhs = sp::makeBoolConst(!neg, false).cast();
            sp::make_opclause(sp::BooleanEqualOperator, sp::BOOLOID, false, arg.cast(), rhs, 0, 0).cast()
        } else {
            ptr::null_mut()
        }
    })?)
}
pub unsafe extern "C" fn sift_store_table_qual(t: *const SiftStoreSchema, clause: *mut PgNode) -> *mut PgNode {
    // SAFETY: C passes the schema of a store and an expression, or null.
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            let qual = sift_rs_store_table_qual(t.cast::<SiftColSchema>().as_ref(), PgRef::from_raw(clause))?;
            *out = qual.map_or(ptr::null_mut(), Node::as_ptr);
            Ok(())
        })
    }
}
