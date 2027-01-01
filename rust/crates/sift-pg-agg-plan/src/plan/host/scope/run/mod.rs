pub use crate::hooks::sift_scope_legs_find;
use crate::ile::keys_src;
use crate::pg::{NodeOpt, planner_node};
use crate::plan::expr::coalesce::derive_vec_typed;
use crate::plan::expr::compile::pgexpr_derive_of;
use crate::plan::fields::{field, set_fields};
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_ptr, fd_set_ptr, field_pointer, read, struct_size};
use crate::plan::host::{inspect, invoke, pg};
use core::{mem, ptr};
use sift_abi::PgNode;
use sift_pg_agg_abi::core_expr_str::CSiftAggDerive;
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::pg::pg_try_call;
pub(crate) use sift_pg_sys::pg::{HASHACTION, hash_search};
fn hash_enter<T>(tab: *mut PgNode, key: *const PgNode) -> Result<(*mut T, bool), SiftError> {
    let mut found = false;
    let ptr = unsafe {
        pg_try_call(|| hash_search(tab.cast(), key.cast(), HASHACTION::HASH_ENTER, &raw mut found).cast::<T>())
    }?;
    Ok((ptr, found))
}
#[cfg(feature = "host-pg")]
pub mod params_and_results;
use crate::plan::host::fields::*;
use crate::plan::host::scope::u2p;
use core::ffi::{CStr, c_int, c_void};
use sift_host::SiftError;
#[repr(C)]
#[derive(Debug)]
pub struct RelRead {
    oid: u32,
    scannable: bool,
}
#[repr(C)]
#[derive(Debug)]
pub struct CteKey {
    pub(crate) owner: *const c_void,
    pub(crate) cte: *const c_void,
}
#[repr(C)]
#[derive(Debug)]
pub struct CteName {
    owner: *const c_void,
    name: [u8; 64],
}
#[repr(C)]
#[derive(Debug)]
pub struct NamedCte {
    key: CteName,
    cte: *const c_void,
}
#[repr(C)]
#[derive(Debug)]
pub struct CteCopies {
    pub(crate) read: *mut PgNode,
    pub(crate) copies: c_int,
}
use crate::plan::abi::rewrite::CSiftAggResolver;
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggLeaves {
    schema: *const c_void,
    first: *const c_void,
    nleaves: *const c_void,
    json: *const c_void,
}
use crate::hooks::{sift_col_numeric_key_fits, sift_col_rel, sift_store_ops_require, store_table_col_exact};
use crate::plan::qual::exports::sift_agg_rel_leaves;
use crate::plan::qual::granule_bounds::sift_agg_param_value;
use crate::plan::rewrites::offset_sums::sift_agg_derive_of;
use sift_pg_agg_abi::externs::{cstring_to_text_with_len, get_attname, get_func_namespace};
unsafe extern "C" {
    pub fn sift_cte_scan_memo_table(name: *const core::ffi::c_char, ksz: usize, esz: usize) -> *mut c_void;
}
#[inline]
pub fn att_align_nom(len: usize, align: u8) -> usize {
    let a = match align {
        b'd' => 8,
        b'i' => 4,
        b's' => 2,
        _ => 1,
    };
    (len + a - 1) & !(a - 1)
}
#[inline]
pub fn varlena_len(ptr: *const u8) -> usize {
    unsafe {
        let b0 = *ptr;
        if (b0 & 1) != 0 {
            if b0 == 1 {
                let tag = *ptr.add(1);
                let sz = match tag {
                    18 => 16,
                    1 => 8,
                    _ => 16,
                };
                2 + sz
            } else {
                (b0 >> 1) as usize
            }
        } else {
            (u32::from_ne_bytes([*ptr, *ptr.add(1), *ptr.add(2), *ptr.add(3)]) >> 2) as usize
        }
    }
}
pub fn cstr_to_text(p: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    if p.is_none() {
        return Ok(core::ptr::null_mut());
    }
    let len = unsafe { CStr::from_ptr(p.as_ptr().cast()) }.to_bytes().len() as u64;
    unsafe { pg_try_call(|| (cstring_to_text_with_len(p.as_ptr().cast(), (len) as i32)).cast::<PgNode>()) }
}
pub fn copy_cte_name(owner: *const PgNode, s: *const PgNode) -> CteName {
    let mut k = CteName { owner: owner.cast(), name: [0; 64] };
    if !s.is_null() {
        let bytes = unsafe { CStr::from_ptr(s.cast()) }.to_bytes();
        let n = bytes.len().min(63);
        k.name[..n].copy_from_slice(&bytes[..n]);
    }
    k
}
pub(crate) fn leaf_holds(node: *mut PgNode, other: u64, third: u64) -> Result<u64, SiftError> {
    let ops = fd_ptr(node, FD_AGGPLAN_OPS);
    let rid = fd_get(node, FD_AGGPLAN_RELID);
    let it = fd_get(node, FD_AGGPLAN_IS_TABLE);
    Ok(if !ops.is_null() {
        let holds = invoke::need(
            invoke::live!(ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()).and_then(|o| o.leaf_holds),
            "plan ops have no leaf holds",
        )?;
        u64::from(invoke::caught!(holds, rid as u32, it != 0, other as i32, third as i32)?)
    } else {
        0
    })
}

