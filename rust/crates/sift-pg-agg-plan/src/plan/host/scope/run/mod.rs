pub use crate::hooks::sift_scope_legs_find;
use crate::ile::keys_src;
use crate::pg::NodeOpt;
use crate::plan::expr::coalesce::derive_vec_typed;
use crate::plan::expr::compile::pgexpr_derive_of;
use crate::plan::fields::{field, set_fields};
use crate::plan::host::client::{arr_rw, struct_size};
use crate::plan::host::invoke::caught;
use crate::plan::host::{inspect, invoke, pg};
use core::{mem, ptr};
use sift_abi::PgNode;
use sift_pg_agg_abi::core_expr_str::CSiftAggDerive;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_base::guard;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
pub(crate) use sift_pg_sys::pg::{HASHACTION, hash_search};
fn hash_enter<'pg, T, K>(tab: Option<PgRef<'pg, sys::HTAB>>, key: &K) -> Result<(PgRef<'pg, T>, bool), SiftError> {
    let mut found = false;
    let ptr =
        caught!(hash_search, tab.as_ptr().cast(), ptr::from_ref(key).cast(), HASHACTION::HASH_ENTER, &raw mut found)?
            .cast::<T>();
    Ok((invoke::planner_live!(ptr)?, found))
}
#[cfg(feature = "host-pg")]
pub mod params_and_results;
use crate::plan::host::fields::*;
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
use crate::hooks::store_table_col_exact;
use crate::plan::abi::rewrite::{CAggPlan, CSiftAggResolver};
use crate::plan::cte::fields::CteRead;
use crate::plan::ir::emit::CScanMemo;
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
pub(crate) fn cstr_to_text<'pg>(p: Option<&CStr>) -> Result<NodeOpt<'pg>, SiftError> {
    let Some(s) = p else {
        return Ok(None);
    };
    let len = s.to_bytes().len() as i32;
    caught!(cstring_to_text_with_len, s.as_ptr(), len).map(|raw| invoke::opt_ref!(raw))
}
fn copy_cte_name(owner: NodeOpt<'_>, name: &CStr) -> CteName {
    let mut k = CteName { owner: owner.as_ptr().cast(), name: [0; 64] };
    let bytes = name.to_bytes();
    let n = bytes.len().min(k.name.len() - 1);
    k.name[..n].copy_from_slice(&bytes[..n]);
    k
}
pub(crate) fn leaf_holds(
    node: Option<PgRef<'_, crate::plan::abi::rewrite::CAggPlan>>,
    other: u64,
    third: u64,
) -> Result<u64, SiftError> {
    let plan = crate::plan::host::invoke::need(
        crate::plan::host::invoke::live!(node.as_ptr().cast::<CAggPlan>()),
        "missing CAggPlan",
    )?;
    let ops = plan.ops;
    Ok(if !ops.is_null() {
        let holds = invoke::need(
            invoke::live!(ops.cast::<CSiftStoreOps>()).and_then(|o| o.leaf_holds),
            "plan ops have no leaf holds",
        )?;
        u64::from(invoke::caught!(holds, plan.relid, plan.is_table, other as i32, third as i32)?)
    } else {
        0
    })
}

pub(crate) fn path_declared(plan: &CAggPlan, other: u64, third: PgRef<'_, PgNode>) -> Result<u64, SiftError> {
    let ops = plan.ops;
    let declared = invoke::need(
        invoke::live!(ops.cast::<CSiftStoreOps>()).and_then(|o| invoke::live!(o.jsonb)).and_then(|j| j.path_declared),
        "store has no path declared",
    )?;
    Ok(u64::from(invoke::caught!(declared, plan.relid, plan.is_table, other as i32, third.as_ptr().cast())?))
}

pub(crate) fn load_schema(plan: &mut CAggPlan, other: u64, third: u64) -> Result<u64, SiftError> {
    let ops = plan.ops;
    Ok(if !ops.is_null() {
        let schema =
            invoke::need(invoke::live!(ops.cast::<CSiftStoreOps>()).and_then(|o| o.schema), "store has no schema")?;
        u64::from(invoke::caught!(schema, other as u32, third != 0, ptr::from_mut(&mut plan.sch).cast())?)
    } else {
        0
    })
}

