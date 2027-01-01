use crate::abi::pg_types::CStripVarOut;
use crate::crt::cstr_or_empty;
use crate::crt::host::pg_syms::{
    GetCurrentCommandId, IsTransactionState, get_element_type, get_op_opfamily_strategy, sift_catalog,
    sift_format_version,
};
use crate::crt::host::{ERRCODE_OBJECT_NOT_IN_PREREQ, pg, pg_err};
use crate::csys::store::{COrderOps, CStoreOps, OwnsRelFn, register, require_store_of, store_of};
use crate::csys::store_qual::{CTableColInfo, sift_rs_store_table_qual};
use core::cell::RefCell;
use core::ffi::c_int;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::handles::SiftStoreSchema;
use sift_host::SiftError;
use sift_pg_agg_plan_cold::plan::quarantine::pg_entry::quarantine_state;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_core::sys::runtime::quarantine::QuarState;
use sift_pg_sys::pg::{ArrayType, SharedInvalidMessageCounter};
pub(crate) fn sift_store_host_catalog_am(is_table: bool) -> u32 {
    // SAFETY: the catalog of our access methods is null or set up.
    let cat = unsafe { sift_catalog().as_ref() };
    cat.map_or(0, |c| if is_table { c.tbl_am } else { c.col_am })
}
pub(crate) unsafe fn sift_store_host_raise_no_owner(relid: u32) -> SiftError {
    let lbl = unsafe { cstr_or_empty(crate::crt::host::pg_syms::get_rel_name(relid)) };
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
pub(crate) unsafe fn sift_qual_host_col_info(
    schema: *const sift_abi::handles::SiftColSchema,
    attno: i16,
) -> CTableColInfo {
    // SAFETY: the schema is one of a store, and a column it gives is read at once.
    unsafe {
        let col = pg::sift_crt_pg_schema_column(schema.cast(), attno).cast::<sift_abi::ffi::CSiftColDef>();
        col.as_ref().map_or_else(CTableColInfo::default, |d| CTableColInfo {
            holds: true,
            flags: d.flags,
            lanes: d.lanes,
            store: d.store,
            col_type: d.col_type,
            scale: c_int::from(d.scale),
            opfamily: pg::sift_crt_pg_opfamily(schema.cast(), attno) as u32,
            is_varlena_timetz_other: matches!(d.col_type, 0 | 19 | 22),
        })
    }
}
pub(crate) unsafe fn sift_qual_host_node_expr_type(node: *const PgNode) -> Result<u32, SiftError> {
    unsafe { pg::sift_crt_pg_expr_type(node.cast_mut()) }
}
/// A constant of an expression, when the node is one.
pub(crate) struct ExprConst {
    pub(crate) datum: usize,
    pub(crate) typid: u32,
    pub(crate) is_const: bool,
    pub(crate) is_null: bool,
}
pub(crate) unsafe fn sift_qual_host_const_info(node: *const PgNode) -> ExprConst {
    let mut raw = [0u64; 4];
    // SAFETY: the node is an expression, and the record is writable.
    unsafe { pg::sift_crt_pg_const_fields(node, raw.as_mut_ptr().cast()) };
    ExprConst { is_const: raw[0] != 0, is_null: raw[1] != 0, typid: raw[2] as u32, datum: raw[3] as usize }
}
pub(crate) unsafe fn sift_qual_host_numeric_exact(scale: c_int, datum: usize, eq: bool) -> Result<bool, SiftError> {
    unsafe { pg::sift_crt_pg_key_fits(datum as u64, u64::from(eq), i64::from(scale)).map(|v| v != 0) }
}
pub(crate) unsafe fn sift_qual_host_strip_var(node: *mut PgNode) -> CStripVarOut {
    let mut raw = [0u64; 4];
    // SAFETY: the node is an expression, and the record is writable.
    unsafe { pg::sift_crt_pg_var_fields(node, raw.as_mut_ptr().cast()) };
    CStripVarOut { is_var: raw[0] != 0, levelsup: raw[1] as u32, attno: raw[2] as u16 as i16 }
}
#[inline]
pub(crate) unsafe fn sift_qual_host_clause_kind(clause: *const PgNode) -> u32 {
    unsafe { pg::sift_crt_pg_clause_kind(clause) as u32 }
}
pub(crate) unsafe fn sift_qual_host_bool_qual(clause: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    unsafe { pg::sift_crt_pg_qual_copy(clause) }
}
pub(crate) unsafe fn sift_qual_host_copy_opexpr(
    op: *mut PgNode,
) -> Result<(*mut PgNode, *mut PgNode, *mut PgNode, u32, c_int), SiftError> {
    let (p0, p1, p2, u0, i0) = unsafe { pg::sift_crt_pg_copy_opexpr(op)? };
    Ok((p0, p1, p2, u0 as u32, i0 as c_int))
}
pub(crate) unsafe fn sift_qual_host_commute_opexpr(
    q: *mut PgNode,
    lp: *mut *mut PgNode,
    rp: *mut *mut PgNode,
) -> Result<bool, SiftError> {
    unsafe { pg::sift_crt_pg_qual_array(q, lp.cast(), rp.cast()).map(|v| v != 0) }
}
#[inline]
pub(crate) unsafe fn sift_qual_host_opexpr_opno(q: *const PgNode) -> u32 {
    unsafe { pg::sift_crt_pg_opno(q) as u32 }
}
pub(crate) fn sift_qual_host_op_strategy(opno: u32, opfamily: u32) -> c_int {
    // SAFETY: a lookup in the system cache by two object ids.
    unsafe { get_op_opfamily_strategy(opno, opfamily) }
}
#[inline]
pub(crate) unsafe fn sift_qual_host_opexpr_strip_lhs(q: *mut PgNode, l: *mut PgNode) {
    unsafe { pg::sift_crt_pg_strip_lhs(q, l) };
}
/// The parts of `x op ANY (array)`.
pub(crate) struct SaopParts {
    pub(crate) l: *mut PgNode,
    pub(crate) r: *mut PgNode,
    pub(crate) opno: u32,
    pub(crate) use_or: bool,
}
pub(crate) unsafe fn sift_qual_host_saop_inspect(sa: *mut PgNode) -> SaopParts {
    let mut raw = [0u64; 4];
    // SAFETY: the node is a scalar array operation, and the record is writable.
    unsafe { pg::sift_crt_pg_array_fields(sa, raw.as_mut_ptr().cast()) };
    SaopParts {
        l: ptr::with_exposed_provenance_mut(raw[0] as usize),
        r: ptr::with_exposed_provenance_mut(raw[1] as usize),
        opno: raw[2] as u32,
        use_or: (raw[2] >> 32) != 0,
    }
}
pub(crate) fn sift_qual_host_elem_type(arr_type: u32) -> u32 {
    // SAFETY: a lookup in the system cache by an object id.
    unsafe { get_element_type(arr_type) }
}
unsafe fn deconstruct_array(
    arr: *mut u8,
    datum: u64,
    elemtype: u32,
    detoasted: bool,
) -> Result<(*mut u64, *mut bool, c_int), SiftError> {
    let (mut values, mut nulls, mut n) = (ptr::null_mut(), ptr::null_mut(), 0i64);
    // SAFETY: the array or the datum is one of `elemtype`, and the outputs are writable.
    unsafe {
        pg::sift_crt_pg_deconstruct_array(
            arr.cast(),
            datum,
            u64::from(elemtype),
            i64::from(detoasted),
            &mut values,
            &mut nulls,
            &mut n,
        )?;
    }
    Ok((values, nulls, n as c_int))
}
/// The elements of the array `datum` that are not null.
pub(crate) unsafe fn sift_qual_host_deconstruct_datum_array(
    datum: usize,
    elemtype: u32,
) -> Result<Vec<usize>, SiftError> {
    // SAFETY: PostgreSQL gives `n` values and null flags.
    unsafe {
        let (values, nulls, n) = deconstruct_array(ptr::null_mut(), datum as u64, elemtype, false)?;
        let n = n.max(0) as usize;
        let values = sift_pg_base::guard::opt_slice(values, n);
        let nulls = sift_pg_base::guard::opt_slice(nulls, n);
        Ok(values.iter().zip(nulls).filter(|&(_, &null)| !null).map(|(&v, _)| v as usize).collect())
    }
}
pub(crate) unsafe fn sift_qual_host_copy_saop_strip_lhs(
    sa: *mut PgNode,
    l: *mut PgNode,
) -> Result<*mut PgNode, SiftError> {
    unsafe { pg::sift_crt_pg_qual_left(sa, l) }
}
/// Whether `IS [NOT] NULL` tests a whole row, and what it tests.
pub(crate) unsafe fn sift_qual_host_nulltest_inspect(nt: *mut PgNode) -> (bool, *mut PgNode) {
    let mut arg: *mut u8 = ptr::null_mut();
    // SAFETY: the node is a null test, and the output is writable.
    let isrow = unsafe { pg::sift_crt_pg_null_test(nt, (&raw mut arg).cast()) != 0 };
    (isrow, arg.cast())
}
pub(crate) unsafe fn sift_qual_host_copy_nulltest_strip(nt: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    unsafe { pg::sift_crt_pg_qual_right(nt) }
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
pub unsafe extern "C" fn sift_store_ops_register(ops: *const CStoreOps) {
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
    let ops = unsafe { sift_store_ops_for_oid(relid, is_table) };
    if ops.is_null() { ptr::null() } else { unsafe { (*ops).order } }
}
pub unsafe extern "C" fn sift_store_commute_opexpr(q: *mut PgNode, lp: *mut *mut PgNode, rp: *mut *mut PgNode) -> bool {
    unsafe {
        pg_global::result_out(false, |out| {
            *out = pg::sift_crt_pg_qual_array(q, lp.cast(), rp.cast())? != 0;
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
            let (values, nulls, count) = deconstruct_array(arr.cast(), 0, elemtype, true)?;
            *el = values.cast();
            *nl = nulls;
            *n = count;
            Ok(())
        });
    }
}
/// # Safety
/// `clause` is an expression.
pub unsafe fn store_bool_qual(clause: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    unsafe { pg::sift_crt_pg_qual_copy(clause) }
}
pub unsafe extern "C" fn sift_store_table_qual(t: *const SiftStoreSchema, clause: *mut PgNode) -> *mut PgNode {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_rs_store_table_qual(t.cast(), clause)?;
            Ok(())
        })
    }
}
