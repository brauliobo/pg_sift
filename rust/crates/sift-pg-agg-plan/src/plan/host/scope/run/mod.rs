pub use crate::hooks::sift_scope_legs_find;
use crate::ile::keys_src;
use crate::plan::cte::cols_api;
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, operations, pg};
use core::mem;
use sift_pg_base::guard;
use sift_pg_base::pg::pg_try_call;
fn hash_enter<T>(
    tab: *mut sift_abi::PgNode,
    key: *const sift_abi::PgNode,
) -> Result<(*mut T, bool), SiftError> {
    let mut found = false;
    let ptr = unsafe {
        pg_try_call(|| {
            hash_search(tab.cast(), key.cast_mut().cast(), 1, &raw mut found).cast::<T>()
        })
    }?;
    Ok((ptr, found))
}
#[cfg(feature = "host-pg")]
pub mod params_and_results;
use crate::plan::host::client::{arr_rw, fd_addr, fd_batch, fd_get, fd_set, read, struct_size};
use crate::plan::host::fields::*;
use crate::plan::host::scope::{p2u, u2p};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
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
    owner: *const c_void,
    cte: *const c_void,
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
    read: *mut c_void,
    copies: c_int,
}
#[repr(C)]
#[derive(Debug)]
pub struct SpecsMemoSlot {
    cx: *mut c_void,
    used: u64,
    index: u32,
    text: *mut c_void,
    specs: *mut c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeLeg {
    rel: u32,
    member: i16,
    key: i16,
    btree: u32,
    pred: *mut c_void,
    via_rel: u32,
    via_join: i16,
    via_member: i16,
    via_btree: u32,
    via_pred: *mut c_void,
}
#[repr(C)]
#[derive(Debug)]
pub struct LegsMemoSlot {
    cx: *mut c_void,
    used: u64,
    index: u32,
    scope: c_int,
    gen_id: u64,
    n: c_int,
    legs: [SiftScopeLeg; 2],
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggResolver {
    column: *mut c_void,
    ctx: *mut c_void,
    arith_ok: bool,
    elem_relid: u32,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggLeaves {
    schema: *const c_void,
    first: *const c_void,
    nleaves: *const c_void,
    json: *const c_void,
}
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggPgItemHdr {
    expr: *mut c_void,
    restype: u32,
    nin: c_int,
}
use crate::hooks::{
    cache_prog_sift_cache_adopt_in as sift_cache_adopt_in,
    cache_prog_sift_cache_commit as sift_cache_commit,
    cache_prog_sift_cache_room as sift_cache_room,
    cachebudget_evict_sift_cache_limit_bytes as sift_cache_limit_bytes,
    cachebudget_evict_sift_cache_tick as sift_cache_tick,
    cachebudget_ops_sift_cache_delete_context as sift_cache_delete_context, sift_api_check_desc,
    sift_cache_adopt, sift_cache_create_context_in, sift_col_numeric_key_fits, sift_col_rel,
    sift_store_ops_require, sift_store_table_col_exact,
};
use crate::ile::host_spec::{sift_agg_spec_of_source, sift_agg_spec_renames};
use crate::pg::externs::get_opclass_family;
use crate::plan::expr::coalesce::sift_agg_derive_vec_typed;
use crate::plan::expr::lower::sift_agg_vec_type;
use crate::plan::ir::extract_grain::sift_agg_compile_fact_source;
use crate::plan::order::osa::sift_agg_osa_shippable;
use crate::plan::pb::exports::{sift_agg_agg_kind, sift_agg_group_exprs_of};
use crate::plan::qual::exports::sift_agg_rel_leaves;
use crate::plan::qual::granule_bounds::sift_agg_param_value;
use crate::plan::rewrites::offset_sums::sift_agg_derive_of;
use crate::plan::rewrites::partition::sift_agg_table_attnos;
use crate::plan::s1::exports::{sift_agg_pgexpr_derive_of, sift_agg_pgexpr_item};
use crate::plan::unnest::exists::plan::{
    sift_agg_unnest_exists_compile, sift_agg_unnest_exists_seed,
};
use crate::plan::unnest::plan::sift_agg_unnest_match_type;
use sift_pg_agg_abi::externs::{
    GetDefaultOpClass, InitMaterializedSRF, MemoryContextMemAllocated, cstring_to_text_with_len,
    func_parallel, get_attname, get_func_name, get_func_namespace, sift_rs_own,
    tuplestore_putvalues,
};
unsafe extern "C" {
    pub fn hash_search(
        htab: *mut c_void,
        key: *const c_void,
        action: c_int,
        found: *mut bool,
    ) -> *mut c_void;
    pub fn sift_cte_scan_memo_table(
        name: *const core::ffi::c_char,
        ksz: usize,
        esz: usize,
    ) -> *mut c_void;
    pub fn func_volatile(oid: u32) -> core::ffi::c_char;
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
pub fn cstr_to_text(p: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if p.is_null() {
        return Ok(core::ptr::null_mut());
    }
    let len = unsafe { CStr::from_ptr(p.cast()) }.to_bytes().len() as u64;
    unsafe {
        pg_try_call(|| {
            (cstring_to_text_with_len(p.cast(), (len) as i32)).cast::<sift_abi::PgNode>()
        })
    }
}
pub fn memo_publish(
    sl: *mut sift_abi::PgNode,
    cx: *mut sift_abi::PgNode,
) -> Result<bool, SiftError> {
    let settings = snapshot::planner_settings();
    let top_tx = settings.transaction_context;
    let lim = unsafe { pg_try_call(|| (sift_cache_limit_bytes()) as u64) }?;
    let alloc = if lim != 0 {
        unsafe { pg_try_call(|| (MemoryContextMemAllocated(cx.cast(), true)) as u64) }?
    } else {
        0
    };
    if lim == 0 || unsafe { pg_try_call(|| u64::from(sift_cache_room(alloc as usize))) }? == 0 {
        unsafe {
            pg_try_call(|| {
                sift_cache_adopt_in(cx.cast(), top_tx.cast());
            })
        }?;
        let prev = fd_ptr(sl, FD_SIFTSCOPEMEMOSLOT_CX);
        if !prev.is_null() {
            unsafe {
                pg_try_call(|| {
                    sift_cache_delete_context(prev.cast());
                })
            }?;
        }
        fd_set_ptr(
            sl,
            FD_SIFTSCOPEMEMOSLOT_CX,
            core::ptr::null_mut::<sift_abi::PgNode>(),
        );
        return Ok(false);
    }
    crate::plan::host::invoke::void_ptr(sift_cache_adopt as *mut sift_abi::PgNode, cx)?;
    let prev = fd_ptr(sl, FD_SIFTSCOPEMEMOSLOT_CX);
    if !prev.is_null() {
        unsafe {
            pg_try_call(|| {
                sift_cache_delete_context(prev.cast());
            })
        }?;
    }
    let tick = unsafe { pg_try_call(|| (sift_cache_tick()) as u64) }?;
    fd_set_ptr(sl, FD_SIFTSCOPEMEMOSLOT_CX, cx);
    fd_set(sl, FD_SIFTSCOPEMEMOSLOT_USED, tick);
    if unsafe { pg_try_call(|| u64::from(sift_cache_commit())) }? == 0 {
        unsafe {
            pg_try_call(|| {
                sift_cache_adopt_in(cx.cast(), top_tx.cast());
            })
        }?;
        fd_set_ptr(
            sl,
            FD_SIFTSCOPEMEMOSLOT_CX,
            core::ptr::null_mut::<sift_abi::PgNode>(),
        );
        return Ok(false);
    }
    Ok(true)
}
pub fn copy_cte_name(owner: *const sift_abi::PgNode, s: *const sift_abi::PgNode) -> CteName {
    let mut k = CteName {
        owner: owner.cast(),
        name: [0; 64],
    };
    if !s.is_null() {
        let bytes = unsafe { CStr::from_ptr(s.cast()) }.to_bytes();
        let n = bytes.len().min(63);
        k.name[..n].copy_from_slice(&bytes[..n]);
    }
    k
}
pub fn unnest_plan(a: &mut crate::plan::host::operations::ApUnnestPlan) -> Result<bool, SiftError> {
    if a.action != 0 {
        return Ok(false);
    }
    {
        let p = a.root;
        let fds: [u16; 28] = [
            FD_AGGPLAN_ROOT,
            FD_AGGPLAN_REL,
            FD_AGGPLAN_PG_INPUT,
            FD_AGGPLAN_OUT,
            FD_AGGPLAN_INDEX,
            FD_AGGPLAN_WHY_AT,
            FD_AGGPLAN_XSEED,
            FD_AGGPLAN_DIM_RELS,
            FD_AGGPLAN_ELEM_REL,
            FD_AGGPLAN_SERIES_REL,
            FD_AGGPLAN_SUB_QUAL,
            FD_AGGPLAN_KEY_QUALS,
            FD_AGGPLAN_TESTS,
            FD_AGGPLAN_TEST_DIMS,
            FD_AGGPLAN_ELEM_MAP,
            FD_AGGPLAN_LEAVES,
            FD_AGGPLAN_SPEC,
            FD_AGGPLAN_RELID,
            FD_AGGPLAN_WHY,
            FD_AGGPLAN_SCH_NATTS,
            FD_AGGPLAN_ELEM_ORD_ATTNO,
            FD_AGGPLAN_ELEM_STREAM,
            FD_AGGPLAN_PAIR_DOC,
            FD_AGGPLAN_IS_TABLE,
            FD_AGGPLAN_BATCH_OK,
            FD_AGGPLAN_CHECK_PATH_AVG,
            FD_AGGPLAN_HEAP_ROWS,
            FD_AGGPLAN_IN_FILTER_CASE,
        ];
        let dst = a.relation.cast::<*mut sift_abi::PgNode>();
        for (i, &id) in fds.iter().enumerate() {
            unsafe { *dst.add(i) = fd_addr(p.cast(), id) };
        }
        let ops = field_pointer(p, FD_AGGPLAN_OPS);
        let features = inspect::features(ops.cast_const().cast());
        let jf = features.json;
        let jb = if !ops.is_null() {
            fd_ptr(ops.cast_const().cast(), FD_SIFTSTOREOPS_JSONB)
        } else {
            core::ptr::null_mut::<sift_abi::PgNode>().cast()
        };
        let zn = if !ops.is_null() {
            fd_get(ops.cast_const().cast(), FD_SIFTSTOREOPS_ZONE)
        } else {
            0
        };
        a.action = u64::from(!ops.is_null())
            | (u64::from(!jb.is_null()) << 1)
            | (((jf >> 10) & 1) << 2)
            | (((jf >> 5) & 1) << 3)
            | ((jf & 1) << 4)
            | (((jf >> 3) & 1) << 5)
            | (((jf >> 11) & 1) << 6)
            | (((jf >> 12) & 1) << 7)
            | (u64::from(zn != 0 && ((jf >> 13) & 1) != 0) << 8);
        Ok(true)
    }
}

pub(crate) fn leaf_holds(
    node: *mut sift_abi::PgNode,
    other: u64,
    third: u64,
) -> Result<u64, SiftError> {
    let ops = fd_ptr(node, FD_AGGPLAN_OPS);
    let rid = fd_get(node, FD_AGGPLAN_RELID);
    let it = fd_get(node, FD_AGGPLAN_IS_TABLE);
    Ok(if !ops.is_null() {
        invoke::bool_u32_bool_int_int(
            field_pointer(ops, FD_SIFTSTOREOPS_LEAF_HOLDS),
            rid,
            it,
            other,
            third,
        )?
    } else {
        0
    })
}

pub(crate) fn path_declared(
    node: *mut sift_abi::PgNode,
    other: u64,
    third: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let ops = fd_ptr(node, FD_AGGPLAN_OPS);
    let rid = fd_get(node, FD_AGGPLAN_RELID);
    let it = fd_get(node, FD_AGGPLAN_IS_TABLE);
    let jb = field_pointer(ops, FD_SIFTSTOREOPS_JSONB);
    Ok(invoke::bool_u32_bool_int_ptr(
        field_pointer(jb, FD_SIFTJSONBOPS_PATH_DECLARED),
        rid,
        it,
        other,
        third,
    )?)
}

pub(crate) fn load_schema(
    node: *mut sift_abi::PgNode,
    other: u64,
    third: u64,
) -> Result<u64, SiftError> {
    let ops = fd_ptr(node, FD_AGGPLAN_OPS);
    Ok(if !ops.is_null() {
        invoke::bool_u32_bool_ptr(
            field_pointer(ops, FD_SIFTSTOREOPS_SCHEMA),
            other,
            u64::from(third != 0),
            fd_addr(node, FD_AGGPLAN_SCH),
        )?
    } else {
        0
    })
}

pub(crate) fn attr_numbers(
    node: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(node, FD_ATTRMAP_ATTNUMS))
}

pub(crate) fn missing_column(
    node: *mut sift_abi::PgNode,
    other: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    let rt = fd_ptr(node, FD_AGGPLAN_ROOT);
    let rl = fd_ptr(node, FD_AGGPLAN_REL);
    let ra = pg::planner_rte(rt.cast(), read::relopt_relid(rl))?;
    let rid = fd_get(ra.cast_const().cast(), FD_RANGETBLENTRY_RELID);
    let an = unsafe {
        pg_try_call(|| {
            (get_attname((rid) as u32, (other) as i16, false)).cast::<sift_abi::PgNode>()
        })
    }?;
    let s = unsafe { CStr::from_ptr(an.cast()) }.to_str().unwrap_or("");
    let msg = format!("the index does not hold the column \"{s}\"\0");
    pg::duplicate(msg.as_ptr().cast_mut().cast())
}
pub fn cte_host(a: &mut crate::plan::host::operations::ApCteHost) -> Result<bool, SiftError> {
    match a.action {
        5 => {
            let rid = a.mode as u32;
            let rels = fd_ptr(a.plan.cast_const().cast(), FD_SCANMEMO_RELS);
            let (rd, ex) = hash_enter::<RelRead>(rels, (&raw const rid).cast())?;
            if ex {
                a.action = u64::from(unsafe { (*rd).scannable });
            } else {
                let sc = keys_src::rel_scannable_impl(rid)?;
                unsafe { (*rd).scannable = sc };
                a.action = u64::from(sc);
            }
            Ok(true)
        }
        6 if a.mode == 1 || a.mode == 3 => {
            let base = a.plan;
            let ctes = fd_ptr(base.cast_const().cast(), FD_SCANMEMO_CTES);
            let names = fd_ptr(base.cast_const().cast(), FD_SCANMEMO_NAMES);
            let insert = a.mode == 1;
            if !insert && names.is_null() {
                return Ok(true);
            }
            let nm = copy_cte_name(a.input.cast_const().cast(), a.context.cast_const().cast());
            let en = unsafe {
                pg_try_call(|| {
                    (hash_search(
                        names.cast(),
                        (&raw const nm).cast_mut().cast(),
                        (u64::from(insert)) as i32,
                        core::ptr::null_mut(),
                    ))
                    .cast::<sift_abi::PgNode>()
                })
            }?
            .cast::<NamedCte>();
            if insert {
                unsafe { (*en).cte = a.target.cast_const().cast() };
            } else if let Some(entry) = unsafe { en.as_ref() } {
                let cte = entry.cte;
                let rec = fd_get(cte.cast(), FD_COMMONTABLEEXPR_CTERECURSIVE);
                let rd = if rec == 0 {
                    let ck = CteKey {
                        owner: nm.owner,
                        cte,
                    };
                    unsafe {
                        pg_try_call(|| {
                            (hash_search(
                                ctes.cast(),
                                (&raw const ck).cast_mut().cast(),
                                (0) as i32,
                                core::ptr::null_mut(),
                            ))
                            .cast::<sift_abi::PgNode>()
                        })
                    }?
                } else {
                    ptr::null_mut()
                };
                a.plan = cte.cast_mut().cast();
                a.action = rec;
                a.input = rd.cast();
            } else {
                a.plan = ptr::null_mut();
                a.input = ptr::null_mut();
            }
            Ok(true)
        }
        7 => {
            let (bd, tg) = (a.plan, a.input);
            let mut bci = fd_ptr(bd.cast_const().cast(), FD_CTEREAD_BODY_COPY_INDEX);
            if bci.is_null() {
                bci = unsafe {
                    pg_try_call(|| {
                        (sift_cte_scan_memo_table(
                            c"sift CTE body copies".as_ptr().cast_mut().cast(),
                            (mem::size_of::<*mut sift_abi::PgNode>() as u64) as usize,
                            (mem::size_of::<CteCopies>() as u64) as usize,
                        ))
                        .cast::<sift_abi::PgNode>()
                    })
                }?;
                fd_set_ptr(bd.cast(), FD_CTEREAD_BODY_COPY_INDEX, bci);
            }
            let (en, ex) = hash_enter::<CteCopies>(bci, (&raw const tg).cast())?;
            if !ex {
                unsafe { (*en).copies = 0 };
                let bc = pg::append(
                    field_pointer(bd.cast_const().cast(), FD_CTEREAD_BODY_COPIES),
                    en.cast(),
                )?;
                fd_set_ptr(bd.cast(), FD_CTEREAD_BODY_COPIES, bc);
            }
            unsafe { (*en).copies = ((*en).copies + a.kind as c_int).min(9) };
            Ok(true)
        }
        15 => {
            let p = a.plan;
            let xs = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_XSEED);
            let er = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_ELEM_REL);
            let rt_p = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_ROOT);
            let rl = fd_ptr(p.cast_const().cast(), FD_AGGPLAN_REL);
            let col_fn = if a.mode != 0 && er.is_null() {
                let mut ra = crate::plan::host::operations::ApCteHost {
                    action: 15,
                    ..Default::default()
                };
                operations::pg_cte_host(&mut ra)?;
                ra.plan
            } else {
                u2p(invoke::column_resolver()?).cast()
            };
            let un = !xs.is_null() && fd_get(xs, FD_SIFTAGGEXT_UNNEST) != 0;
            let rs = SiftAggResolver {
                column: col_fn.cast(),
                ctx: p.cast(),
                arith_ok: a.mode == 0 && un,
                elem_relid: if a.mode != 0 && !er.is_null() {
                    read::relopt_relid(er) as u32
                } else {
                    0
                },
            };
            let mut rtype: u32 = 0;
            let ok = if a.mode == 0 {
                crate::plan::host::invoke::bool_ptr_ptr_bool_ptr_ptr(
                    sift_agg_derive_of as *mut sift_abi::PgNode,
                    (&raw const rs).cast_mut().cast(),
                    a.context.cast(),
                    u64::from(a.flags != 0),
                    a.input.cast(),
                    (&raw mut rtype).cast(),
                )? != 0
                    && (xs.is_null()
                        || un
                        || crate::plan::host::invoke::bool_ptr(
                            sift_agg_derive_vec_typed as *mut sift_abi::PgNode,
                            a.input.cast(),
                        )? != 0)
            } else {
                let sp = fd_addr(p.cast(), FD_AGGPLAN_SPEC);
                let pgx = fd_addr(sp, FD_SIFTAGGSPEC_PGEXPR);
                crate::plan::host::invoke::bool_ptr_ptr_u32_ptr_bool_ptr_ptr_ptr(
                    sift_agg_pgexpr_derive_of as *mut sift_abi::PgNode,
                    rt_p,
                    (&raw const rs).cast_mut().cast(),
                    read::relopt_relid(rl),
                    a.context.cast(),
                    u64::from(a.flags != 0),
                    a.input.cast(),
                    (&raw mut rtype).cast(),
                    pgx,
                )? != 0
            };
            a.action = u64::from(ok);
            a.mode = u64::from(rtype);
            Ok(true)
        }
        18 if a.mode == 1 => {
            let lv = SiftAggLeaves {
                schema: a.input.cast_const().cast(),
                first: a.context.cast_const().cast(),
                nleaves: a.target.cast_const().cast(),
                json: a.expression.cast_const().cast(),
            };
            unsafe {
                ptr::copy_nonoverlapping(
                    &lv,
                    fd_addr(a.plan.cast(), FD_AGGPLAN_LEAVES).cast::<SiftAggLeaves>(),
                    1,
                )
            };
            Ok(true)
        }
        18 if a.mode == 2 => {
            let settings = snapshot::planner_constants();
            let sz = (settings.store_sizes & 0xFFFF) as usize;
            let dst = unsafe { a.input.cast::<u8>().add(a.kind as usize * sz) };
            let src = unsafe { a.context.cast::<u8>().add(a.attribute as usize * sz) };
            unsafe { ptr::copy_nonoverlapping(src, dst, sz) };
            let _ = (dst, src);
            Ok(false)
        }
        _ => Ok(false),
    }
}
pub fn is_polymorphic(ty: u32) -> bool {
    matches!(
        ty,
        2276 | 2277 | 2283 | 2776 | 3500 | 3831 | 5077 | 5078 | 5079 | 5080 | 4537 | 4538
    )
}
pub(crate) fn native_kind(node: u64) -> Result<u64, SiftError> {
    Ok(u64::from(matches!(node, 6 | 7 | 10 | 11)))
}
pub fn scope_catalog(
    a: &mut crate::plan::host::operations::ApScopeCatalog,
) -> Result<bool, SiftError> {
    match a.action {
        3 if a.kind == 1 => {
            let in_u = |i: usize| -> u64 {
                unsafe { core::ptr::read_unaligned(a.context.cast::<u64>().add(i)) }
            };
            let relation_attr =
                inspect::relation_attr(a.object.cast_const().cast(), in_u(2) as i64);
            let ti = pg::type_layout(relation_attr.ty as u32)?;
            let (attlen, byval, align) = (ti.len, ti.byval != 0, ti.align as u8);
            let n = in_u(1) as usize;
            let mut elem = 0usize;
            if byval {
                elem = n * att_align_nom(attlen as usize, align);
            } else {
                let m = unsafe { *a.context.cast::<*const *mut sift_abi::PgNode>() };
                for &d in unsafe { guard::opt_slice(m, n) } {
                    let add = if attlen > 0 {
                        attlen as usize
                    } else if attlen == -1 {
                        varlena_len(d.cast())
                    } else {
                        unsafe { CStr::from_ptr(d.cast::<core::ffi::c_char>()) }
                            .to_bytes()
                            .len()
                            + 1
                    };
                    elem = att_align_nom(elem + add, align);
                }
            }
            a.action = elem as u64;
            Ok(true)
        }
        5 => {
            let p = a.object;
            let in_u = |i: usize| -> *mut sift_abi::PgNode {
                unsafe { *a.context.cast::<*mut sift_abi::PgNode>().add(i) }
            };
            let rt = fd_ptr(p.cast_const().cast(), FD_SCOPEPLAN_ROOT);
            let fact = fd_ptr(p.cast_const().cast(), FD_SCOPEPLAN_FACT);
            let lf = fd_ptr(p.cast_const().cast(), FD_SCOPEPLAN_LEAF);
            let ix = fd_ptr(p.cast_const().cast(), FD_SCOPEPLAN_INDEX);
            let irel = fd_ptr(p.cast_const().cast(), FD_SCOPEPLAN_IREL);
            let rid = fd_get(p.cast_const().cast(), FD_SCOPEPLAN_SPEC_RELID);
            let it = fd_get(p.cast_const().cast(), FD_SCOPEPLAN_SPEC_IS_TABLE);
            let bk = fd_get(p.cast_const().cast(), FD_SCOPEPLAN_SPEC_BY_KEY);
            let ta = if it != 0 && !lf.is_null() {
                crate::plan::host::invoke::ptr_ptr_ptr_ptr(
                    sift_agg_table_attnos as *mut sift_abi::PgNode,
                    rt,
                    lf,
                    fact,
                )?
            } else {
                core::ptr::null_mut::<sift_abi::PgNode>().cast()
            };
            let f = pg::alloc_zero(struct_size(SZ_AGGPLAN))?;
            let init_fact = || {
                fd_set_ptr(f, FD_AGGPLAN_ROOT, rt);
                fd_set_ptr(f, FD_AGGPLAN_REL, fact);
                fd_set_ptr(f, FD_AGGPLAN_OUT, in_u(1));
                fd_set(f, FD_AGGPLAN_RELID, rid);
                fd_set_ptr(f, FD_AGGPLAN_INDEX, ix);
                fd_set_ptr(f, FD_AGGPLAN_TAB_ATT, ta);
            };
            init_fact();
            let mut ok = unsafe {
                pg_try_call(|| {
                    u64::from(sift_agg_compile_fact_source(
                        f.cast(),
                        (in_u(0)).cast(),
                        irel.cast(),
                    ))
                })
            }? != 0;
            if !ok && bk == 0 {
                let mc = fd_get(p.cast_const().cast(), FD_SCOPEPLAN_SPEC_MEMBER_COL) as i64;
                let relation_attr = inspect::relation_attr(irel, mc);
                if crate::plan::host::invoke::bool_u32(
                    sift_agg_unnest_match_type as *mut sift_abi::PgNode,
                    relation_attr.ty,
                )? != 0
                {
                    unsafe {
                        sift_pg_base::guard::opt_slice_mut(
                            f.cast::<u8>(),
                            struct_size(SZ_AGGPLAN) as usize,
                        )
                        .fill(0)
                    };
                    init_fact();
                    let bound = if !ix.is_null() {
                        cols_api::plan_index_rs(f, irel)?;
                        true
                    } else {
                        cols_api::plan_table_rs(f, rid as u32)?
                    };
                    let ops = fd_ptr(f, FD_AGGPLAN_OPS);
                    let jb = fd_ptr(ops, FD_SIFTSTOREOPS_JSONB);
                    let ur = fd_get(jb, FD_SIFTJSONBOPS_UNNEST_RUN);
                    if bound
                        && ur != 0
                        && unsafe {
                            pg_try_call(|| {
                                u64::from(sift_agg_unnest_exists_seed(f.cast(), (in_u(0)).cast()))
                            })
                        }? != 0
                    {
                        let ext = fd_ptr(fd_addr(f, FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_EXT);
                        let ti = fd_get(ext, FD_SIFTAGGEXT_TEST_INITS);
                        if ti == 0 {
                            let ge = unsafe {
                                pg_try_call(|| {
                                    (sift_agg_group_exprs_of(rt.cast())).cast::<sift_abi::PgNode>()
                                })
                            }?;
                            ok = unsafe {
                                pg_try_call(|| {
                                    u64::from(sift_agg_unnest_exists_compile(
                                        f.cast(),
                                        (in_u(0)).cast(),
                                        ge.cast(),
                                    ))
                                })
                            }? != 0;
                        }
                    }
                }
            }
            let fsp = fd_addr(f, FD_AGGPLAN_SPEC);
            if !ok
                || (!ta.is_null()
                    && unsafe { sift_agg_spec_renames((fsp).cast_const().cast()) }
                        .map(u64::from)?
                        == 0)
            {
                a.action = 0;
                return Ok(true);
            }
            let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
            fd_set_ptr(
                p.cast(),
                FD_SCOPEPLAN_FACT_TLIST,
                fd_ptr(f, FD_AGGPLAN_SCAN_TLIST),
            );
            unsafe {
                ptr::copy_nonoverlapping(
                    fsp.cast::<u8>(),
                    fd_addr(p.cast(), FD_SCOPEPLAN_SCAN_TOP).cast::<u8>(),
                    ssz,
                );
                ptr::copy_nonoverlapping(
                    fsp.cast::<u8>(),
                    fd_addr(p.cast(), FD_SCOPEPLAN_SCAN_SPEC).cast::<u8>(),
                    ssz,
                );
            }
            if !ta.is_null() {
                let mut it_flag = true;
                let ma = fd_get(fact, FD_RELOPTINFO_MAX_ATTR);
                fd_set(fsp, FD_SIFTAGGSPEC_NPARTS, 1);
                fd_set_ptr(
                    fsp,
                    FD_SIFTAGGSPEC_PART_IS_TABLE,
                    (&raw mut it_flag).cast::<c_void>(),
                );
                fd_set(fsp, FD_SIFTAGGSPEC_PART_NCOLS, ma);
                fd_set_ptr(fsp, FD_SIFTAGGSPEC_PART_ATTNO, ta);
                let src_sp = unsafe {
                    pg_try_call(|| {
                        (sift_agg_spec_of_source(fsp.cast(), (0) as i32)).cast::<sift_abi::PgNode>()
                    })
                }?;
                unsafe {
                    ptr::copy_nonoverlapping(
                        src_sp.cast::<u8>(),
                        fd_addr(p.cast(), FD_SCOPEPLAN_SCAN_SPEC).cast::<u8>(),
                        ssz,
                    )
                };
                fd_set(
                    fd_addr(p.cast(), FD_SCOPEPLAN_SCAN_SPEC),
                    FD_SIFTAGGSPEC_NPARTS,
                    0,
                );
            }
            a.action = 1;
            Ok(true)
        }
        6 if a.kind == 0 => {
            let mut ar = a.object;
            if a.flags != 0 {
                ar = pg::ast_copy(ar.cast())?.cast();
                fd_set(ar.cast(), FD_AGGREF_AGGFILTER, 0);
            }
            let mut k: u32 = 0;
            a.action = unsafe {
                pg_try_call(|| u64::from(sift_agg_agg_kind(ar.cast(), (&raw mut k).cast())))
            }?;
            a.lookup = u64::from(k);
            Ok(true)
        }
        _ => Ok(false),
    }
}