pub(crate) fn attr_numbers<'pg>(node: NodeOpt<'_>) -> Result<Option<PgRef<'pg, i16>>, SiftError> {
    Ok(crate::plan::fields::attr_map_attnums(node))
}

pub(crate) fn missing_column<'pg>(rid: u32, attno: i16) -> Result<Option<PgRef<'pg, core::ffi::c_char>>, SiftError> {
    let an = crate::plan::host::invoke::caught!(get_attname, rid, attno, false)?;
    let s = invoke::raw!(sift_pg_base::guard::cstr_or_empty(an));
    let msg = format!("the index does not hold the column \"{s}\"\0");
    pg::duplicate(msg.as_ptr().cast()).map(|p| invoke::opt_ref!(p))
}
pub(crate) fn rel_scannable_memo(memo: NodeOpt<'_>, relid: u32) -> Result<bool, SiftError> {
    // SAFETY: `memo` holds the live `rels` hash table and `hash_enter` yields a live slot.
    unsafe {
        let rels = PgRef::from_raw((*memo.as_ptr().cast::<CScanMemo>()).rels.cast());
        let (entry, found) = hash_enter::<RelRead, _>(rels, &relid)?;
        if found {
            return Ok((*entry.as_ptr()).scannable);
        }
        let scannable = keys_src::rel_scannable_impl(relid)?;
        (*entry.as_ptr()).scannable = scannable;
        Ok(scannable)
    }
}
pub(crate) fn register_cte_name(
    memo: NodeOpt<'_>,
    owner: NodeOpt<'_>,
    name: &CStr,
    cte: PgRef<'_, sys::CommonTableExpr>,
) -> Result<(), SiftError> {
    let entry = named_cte(memo, &copy_cte_name(owner, name), true)?
        .ok_or_else(|| SiftError::invariant("missing new CTE name"))?;
    invoke::raw!((*entry.as_ptr()).cte = cte.as_ptr().cast());
    Ok(())
}
pub(crate) struct CteRef {
    pub cte: *mut PgNode,
    pub recursive: bool,
    pub read: *mut PgNode,
}
pub(crate) fn lookup_cte_name(memo: NodeOpt<'_>, owner: NodeOpt<'_>, name: &CStr) -> Result<Option<CteRef>, SiftError> {
    let Some(state) = invoke::live!(memo.as_ptr().cast::<CScanMemo>()) else { return Ok(None) };
    if state.names.is_null() {
        return Ok(None);
    }
    let key = copy_cte_name(owner, name);
    // SAFETY: a found entry is a live entry of the name table.
    let Some(entry) = named_cte(memo, &key, false)? else { return Ok(None) };
    let cte = invoke::raw!((*entry.as_ptr()).cte);
    let recursive = field!(&cte.cast_mut().cast(), CommonTableExpr, cterecursive);
    let mut read = ptr::null_mut();
    if !recursive {
        let ctes = state.ctes;
        let ck = CteKey { owner: key.owner, cte };
        read = (caught!(hash_search, ctes.cast(), (&raw const ck).cast(), HASHACTION::HASH_FIND, ptr::null_mut())?)
            .cast::<PgNode>();
    }
    Ok(Some(CteRef { cte: cte.cast_mut().cast(), recursive, read }))
}
fn named_cte<'pg>(memo: NodeOpt<'pg>, name: &CteName, insert: bool) -> Result<Option<PgRef<'pg, NamedCte>>, SiftError> {
    let action = if insert { HASHACTION::HASH_ENTER } else { HASHACTION::HASH_FIND };
    let names = invoke::raw!((*memo.as_ptr().cast::<CScanMemo>()).names);
    caught!(hash_search, names.cast(), ptr::from_ref(name).cast(), action, ptr::null_mut()).map(|p| invoke::opt_ref!(p))
}
pub(crate) fn add_cte_copies(body_read: NodeOpt<'_>, target: NodeOpt<'_>, copies: i64) -> Result<(), SiftError> {
    // SAFETY: `body_read` is a live `CteRead` and `hash_enter` yields a live `CteCopies` slot.
    unsafe {
        let body = &mut *body_read.as_ptr().cast::<CteRead>();
        let target = target.as_ptr();
        let mut index = body.body_copy_index.cast::<PgNode>();
        if index.is_null() {
            index = (caught!(
                sift_cte_scan_memo_table,
                c"sift CTE body copies".as_ptr().cast_mut(),
                mem::size_of::<*mut PgNode>(),
                mem::size_of::<CteCopies>(),
            )?)
            .cast::<PgNode>();
            body.body_copy_index = index.cast();
        }
        let (entry, found) = hash_enter::<CteCopies, _>(PgRef::from_raw(index.cast()), &target)?;
        if !found {
            (*entry.as_ptr()).copies = 0;
            body.body_copies = pg::append(body.body_copies, entry.as_ptr().cast())?;
        }
        (*entry.as_ptr()).copies = ((*entry.as_ptr()).copies + copies as c_int).min(9);
        Ok(())
    }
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
    let ap =
        crate::plan::host::invoke::need(crate::plan::host::invoke::live!(p.cast::<CAggPlan>()), "missing CAggPlan")?;
    let xs = ap.xseed;
    let er = ap.elem_rel.cast::<PgNode>();
    let rt_p = ap.root;
    let column: Option<crate::plan::abi::rewrite::ResolveColumn> = if pg_expr && er.is_null() {
        pg::cte_datum_resolver()?
    } else {
        Some(crate::plan::cte::exports::sift_agg_resolve_column)
    };
    let un = ap.seed().is_some_and(|x| x.unnest);
    let rs = CSiftAggResolver {
        column,
        ctx: p.cast(),
        arith_ok: !pg_expr && un,
        elem_relid: if pg_expr { ap.inputs().element.map_or(0, |r| r.relid()) } else { 0 },
    };
    let mut rtype: u32 = 0;
    let ok = if !pg_expr {
        let derived = sift_agg_derive_of(&rs, crate::pg::tagged(expr), flag, Some(&mut *out))?;
        rtype = derived.unwrap_or(0);
        derived.is_some() && (xs.is_null() || un || derive_vec_typed(out))
    } else {
        // SAFETY: `spec.pgexpr` is live on `CAggPlan` and `rs` outlives the derivation.
        unsafe {
            let pgx = &raw mut (*p.cast::<CAggPlan>()).spec.pgexpr;
            let (items, source) = (&mut *pgx.cast::<*mut PgNode>(), PgRef::from_raw((&raw const rs).cast()));
            let mut list = PgRef::from_raw(*items);
            let derived = pgexpr_derive_of(
                PgRef::from_raw(rt_p.cast()),
                source,
                ap.inputs().base.map_or(0, |r| r.relid()),
                expr,
                flag,
                out,
                Some(&mut rtype),
                &mut list,
            )?;
            *items = list.as_ptr();
            derived
        }
    };
    Ok(ok.then_some(rtype))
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
            // SAFETY: `a.context` holds the unaligned input tuple and `a.object` is a live Relation.
            unsafe {
                let in_u = |i: usize| -> u64 { core::ptr::read_unaligned(a.context.cast::<u64>().add(i)) };
                let relation_attr = inspect::relation_attr(sift_pg_base::pg::planner::live(a.object)?, in_u(2) as i64);
                let ti = pg::type_layout(relation_attr.ty as u32)?;
                let (attlen, byval, align) = (ti.len, ti.byval != 0, ti.align as u8);
                let n = in_u(1) as usize;
                let mut elem = 0usize;
                if byval {
                    elem = n * att_align_nom(attlen as usize, align);
                } else {
                    let names = guard::opt_slice(*a.context.cast::<*const *mut PgNode>(), n);
                    for &d in names {
                        let add = if attlen > 0 {
                            attlen as usize
                        } else if attlen == -1 {
                            sift_pg_sys::pg::VARSIZE_ANY(d.cast())
                        } else {
                            sift_pg_base::cstr::cstr_bytes(d.cast::<core::ffi::c_char>()).len() + 1
                        };
                        elem = att_align_nom(elem + add, align);
                    }
                }
                a.action = elem as u64;
                Ok(true)
            }
        }
        6 if a.kind == 0 => {
            let mut ar = a.object;
            if a.flags != 0 {
                ar = pg::ast_copy(ar.cast())?.cast();
                set_fields!(ar.cast(), Aggref, aggfilter = core::ptr::null_mut());
            }
            let mut k: u32 = 0;
            let agg = invoke::opt_ref!(ar);
            a.action = u64::from(crate::plan::pb::rules::agg_kind_rs(agg, &mut k)?);
            a.lookup = u64::from(k);
            Ok(true)
        }
        _ => Ok(false),
    }
}