pub(crate) fn path_declared(node: *mut PgNode, other: u64, third: *mut PgNode) -> Result<u64, SiftError> {
    let ops = fd_ptr(node, FD_AGGPLAN_OPS);
    let declared = invoke::need(
        invoke::live!(ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>())
            .and_then(|o| invoke::live!(o.jsonb))
            .and_then(|j| j.path_declared),
        "store has no path declared",
    )?;
    let rid = fd_get(node, FD_AGGPLAN_RELID) as u32;
    let table = fd_get(node, FD_AGGPLAN_IS_TABLE) != 0;
    Ok(u64::from(invoke::caught!(declared, rid, table, other as i32, third.cast())?))
}

pub(crate) fn load_schema(node: *mut PgNode, other: u64, third: u64) -> Result<u64, SiftError> {
    let ops = fd_ptr(node, FD_AGGPLAN_OPS);
    Ok(if !ops.is_null() {
        let schema = invoke::need(
            invoke::live!(ops.cast::<sift_pg_agg_exec::abi::win_topn::CSiftStoreOps>()).and_then(|o| o.schema),
            "store has no schema",
        )?;
        u64::from(invoke::caught!(schema, other as u32, third != 0, fd_addr(node, FD_AGGPLAN_SCH).cast())?)
    } else {
        0
    })
}

pub(crate) fn attr_numbers(node: NodeOpt<'_>) -> Result<*mut PgNode, SiftError> {
    Ok(fd_ptr(node.as_ptr(), FD_ATTRMAP_ATTNUMS))
}

