//! Extended Rust handlers for slimmed `agg_plan_pg_d.c` ops (`301, 303, 304, 305, 306`).
#![cfg(feature = "host-pg")]

mod tail;
mod tail2;
use core::ffi::{CStr, c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::agg_plan_ffi::ap_fds::*;
use crate::agg_plan_ffi::ap_host::{
    SiftApArgs, ap_op, ap_op_raw, ap_q, arr_rw, ast_op, bms_op, fd_addr, fd_batch, fd_get, fd_set,
    fd_set_batch, list_op, list_q, make_node_op, mem_op, node_tags, struct_size, tfn,
};

#[repr(C)]
pub(super) struct RelRead {
    oid: u32,
    scannable: bool,
}

#[repr(C)]
pub(super) struct CteKey {
    owner: *const c_void,
    cte: *const c_void,
}

#[repr(C)]
pub(super) struct CteName {
    owner: *const c_void,
    name: [u8; 64],
}

#[repr(C)]
pub(super) struct NamedCte {
    key: CteName,
    cte: *const c_void,
}

#[repr(C)]
pub(super) struct CteCopies {
    read: *mut c_void,
    copies: c_int,
}

#[repr(C)]
pub(super) struct SpecsMemoSlot {
    cx: *mut c_void,
    used: u64,
    index: u32,
    text: *mut c_void,
    specs: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct SiftScopeLeg {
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
pub(super) struct LegsMemoSlot {
    cx: *mut c_void,
    used: u64,
    index: u32,
    scope: c_int,
    gen_id: u64,
    n: c_int,
    legs: [SiftScopeLeg; 2],
}

#[repr(C)]
pub(super) struct SiftAggResolver {
    column: *mut c_void,
    ctx: *mut c_void,
    arith_ok: bool,
    elem_relid: u32,
}

#[repr(C)]
pub(super) struct SiftAggLeaves {
    schema: *const c_void,
    first: *const c_void,
    nleaves: *const c_void,
    json: *const c_void,
}

#[repr(C)]
pub(super) struct SiftAggPgItemHdr {
    expr: *mut c_void,
    restype: u32,
    nin: c_int,
}

use crate::agg_core::plan::pb::exports::sift_agg_agg_kind;
use crate::agg_core::plan::pb::exports::sift_agg_group_exprs_of;
use crate::agg_core::plan::plan_extract_grain::sift_agg_compile_fact_source;
use crate::agg_core::plan::qual_exports::sift_agg_rel_leaves;
use crate::agg_plan_pl_rest_ffi::part::sift_agg_table_attnos;
use crate::agg_plan_pl_rest_ffi::rewrite::sift_agg_derive_of;
use crate::flip7_core_root::col_types::sift_col_numeric_key_fits;
use crate::ile::host_spec::sift_agg_spec_of_source;
use crate::ile::host_spec::sift_agg_spec_renames;
use crate::ile::keys_src::sift_agg_rel_scannable;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_index;
use crate::planner_ir_ffi::pl_cte_exports::sift_agg_plan_table;
use crate::r3_apv_ffi::core_a::bounds::sift_agg_param_value;
use crate::r3_apv_ffi::core_a::osa::sift_agg_osa_shippable;
use crate::r3_apv_ffi::expr_coal_cache::sift_agg_derive_vec_typed;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_derive_of;
use crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_item;
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_vec_type;
use crate::sys::crt::cachebudget_evict::sift_cache_limit_bytes;
use crate::sys::crt::cachebudget_evict::sift_cache_tick;
use crate::sys::crt::cachebudget_ops::sift_cache_delete_context;
use crate::sys::crt::host::cache_prog::sift_cache_adopt;
use crate::sys::crt::host::cache_prog::sift_cache_adopt_in;
use crate::sys::crt::host::cache_prog::sift_cache_commit;
use crate::sys::crt::host::cache_prog::sift_cache_create_context_in;
use crate::sys::crt::host::cache_prog::sift_cache_room;
use crate::sys::crt::host::sql_host::sift_api_check_desc;
use crate::sys::crt::host::store_host::sift_store_ops_require;
use crate::sys::csys::store_qual::sift_store_table_col_exact;
use crate::unnest_pg::exists_plan::sift_agg_unnest_exists_compile;
use crate::unnest_pg::exists_plan::sift_agg_unnest_exists_seed;
use crate::unnest_pg::plan::sift_agg_unnest_match_type;

use crate::agg_plan_ffi::ap_pg_externs::CreateExecutorState;
use crate::agg_plan_ffi::ap_pg_externs::ExecPrepareExpr;
use crate::agg_plan_ffi::ap_pg_externs::InitMaterializedSRF;
use crate::agg_plan_ffi::ap_pg_externs::sift_col_rel;
use crate::agg_pwt_ffi::pg_sys::MemoryContextMemAllocated;
use crate::agg_pwt_ffi::pg_sys::cstring_to_text_with_len;
use crate::agg_pwt_ffi::pg_sys::get_attname;
use crate::agg_pwt_ffi::pg_sys::get_func_name;
use crate::agg_pwt_ffi::pg_sys::get_func_namespace;
use crate::agg_pwt_ffi::sift_externs::sift_rs_own;

use crate::bm25::pg_b::pg_syms::GetDefaultOpClass;
use crate::bm25::pg_b::pg_syms::tuplestore_putvalues;
use crate::pg::externs::get_opclass_family;

use crate::r3_aex_ffi::two_ops::func_parallel;

unsafe extern "C" {
    pub(super) fn pg_parse_query(sql: *const c_void) -> *mut c_void;
    pub(super) fn hash_search(
        htab: *mut c_void,
        key: *const c_void,
        action: c_int,
        found: *mut bool,
    ) -> *mut c_void;
    pub(super) fn sift_cte_scan_memo_table(
        name: *const core::ffi::c_char,
        ksz: usize,
        esz: usize,
    ) -> *mut c_void;
    pub(super) fn func_volatile(oid: u32) -> core::ffi::c_char;
    pub(super) fn sift_scope_legs_find(ix: *mut c_void, sc: c_int, out: *mut c_void) -> c_int;
    pub(super) fn FetchPreparedStatement(name: *const c_void, throw_err: bool) -> *mut c_void;
    pub(super) fn make_parsestate(parent: *mut c_void) -> *mut c_void;
    pub(super) fn makeParamList(n: c_int) -> *mut c_void;
    pub(super) fn transformExpr(ps: *mut c_void, expr: *mut c_void, kind: c_int) -> *mut c_void;
    pub(super) fn coerce_to_target_type(
        ps: *mut c_void,
        expr: *mut c_void,
        ety: u32,
        tty: u32,
        ttm: i32,
        cc: c_int,
        cf: c_int,
        loc: c_int,
    ) -> *mut c_void;
    pub(super) fn assign_expr_collations(ps: *mut c_void, expr: *mut c_void);
}

#[inline]
pub(super) fn att_align_nom(len: usize, align: u8) -> usize {
    let a = match align {
        b'd' => 8,
        b'i' => 4,
        b's' => 2,
        _ => 1,
    };
    (len + a - 1) & !(a - 1)
}

#[inline]
pub(super) fn varlena_len(ptr: *const u8) -> usize {
    // SAFETY: valid PG varlena datum pointer (VARSIZE_ANY).
    unsafe {
        let b0 = *ptr;
        if (b0 & 1) != 0 {
            if b0 == 1 {
                // VARTAG_EXTERNAL (18 bytes) or VARTAG_INDIRECT / EXPANDED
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

pub(super) fn cstr_to_text(p: *mut c_void) -> Result<u64, SiftError> {
    if p.is_null() {
        return Ok(0);
    }
    let len = unsafe { CStr::from_ptr(p.cast()) }.to_bytes().len() as u64;
    tfn(26, cstring_to_text_with_len as *mut c_void, &[p2u(p), len])
}

pub(super) fn is_polymorphic(ty: u32) -> bool {
    matches!(
        ty,
        2276 | 2277 | 2283 | 2776 | 3500 | 3831 | 5077 | 5078 | 5079 | 5080 | 4537 | 4538
    )
}

pub(super) fn memo_publish(sl: *mut c_void, cx: *mut c_void) -> Result<bool, SiftError> {
    let mut g0 = SiftApArgs::default();
    ap_q(10, &mut g0);
    let top_tx = g0.p[1];
    let lim = tfn(127, sift_cache_limit_bytes as *mut c_void, &[])?;
    let alloc = if lim != 0 {
        tfn(248, MemoryContextMemAllocated as *mut c_void, &[p2u(cx), 1])?
    } else {
        0
    };
    if lim == 0 || tfn(246, sift_cache_room as *mut c_void, &[alloc])? == 0 {
        tfn(
            32,
            sift_cache_adopt_in as *mut c_void,
            &[p2u(cx), p2u(top_tx)],
        )?;
        let prev = fd_get(sl, FD_SIFTSCOPEMEMOSLOT_CX);
        if prev != 0 {
            tfn(31, sift_cache_delete_context as *mut c_void, &[prev])?;
        }
        fd_set(sl, FD_SIFTSCOPEMEMOSLOT_CX, 0);
        return Ok(false);
    }
    tfn(31, sift_cache_adopt as *mut c_void, &[p2u(cx)])?;
    let prev = fd_get(sl, FD_SIFTSCOPEMEMOSLOT_CX);
    if prev != 0 {
        tfn(31, sift_cache_delete_context as *mut c_void, &[prev])?;
    }
    let tick = tfn(127, sift_cache_tick as *mut c_void, &[])?;
    fd_set_batch(
        sl,
        [
            (FD_SIFTSCOPEMEMOSLOT_CX, p2u(cx)),
            (FD_SIFTSCOPEMEMOSLOT_USED, tick),
            (FD_SIFTSCOPEMEMOSLOT_USED, tick),
            (FD_SIFTSCOPEMEMOSLOT_USED, tick),
        ],
    );
    if tfn(68, sift_cache_commit as *mut c_void, &[])? == 0 {
        tfn(
            32,
            sift_cache_adopt_in as *mut c_void,
            &[p2u(cx), p2u(top_tx)],
        )?;
        fd_set(sl, FD_SIFTSCOPEMEMOSLOT_CX, 0);
        return Ok(false);
    }
    Ok(true)
}

pub(super) fn copy_cte_name(owner: *const c_void, s: *const c_void) -> CteName {
    let mut k = CteName {
        owner,
        name: [0; 64],
    };
    if !s.is_null() {
        let bytes = unsafe { CStr::from_ptr(s.cast()) }.to_bytes();
        let n = bytes.len().min(63);
        k.name[..n].copy_from_slice(&bytes[..n]);
    }
    k
}

pub(super) fn handle(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match op {
        300 if a.u[0] == 0 => {
            let p = a.p[0];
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
            let dst = a.p[1].cast::<*mut c_void>();
            for (i, &id) in fds.iter().enumerate() {
                unsafe { *dst.add(i) = fd_addr(p, id) };
            }
            let ops = u2p(fd_get(p, FD_AGGPLAN_OPS));
            let mut oa = SiftApArgs::default();
            oa.u[0] = 11;
            oa.p[0] = ops;
            ap_q(11, &mut oa);
            let jf = oa.u[2];
            let jb = if !ops.is_null() {
                fd_get(ops, FD_SIFTSTOREOPS_JSONB)
            } else {
                0
            };
            let zn = if !ops.is_null() {
                fd_get(ops, FD_SIFTSTOREOPS_ZONE)
            } else {
                0
            };
            a.u[0] = u64::from(!ops.is_null())
                | (u64::from(jb != 0) << 1)
                | (((jf >> 10) & 1) << 2)
                | (((jf >> 5) & 1) << 3)
                | ((jf & 1) << 4)
                | (((jf >> 3) & 1) << 5)
                | (((jf >> 11) & 1) << 6)
                | (((jf >> 12) & 1) << 7)
                | (u64::from(zn != 0 && ((jf >> 13) & 1) != 0) << 8);
            Ok(true)
        }
        301 => match a.u[0] {
            54 => {
                a.u[0] = u64::from(matches!(a.u[1], 6 | 7 | 10 | 11));
                Ok(true)
            }
            155 => {
                let [ops, rid, it] = fd_batch(
                    a.p[0],
                    [FD_AGGPLAN_OPS, FD_AGGPLAN_RELID, FD_AGGPLAN_IS_TABLE],
                );
                a.u[0] = if ops != 0 {
                    tfn(
                        274,
                        u2p(fd_get(u2p(ops), FD_SIFTSTOREOPS_LEAF_HOLDS)),
                        &[rid, it, a.i[0] as u64, a.u[1]],
                    )?
                } else {
                    0
                };
                Ok(true)
            }
            156 => {
                let [ops, rid, it] = fd_batch(
                    a.p[0],
                    [FD_AGGPLAN_OPS, FD_AGGPLAN_RELID, FD_AGGPLAN_IS_TABLE],
                );
                let jb = u2p(fd_get(u2p(ops), FD_SIFTSTOREOPS_JSONB));
                a.u[0] = tfn(
                    275,
                    u2p(fd_get(jb, FD_SIFTJSONBOPS_PATH_DECLARED)),
                    &[rid, it, a.i[0] as u64, p2u(a.p[1])],
                )?;
                Ok(true)
            }
            158 => {
                let ops = fd_get(a.p[0], FD_AGGPLAN_OPS);
                a.u[0] = if ops != 0 {
                    tfn(
                        232,
                        u2p(fd_get(u2p(ops), FD_SIFTSTOREOPS_SCHEMA)),
                        &[
                            a.u[1],
                            u64::from(a.u[2] != 0),
                            p2u(fd_addr(a.p[0], FD_AGGPLAN_SCH)),
                        ],
                    )?
                } else {
                    0
                };
                Ok(true)
            }
            160 => {
                a.u[0] = fd_get(a.p[0], FD_ATTRMAP_ATTNUMS);
                Ok(true)
            }
            161 => {
                let [rt, rl] = fd_batch(a.p[0], [FD_AGGPLAN_ROOT, FD_AGGPLAN_REL]);
                let mut ra = SiftApArgs::default();
                ra.u[0] = 3;
                ra.p[0] = u2p(rt);
                ra.u[1] = fd_get(u2p(rl), FD_RELOPTINFO_RELID);
                ap_op(201, &mut ra)?;
                let rid = fd_get(ra.p[0], FD_RANGETBLENTRY_RELID);
                let an = u2p(tfn(
                    276,
                    get_attname as *mut c_void,
                    &[rid, a.i[0] as u64, 0],
                )?);
                let s = unsafe { CStr::from_ptr(an.cast()) }.to_str().unwrap_or("");
                let msg = format!("the index does not hold the column \"{s}\"\0");
                a.u[0] = p2u(mem_op(
                    4,
                    msg.as_ptr().cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?);
                Ok(true)
            }
            _ => Ok(false),
        },
        303 => match a.u[0] {
            5 => {
                let rid = a.u[1] as u32;
                let mut ex = false;
                let rels = fd_get(a.p[0], FD_SCANMEMO_RELS);
                let rd = u2p(tfn(
                    263,
                    hash_search as *mut c_void,
                    &[
                        rels,
                        p2u((&rid as *const u32).cast()),
                        1,
                        p2u((&mut ex as *mut bool).cast()),
                    ],
                )?)
                .cast::<RelRead>();
                if ex {
                    a.u[0] = u64::from(unsafe { (*rd).scannable });
                } else {
                    let sc = tfn(5, sift_agg_rel_scannable as *mut c_void, &[u64::from(rid)])? != 0;
                    unsafe { (*rd).scannable = sc };
                    a.u[0] = u64::from(sc);
                }
                Ok(true)
            }
            6 if a.u[1] == 1 || a.u[1] == 3 => {
                let [ctes, names] = fd_batch(a.p[0], [FD_SCANMEMO_CTES, FD_SCANMEMO_NAMES]);
                if a.u[1] == 1 {
                    let k = copy_cte_name(a.p[1], a.p[2]);
                    let en = u2p(tfn(
                        263,
                        hash_search as *mut c_void,
                        &[names, p2u((&k as *const CteName).cast()), 1, 0],
                    )?)
                    .cast::<NamedCte>();
                    unsafe { (*en).cte = a.p[3] };
                } else if names != 0 {
                    let nm = copy_cte_name(a.p[1], a.p[2]);
                    let en = u2p(tfn(
                        263,
                        hash_search as *mut c_void,
                        &[names, p2u((&nm as *const CteName).cast()), 0, 0],
                    )?)
                    .cast::<NamedCte>();
                    if !en.is_null() {
                        let cte = unsafe { (*en).cte };
                        let rec = fd_get(cte, FD_COMMONTABLEEXPR_CTERECURSIVE);
                        let rd = if rec == 0 {
                            let ck = CteKey {
                                owner: nm.owner,
                                cte,
                            };
                            u2p(tfn(
                                263,
                                hash_search as *mut c_void,
                                &[ctes, p2u((&ck as *const CteKey).cast()), 0, 0],
                            )?)
                        } else {
                            ptr::null_mut()
                        };
                        a.p[0] = cte.cast_mut();
                        a.u[0] = rec;
                        a.p[1] = rd;
                    } else {
                        a.p[0] = ptr::null_mut();
                        a.p[1] = ptr::null_mut();
                    }
                }
                Ok(true)
            }
            7 => {
                let (bd, tg) = (a.p[0], a.p[1]);
                let mut bci = fd_get(bd, FD_CTEREAD_BODY_COPY_INDEX);
                if bci == 0 {
                    bci = tfn(
                        264,
                        sift_cte_scan_memo_table as *mut c_void,
                        &[
                            p2u(c"sift CTE body copies".as_ptr().cast()),
                            core::mem::size_of::<*mut c_void>() as u64,
                            core::mem::size_of::<CteCopies>() as u64,
                        ],
                    )?;
                    fd_set(bd, FD_CTEREAD_BODY_COPY_INDEX, bci);
                }
                let mut ex = false;
                let en = u2p(tfn(
                    263,
                    hash_search as *mut c_void,
                    &[
                        bci,
                        p2u((&tg as *const *mut c_void).cast()),
                        1,
                        p2u((&mut ex as *mut bool).cast()),
                    ],
                )?)
                .cast::<CteCopies>();
                if !ex {
                    unsafe { (*en).copies = 0 };
                    let bc =
                        list_op(0, u2p(fd_get(bd, FD_CTEREAD_BODY_COPIES)), en.cast(), 0, 0)?.p[0];
                    fd_set(bd, FD_CTEREAD_BODY_COPIES, p2u(bc));
                }
                // CTE_MAX_COPIES == 8
                unsafe { (*en).copies = ((*en).copies + a.i[0] as c_int).min(9) };
                Ok(true)
            }
            15 => {
                let p = a.p[0];
                let [xs, er, rt_p, rl] = fd_batch(
                    p,
                    [
                        FD_AGGPLAN_XSEED,
                        FD_AGGPLAN_ELEM_REL,
                        FD_AGGPLAN_ROOT,
                        FD_AGGPLAN_REL,
                    ],
                );
                let col_fn = if a.u[1] != 0 && er == 0 {
                    let mut ra = SiftApArgs::default();
                    ra.u[0] = 15;
                    ap_op_raw(303, &mut ra)?;
                    ra.p[0]
                } else {
                    u2p(tfn(98, ptr::null_mut(), &[])?)
                };
                let un = xs != 0 && fd_get(u2p(xs), FD_SIFTAGGEXT_UNNEST) != 0;
                let rs = SiftAggResolver {
                    column: col_fn,
                    ctx: p,
                    arith_ok: a.u[1] == 0 && un,
                    elem_relid: if a.u[1] != 0 && er != 0 {
                        fd_get(u2p(er), FD_RELOPTINFO_RELID) as u32
                    } else {
                        0
                    },
                };
                let mut rtype: u32 = 0;
                let ok = if a.u[1] == 0 {
                    tfn(
                        280,
                        sift_agg_derive_of as *mut c_void,
                        &[
                            p2u((&rs as *const SiftAggResolver).cast()),
                            p2u(a.p[2]),
                            u64::from(a.u[2] != 0),
                            p2u(a.p[1]),
                            p2u((&mut rtype as *mut u32).cast()),
                        ],
                    )? != 0
                        && (xs == 0
                            || un
                            || tfn(0, sift_agg_derive_vec_typed as *mut c_void, &[p2u(a.p[1])])?
                                != 0)
                } else {
                    let sp = fd_addr(p, FD_AGGPLAN_SPEC);
                    let pgx = fd_addr(sp, FD_SIFTAGGSPEC_PGEXPR);
                    tfn(
                        281,
                        sift_agg_pgexpr_derive_of as *mut c_void,
                        &[
                            rt_p,
                            p2u((&rs as *const SiftAggResolver).cast()),
                            fd_get(u2p(rl), FD_RELOPTINFO_RELID),
                            p2u(a.p[2]),
                            u64::from(a.u[2] != 0),
                            p2u(a.p[1]),
                            p2u((&mut rtype as *mut u32).cast()),
                            p2u(pgx),
                        ],
                    )? != 0
                };
                a.u[0] = u64::from(ok);
                a.u[1] = u64::from(rtype);
                Ok(true)
            }
            18 if a.u[1] == 1 => {
                let lv = SiftAggLeaves {
                    schema: a.p[1],
                    first: a.p[2],
                    nleaves: a.p[3],
                    json: a.p[4],
                };
                unsafe {
                    ptr::copy_nonoverlapping(
                        &lv,
                        fd_addr(a.p[0], FD_AGGPLAN_LEAVES).cast::<SiftAggLeaves>(),
                        1,
                    )
                };
                Ok(true)
            }
            18 if a.u[1] == 2 => {
                let mut g3 = SiftApArgs::default();
                g3.u[0] = 3;
                ap_q(10, &mut g3);
                let sz = (g3.u[6] & 0xFFFF) as usize;
                let dst = unsafe { a.p[1].cast::<u8>().add(a.i[0] as usize * sz) };
                let src = unsafe { a.p[2].cast::<u8>().add(a.i[1] as usize * sz) };
                unsafe { ptr::copy_nonoverlapping(src, dst, sz) };
                // SiftStoreAtt.attno is first i16 field? Better check offset -> let's keep u1==2 in C? Wait: let's check!
                let _ = (dst, src);
                Ok(false)
            }
            19 => {
                let ix = a.p[0];
                let [rrel, rix] = fd_batch(ix, [FD_RELATIONDATA_RD_REL, FD_RELATIONDATA_RD_INDEX]);
                let [val, natt] = fd_batch(
                    u2p(rix),
                    [
                        FD_FORMDATA_PG_INDEX_INDISVALID,
                        FD_FORMDATA_PG_INDEX_INDNATTS,
                    ],
                );
                let am = fd_get(u2p(rrel), FD_FORMDATA_PG_CLASS_RELAM);
                let mut g2 = SiftApArgs::default();
                g2.u[0] = 2;
                ap_q(10, &mut g2);
                let mut r1 = SiftApArgs::default();
                r1.u[0] = 1;
                r1.p[0] = ix;
                r1.i[0] = 1;
                ap_op_raw(304, &mut r1)?;
                a.u[0] = u64::from(val != 0 && am < g2.u[5] && (natt as i64) > 0);
                a.i[0] = if !r1.p[0].is_null() {
                    arr_rw(r1.p[0], 2, 0, false, 1) as i64
                } else {
                    0
                };
                Ok(true)
            }
            _ => Ok(false),
        },
        _ => return tail::handle_part(op, a),
    }
}