pub(crate) fn missing_column(rid: u32, attno: i16) -> Result<*mut PgNode, SiftError> {
    let an = unsafe { pg_try_call(|| get_attname(rid, attno, false)) }?;
    let s = unsafe { sift_pg_base::guard::cstr_or_empty(an) };
    let msg = format!("the index does not hold the column \"{s}\"\0");
    pg::duplicate(msg.as_ptr().cast())
}
pub(crate) fn rel_scannable_memo(memo: NodeOpt<'_>, relid: u32) -> Result<bool, SiftError> {
    let rels = fd_ptr(memo.as_ptr(), FD_SCANMEMO_RELS);
    let (entry, found) = hash_enter::<RelRead>(rels, (&raw const relid).cast())?;
    if found {
        // SAFETY: a found entry of the memo was filled when it was entered.
        return Ok(unsafe { (*entry).scannable });
    }
    let scannable = keys_src::rel_scannable_impl(relid)?;
    // SAFETY: `entry` is the writable slot entered for `relid`.
    unsafe { (*entry).scannable = scannable };
    Ok(scannable)
}
pub(crate) fn register_cte_name(
    memo: NodeOpt<'_>,
    owner: NodeOpt<'_>,
    name: *const PgNode,
    cte: *const c_void,
) -> Result<(), SiftError> {
    let entry = named_cte(memo, &copy_cte_name(owner.as_ptr(), name), true)?;
    // SAFETY: entering returns a writable entry of the name table.
    unsafe { (*entry).cte = cte };
    Ok(())
}
pub(crate) struct CteRef {
    pub cte: *mut PgNode,
    pub recursive: bool,
    pub read: *mut PgNode,
}
pub(crate) fn lookup_cte_name(
    memo: NodeOpt<'_>,
    owner: NodeOpt<'_>,
    name: *const PgNode,
) -> Result<Option<CteRef>, SiftError> {
    if fd_ptr(memo.as_ptr(), FD_SCANMEMO_NAMES).is_null() {
        return Ok(None);
    }
    let key = copy_cte_name(owner.as_ptr(), name);
    // SAFETY: a found entry is a live entry of the name table.
    let Some(entry) = (unsafe { named_cte(memo, &key, false)?.as_ref() }) else { return Ok(None) };
    let cte = entry.cte;
    let recursive = field!(&cte.cast_mut().cast(), CommonTableExpr, cterecursive);
    let mut read = ptr::null_mut();
    if !recursive {
        let ctes = fd_ptr(memo.as_ptr(), FD_SCANMEMO_CTES);
        let ck = CteKey { owner: key.owner, cte };
        read = unsafe {
            pg_try_call(|| {
                (hash_search(ctes.cast(), (&raw const ck).cast(), HASHACTION::HASH_FIND, ptr::null_mut()))
                    .cast::<PgNode>()
            })
        }?;
    }
    Ok(Some(CteRef { cte: cte.cast_mut().cast(), recursive, read }))
}
fn named_cte(memo: NodeOpt<'_>, name: &CteName, insert: bool) -> Result<*mut NamedCte, SiftError> {
    let names = fd_ptr(memo.as_ptr(), FD_SCANMEMO_NAMES);
    let action = if insert { HASHACTION::HASH_ENTER } else { HASHACTION::HASH_FIND };
    let entry = unsafe {
        pg_try_call(|| {
            hash_search(names.cast(), ptr::from_ref(name).cast(), action, ptr::null_mut()).cast::<NamedCte>()
        })
    }?;
    Ok(entry)
}
pub(crate) fn add_cte_copies(body_read: NodeOpt<'_>, target: *mut PgNode, copies: i64) -> Result<(), SiftError> {
    let body = body_read.as_ptr();
    let mut index = fd_ptr(body, FD_CTEREAD_BODY_COPY_INDEX);
    if index.is_null() {
        index = unsafe {
            pg_try_call(|| {
                (sift_cte_scan_memo_table(
                    c"sift CTE body copies".as_ptr().cast_mut(),
                    mem::size_of::<*mut PgNode>(),
                    mem::size_of::<CteCopies>(),
                ))
                .cast::<PgNode>()
            })
        }?;
        fd_set_ptr(body, FD_CTEREAD_BODY_COPY_INDEX, index);
    }
    let (entry, found) = hash_enter::<CteCopies>(index, (&raw const target).cast())?;
    if !found {
        // SAFETY: `entry` is the writable slot entered for `target`.
        unsafe { (*entry).copies = 0 };
        let list = pg::append(field_pointer(body, FD_CTEREAD_BODY_COPIES), entry.cast())?;
        fd_set_ptr(body, FD_CTEREAD_BODY_COPIES, list);
    }
    // SAFETY: `entry` is a live entry of the copy index.
    unsafe { (*entry).copies = ((*entry).copies + copies as c_int).min(9) };
    Ok(())
}
/// The value type of `expr` derived as a column of `plan`, or `None` when it has none.
pub(crate) fn derive_column(
    plan: NodeOpt<'_>,
    expr: NodeOpt<'_>,
    out: &mut CSiftAggDerive,
    pg_expr: bool,
    flag: bool,
) -> Result<Option<u32>, SiftError> {
    let p = plan.as_ptr();
    let xs = fd_ptr(p, FD_AGGPLAN_XSEED);
    let er = fd_ptr(p, FD_AGGPLAN_ELEM_REL);
    let rt_p = fd_ptr(p, FD_AGGPLAN_ROOT);
    let rl = fd_ptr(p, FD_AGGPLAN_REL);
    let column = if pg_expr && er.is_null() {
        pg::cte_datum_resolver()?
    } else {
        crate::plan::cte::exports::sift_agg_resolve_column as *mut PgNode
    };
    let un = !xs.is_null() && fd_get(xs, FD_SIFTAGGEXT_UNNEST) != 0;
    let rs = CSiftAggResolver {
        column: column.cast(),
        ctx: p.cast(),
        arith_ok: !pg_expr && un,
        elem_relid: if pg_expr && !er.is_null() { read::relopt_relid(planner_node(&er)) as u32 } else { 0 },
    };
    let mut rtype: u32 = 0;
    let ok = if !pg_expr {
        // SAFETY: `expr` is a live expression of the plan.
        let expr = unsafe { PgRef::from_raw(expr.as_ptr().cast()) };
        let derived = sift_agg_derive_of(&rs, expr, flag, Some(&mut *out))?;
        rtype = derived.unwrap_or(0);
        derived.is_some() && (xs.is_null() || un || derive_vec_typed(out))
    } else {
        let sp = fd_addr(p, FD_AGGPLAN_SPEC);
        let pgx = fd_addr(sp, FD_SIFTAGGSPEC_PGEXPR);
        // SAFETY: `pgx` is the live `spec.pgexpr` slot and `rs` outlives the derivation.
        let (items, source) = unsafe { (&mut *pgx.cast::<*mut PgNode>(), PgRef::from_raw((&raw const rs).cast())) };
        pgexpr_derive_of(
            rt_p.cast(),
            source,
            read::relopt_relid(planner_node(&rl)) as u32,
            expr.as_ptr().cast(),
            flag,
            out,
            Some(&mut rtype),
            items,
        )?
    };
    Ok(ok.then_some(rtype))
}
pub(crate) fn set_plan_leaves(
    plan: *mut PgNode,
    schema: *const PgNode,
    first: *const PgNode,
    nleaves: *const PgNode,
    json: *const PgNode,
) {
    let leaves =
        SiftAggLeaves { schema: schema.cast(), first: first.cast(), nleaves: nleaves.cast(), json: json.cast() };
    let slot = fd_addr(plan, FD_AGGPLAN_LEAVES).cast::<SiftAggLeaves>();
    // SAFETY: the leaves field of a live plan is writable and has the layout of `SiftAggLeaves`.
    unsafe { sift_pg_base::guard::copy_opt(&leaves, slot, 1) };
}
pub fn is_polymorphic(ty: u32) -> bool {
    matches!(ty, 2276 | 2277 | 2283 | 2776 | 3500 | 3831 | 5077 | 5078 | 5079 | 5080 | 4537 | 4538)
}
pub(crate) fn native_kind(node: u64) -> bool {
    matches!(node, 6 | 7 | 10 | 11)
}
pub fn scope_catalog(a: &mut crate::plan::host::operations::ApScopeCatalog) -> Result<bool, SiftError> {
    match a.action {
        3 if a.kind == 1 => {
            let in_u = |i: usize| -> u64 { unsafe { core::ptr::read_unaligned(a.context.cast::<u64>().add(i)) } };
            let relation_attr = inspect::relation_attr(a.object.cast_const().cast(), in_u(2) as i64);
            let ti = pg::type_layout(relation_attr.ty as u32)?;
            let (attlen, byval, align) = (ti.len, ti.byval != 0, ti.align as u8);
            let n = in_u(1) as usize;
            let mut elem = 0usize;
            if byval {
                elem = n * att_align_nom(attlen as usize, align);
            } else {
                let names = unsafe { guard::opt_slice(*a.context.cast::<*const *mut PgNode>(), n) };
                for &d in names {
                    let add = if attlen > 0 {
                        attlen as usize
                    } else if attlen == -1 {
                        varlena_len(d.cast())
                    } else {
                        unsafe { sift_pg_base::cstr::cstr_bytes(d.cast::<core::ffi::c_char>()) }.len() + 1
                    };
                    elem = att_align_nom(elem + add, align);
                }
            }
            a.action = elem as u64;
            Ok(true)
        }
        6 if a.kind == 0 => {
            let mut ar = a.object;
            if a.flags != 0 {
                ar = pg::ast_copy(ar.cast())?.cast();
                set_fields!(ar.cast(), Aggref, aggfilter = core::ptr::null_mut());
            }
            let mut k: u32 = 0;
            // SAFETY: the caller passes an Aggref.
            let agg = unsafe { PgRef::from_raw(ar.cast()) };
            a.action = u64::from(crate::plan::pb::rules::agg_kind_rs(agg, &mut k)?);
            a.lookup = u64::from(k);
            Ok(true)
        }
        _ => Ok(false),
    }
}
