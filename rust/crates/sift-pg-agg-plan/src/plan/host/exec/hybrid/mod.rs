//! Rust handlers for slimmed `agg_plan_pg_executor.c` op `408 sub 4` (`ApHybShell` exec leaves).

pub use crate::hooks::key_value;
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::read_fields;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_col_am::preds::{SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL};
use sift_host::SiftError;
use sift_pg_base::abi::consts_shared::{SIFT_ARR_INT4, SIFT_ARR_TEXT};

use super::{p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, struct_size,
};
use crate::plan::host::fields::*;

use crate::hooks::runtime_ext_sift_mem_allocset_create as sift_mem_allocset_create;
use crate::hooks::sift_agg_par_dsm_block;
use crate::hooks::sift_agg_par_dsm_size;
use crate::hooks::sift_agg_par_engine_end;
use crate::hooks::sift_agg_par_engine_make;
use crate::hooks::sift_agg_par_launched;
use crate::hooks::sift_agg_par_radix_parts;
use crate::hooks::sift_agg_par_run_end;
use crate::hooks::sift_agg_par_run_new;
use crate::hooks::sift_agg_par_shape_fill;
use crate::hooks::sift_arr_query_add;
use crate::hooks::sift_col_numeric_key_fits;
use crate::hooks::sift_dir_export;
use crate::hooks::sift_hybrid_b_chunk;
use crate::hooks::sift_hybrid_b_chunk_pages;
use crate::hooks::sift_hybrid_b_emit;
use crate::hooks::sift_hybrid_begin;
use crate::hooks::sift_hybrid_set_batch_check;
use crate::hooks::sift_hybrid_set_limit;
use crate::hooks::sift_index_dir_export;
use crate::hooks::sift_iter_begin;
use crate::hooks::sift_iter_ranges;
use crate::hooks::sift_mem_commit;
use crate::hooks::sift_mem_raw_bytes;
use crate::hooks::sift_par_get_bind;
use crate::hooks::sift_par_init;
use crate::hooks::sift_par_reinit;
use crate::hooks::sift_par_set_bind;
use crate::hooks::sift_par_worker_attach_custom;
use crate::hooks::sift_plan_recheck;
use crate::hooks::sift_rank_begin;
use crate::hooks::sift_rank_feedback;
use crate::hooks::sift_rank_next;
use crate::hooks::sift_rank_ties;
use crate::hooks::sift_shared_dir;
use crate::hooks::sift_state_close;
use crate::hooks::sift_state_open;
use crate::hooks::sift_state_open_dir;
use crate::hooks::sift_state_open_shared;
use crate::hooks::sift_store_ops_require;
use crate::hooks::sift_vis_fetch;
use crate::plan::bridge::shells::sift_hybrid_agg_b;
use crate::plan::bridge::shells::sift_hybrid_agg_b_pages;

use crate::hooks::group_int_datum;
use crate::hooks::sift_agg_par_admit;
use crate::hooks::sift_agg_scaled_numeric_export as sift_agg_scaled_numeric;
use crate::hooks::sift_col_rel;
use crate::pg::externs::ReleaseBuffer;
use crate::plan::host::externs::ExecIndexBuildScanKeys;
use crate::plan::host::externs::IndexGetRelation;
use crate::plan::host::externs::deparse_expression;
use crate::plan::host::externs::sift_ap_s1_cb;
use crate::plan::node::direct::tuplestore_gettupleslot;
use sift_pg_agg_abi::externs::CreateExprContext;
use sift_pg_agg_abi::externs::GetMemoryChunkSpace;
use sift_pg_agg_abi::externs::MemoryContextDelete;
use sift_pg_agg_abi::externs::MemoryContextReset;
use sift_pg_agg_abi::externs::cstring_to_text_with_len;
use sift_pg_agg_abi::externs::dsa_free;
use sift_pg_agg_abi::externs::dsa_get_address;
use sift_pg_agg_abi::externs::dsm_find_mapping;
use sift_pg_agg_abi::externs::get_hash_memory_limit;
use sift_pg_agg_abi::externs::sift_agg_par_dsm_init;
use sift_pg_agg_abi::externs::sift_agg_par_dsm_reinit;
use sift_pg_agg_abi::externs::sift_rs_own;
use sift_pg_agg_abi::externs::sift_rs_owned_drop;
use sift_pg_agg_abi::externs::sift_vis_nblocks;
use sift_pg_agg_abi::externs::table_slot_create;
use sift_pg_agg_abi::externs::tuplestore_end;

use sift_pg_agg_abi::externs::BuildIndexInfo;
use sift_pg_agg_abi::externs::PredicateLockRelation;
use sift_pg_agg_abi::externs::TupleDescCopyEntry;
use sift_pg_agg_abi::externs::clauselist_selectivity;
use sift_pg_agg_abi::externs::tuplestore_begin_heap;
use sift_pg_agg_abi::externs::tuplestore_puttupleslot;

unsafe extern "C" {
    pub fn dsa_allocate_extended(area: *mut c_void, sz: usize, fl: c_int) -> u64;
    pub fn make_ands_explicit(l: *mut c_void) -> *mut c_void;
    pub fn set_deparse_context_plan(
        dc: *mut c_void,
        pl: *mut c_void,
        anc: *mut c_void,
    ) -> *mut c_void;
    pub fn array_iterate(it: *mut c_void, val: *mut u64, isnull: *mut bool) -> bool;
    pub fn array_free_iterator(it: *mut c_void);
    pub fn addRTEPermissionInfo(list: *mut *mut c_void, rte: *mut c_void) -> *mut c_void;
    pub fn setup_simple_rel_arrays(r: *mut c_void);
    pub fn build_simple_rel(r: *mut c_void, relid: c_int, parent: *mut c_void) -> *mut c_void;
    pub fn estimate_expression_value(r: *mut c_void, node: *mut c_void) -> *mut c_void;
}

#[repr(C)]
#[derive(Debug)]
pub struct ColView {
    kind: u32,
    i: *const i64,
    f: *const f64,
    s: *const *const c_void,
    slen: *const u32,
    isnull: *const bool,
    tag: *const u8,
}

#[repr(C)]
#[derive(Debug)]
pub struct ApColValue {
    v: u64,
    len: u32,
}

#[inline]
pub fn tid_of_key(k: u64) -> [u16; 3] {
    let blk = (k >> 16) as u32;
    let off = (k & 0xFFFF) as u16;
    [(blk >> 16) as u16, (blk & 0xFFFF) as u16, off]
}

#[inline]
pub fn key_of_tid(t: [u16; 3]) -> u64 {
    let blk = ((u32::from(t[0])) << 16) | u32::from(t[1]);
    ((u64::from(blk)) << 16) | u64::from(t[2])
}

#[inline]
pub fn s1_cb(idx: u32) -> u64 {
    p2u(unsafe { sift_ap_s1_cb(idx) })
}

#[repr(C)]
pub(crate) struct HybridFields {
    rs: *mut c_void,
    rs_owned: *mut c_void,
    iinfo: *mut c_void,
    heapslot: *mut c_void,
    tsch: *mut c_void,
    owner: *mut c_void,
    shape: *mut c_void,
    eng: *mut c_void,
    store: *mut c_void,
    fstats: *mut c_void,
    par: *mut c_void,
    vmbuf: *mut c_void,
    matches: *mut c_void,
    pub(crate) vis: *mut c_void,
    out_tid: *mut c_void,
    sb_pages: u64,
}

unsafe extern "C" {
    fn sift_ap_hybrid_fields(shell: *mut c_void) -> HybridFields;
}

pub(crate) fn hybrid_fields(shell: *mut c_void) -> HybridFields {
    unsafe { sift_ap_hybrid_fields(shell) }
}

#[inline]
pub fn typealign(al: usize, len: usize) -> usize {
    (len + al - 1) & !(al - 1)
}

pub fn handle(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    if a.u[0] != 4 {
        return Ok(false);
    }
    let k = a.i[0];
    let [p0, p1, p2, p3] = [p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2]), p2u(a.p[3])];
    match k {
        1 => {
            let hp = hybrid_fields(a.p[0]);
            let (rs_p, own_p) = (
                hp.rs.cast::<*mut c_void>(),
                hp.rs_owned.cast::<*mut c_void>(),
            );
            if !a.p[1].is_null() {
                let qcx = fd_get(a.p[2], FD_ESTATE_ES_QUERY_CXT);
                let own = u2p(invoke::call!(sift_rs_own, ptr_ptr_ptr_ptr, qcx, p1, p3)?);
                unsafe {
                    *rs_p = a.p[1];
                    *own_p = own;
                }
            } else {
                let cur = unsafe { *own_p };
                if !cur.is_null() {
                    invoke::call!(sift_rs_owned_drop, void_ptr, p2u(cur))?;
                }
                unsafe {
                    *own_p = ptr::null_mut();
                    *rs_p = ptr::null_mut();
                }
            }
            Ok(true)
        }
        2 => {
            let hp = hybrid_fields(a.p[0]);
            let tsch = hp.tsch;
            let ops = u2p(invoke::call!(
                sift_store_ops_require,
                ptr_u32_bool,
                a.u[1],
                u64::from(a.u[2] != 0)
            )?);
            if a.u[2] != 0 {
                invoke::bool_u32_bool_ptr(
                    u2p(fd_get(ops, FD_SIFTSTOREOPS_SCHEMA)),
                    a.u[1],
                    1,
                    p2u(tsch),
                )?;
            }
            let af = if a.u[2] != 0 {
                u2p(fd_get(tsch, FD_SIFTSTORESCHEMA_ATT_FIRST))
            } else {
                ptr::null_mut()
            };
            let rid = invoke::call!(IndexGetRelation, u32_u32_bool, a.u[1], 1)?;
            *a = SiftApArgs::default().ptrs((ops, af)).with_u(&[rid]);
            Ok(true)
        }
        3 => {
            let hp = hybrid_fields(a.p[0]);
            let ii = u2p(invoke::call!(BuildIndexInfo, ptr_ptr, p1)?);
            let hs = u2p(invoke::call!(table_slot_create, ptr_ptr_ptr, p2, 0)?);
            unsafe {
                *hp.iinfo.cast::<*mut c_void>() = ii;
                *hp.heapslot.cast::<*mut c_void>() = hs;
            }
            let es = fd_get(a.p[0], FD_PLANSTATE_STATE);
            let qcx = fd_get(u2p(es), FD_ESTATE_ES_QUERY_CXT);
            let ec1 = u2p(invoke::call!(CreateExprContext, ptr_ptr, es)?);
            let ec2 = u2p(invoke::call!(CreateExprContext, ptr_ptr, es)?);
            let mcx = u2p(invoke::call!(
                sift_mem_allocset_create,
                ptr_ptr_ptr,
                qcx,
                p2u(c"sift hybrid scan".as_ptr().cast())
            )?);
            *a = SiftApArgs::default().ptrs((ec1, ec2, hs, mcx));
            Ok(true)
        }
        4 => {
            let (sk, rt, nk, nrt) = build_scan_keys(p0, p1, p2, true)?;
            *a = SiftApArgs::default().ptrs((sk, rt)).with_u(&[
                (nk as u32 as u64) | ((nrt as u32 as u64) << 32),
                struct_size(SZ_SCANKEYDATA),
            ]);
            Ok(true)
        }
        5 => {
            let sk = if a.u[3] != 0 {
                let rki = u2p(p1 + a.u[1] * struct_size(SZ_INDEXRUNTIMEKEYINFO));
                u2p(fd_get(rki, FD_INDEXRUNTIMEKEYINFO_SCAN_KEY))
            } else {
                u2p(p1 + a.u[1] * struct_size(SZ_SCANKEYDATA))
            };
            read_fields!(
                sk,
                fl = FD_SCANKEYDATA_SK_FLAGS,
                att = FD_SCANKEYDATA_SK_ATTNO,
                sub = FD_SCANKEYDATA_SK_SUBTYPE,
                arg = FD_SCANKEYDATA_SK_ARGUMENT
            );
            let flags = fl as u32;
            let sz = if flags & (SK_SEARCHARRAY | SK_ISNULL) == SK_SEARCHARRAY {
                pg_leaf::array_info(arg)?.count as u64
            } else {
                0
            };
            let ix = a.p[2];
            let ty = if !ix.is_null() {
                let relation_attr = inspect::relation_attr(ix, att as i64);
                relation_attr.ty as u32
            } else {
                0
            };
            let ex = if ix.is_null()
                || flags & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL | SK_SEARCHARRAY) != 0
            {
                true
            } else if ty == 1700 {
                let cr = u2p(invoke::call!(sift_col_rel, ptr_ptr, p2)?);
                let first = arr_rw(u2p(fd_get(cr, FD_SIFTCOLREL_FIRST)), 4, att, false, 1);
                let cols = fd_get(u2p(fd_get(cr, FD_SIFTCOLREL_SCHEMA)), FD_SIFTCOLSCHEMA_COLS);
                let sc = fd_get(
                    u2p(cols + first * struct_size(SZ_SIFTCOLDEF)),
                    FD_SIFTCOLDEF_SCALE,
                );
                invoke::call!(sift_col_numeric_key_fits, bool_int_u64, sc, arg)? != 0
            } else if ty == 700 || ty == 701 {
                let eff = if sub != 0 { sub as u32 } else { ty };
                let fv = if eff == 700 {
                    f64::from(f32::from_bits(arg as u32))
                } else {
                    f64::from_bits(arg)
                };
                !fv.is_nan()
            } else {
                true
            };
            *a = SiftApArgs::default().with_u(&[u64::from(flags), sz, u64::from(ex)]);
            Ok(true)
        }
        6 => {
            let cr = u2p(invoke::call!(sift_col_rel, ptr_ptr, p1)?);
            let sc = u2p(fd_get(cr, FD_SIFTCOLREL_SCHEMA));
            let d = u2p(fd_get(sc, FD_SIFTCOLSCHEMA_COLS) + a.u[1] * struct_size(SZ_SIFTCOLDEF));
            read_fields!(
                d,
                fl = FD_SIFTCOLDEF_FLAGS,
                ty = FD_SIFTCOLDEF_TYPE,
                scale = FD_SIFTCOLDEF_SCALE,
                lanes = FD_SIFTCOLDEF_LANES
            );
            let arrlen_h = ty == 19 && lanes == 3 && (fl & 0x0004) == 0;
            let num_ok = if a.u[2] == 1700 && ty == 7 && lanes <= 1 {
                let relid = fd_get(a.p[1], FD_RELATIONDATA_RD_ID);
                let ops = u2p(invoke::call!(
                    sift_store_ops_require,
                    ptr_u32_bool,
                    relid,
                    0
                )?);
                let hy = u2p(fd_get(ops, FD_SIFTSTOREOPS_HYBRID));
                fd_get(hy, FD_SIFTHYBRIDOPS_NUMERIC_KEYS) != 0
            } else {
                false
            };
            *a = SiftApArgs::default().with_u(&[
                (fl & 0xFFFF) | (u64::from(arrlen_h) << 16) | (u64::from(num_ok) << 17),
                scale,
            ]);
            Ok(true)
        }
        7 => {
            let ty = a.u[1];
            let eff_ty = if ty == 1043 { 25 } else { ty };
            invoke::call!(
                key_value,
                void_u32_i32_u64_ptr,
                eff_ty,
                (-1i64) as u64,
                a.u[2],
                p1
            )?;
            if ty == 25 || ty == 1043 {
                let cv = unsafe { &mut *a.p[1].cast::<ApColValue>() };
                let dst = pg_leaf::context_alloc(a.p[2], u64::from(cv.len.max(1)))?;
                unsafe {
                    ptr::copy_nonoverlapping(
                        cv.v as usize as *const u8,
                        dst.cast::<u8>(),
                        cv.len as usize,
                    )
                };
                cv.v = p2u(dst);
            }
            Ok(true)
        }
        8 if a.u[1] != 0 => {
            if a.u[1] == 1 {
                let (mut val, mut nu) = (0u64, false);
                if invoke::call!(
                    array_iterate,
                    bool_ptr_ptr_ptr,
                    p1,
                    p2u((&mut val as *mut u64).cast()),
                    p2u((&mut nu as *mut bool).cast())
                )? == 0
                {
                    a.u[0] = 0;
                } else if nu {
                    fd_set(a.p[2], FD_SIFTARRQUERY_HAS_NULL, 1);
                    *a = SiftApArgs::default().with_u(&[1]);
                } else {
                    let old = pg_leaf::switch(a.p[4]);
                    let kd = fd_get(a.p[2], FD_SIFTARRQUERY_KIND);
                    let added = if kd == u64::from(SIFT_ARR_TEXT) {
                        let ta = pg_leaf::packed_bytes(val)?;
                        invoke::call!(
                            sift_arr_query_add,
                            bool_ptr_ptr_int_i64_ptr,
                            p2,
                            p2u(ta.data),
                            ta.len,
                            0,
                            p3
                        )?
                    } else {
                        let iv = if kd == u64::from(SIFT_ARR_INT4) {
                            val as i32 as i64
                        } else {
                            val as i64
                        };
                        invoke::call!(
                            sift_arr_query_add,
                            bool_ptr_ptr_int_i64_ptr,
                            p2,
                            0,
                            0,
                            iv as u64,
                            p3
                        )?
                    };
                    let _ = pg_leaf::switch(old);
                    a.u[0] = 1;
                    a.u[1] = u64::from(added == 0);
                }
            } else {
                invoke::call!(array_free_iterator, void_ptr, p1)?;
                let [n, hn] = fd_batch(a.p[2], [FD_SIFTARRQUERY_N, FD_SIFTARRQUERY_HAS_NULL]);
                if a.u[2] == 0 && n > 0 {
                    let seen = pg_leaf::context_zero(a.p[3], n * 4)?;
                    fd_set(a.p[2], FD_SIFTARRQUERY_SEEN, p2u(seen));
                }
                *a = SiftApArgs::default().with_u(&[n, hn, struct_size(SZ_SIFTARRQUERY)]);
            }
            Ok(true)
        }
        9 if a.u[1] == 0 => {
            let cx = hybrid_context(c"sift hybrid bound selectivity")?;
            let old = pg_leaf::switch(cx);
            let mk = |id: u64| -> Result<*mut c_void, SiftError> {
                pg_leaf::make_or_copy(id, core::ptr::null_mut())
            };
            let q = mk(1)?; // Query
            let glob = mk(39)?; // PlannerGlobal
            let r = mk(35)?; // PlannerInfo
            let jd = mk(40)?; // JoinDomain
            let rte = mk(2)?; // RangeTblEntry
            let jds = pg_leaf::list1(jd)?;
            let es = u2p(fd_get(a.p[0], FD_PLANSTATE_STATE));
            let bp = fd_get(es, FD_ESTATE_ES_PARAM_LIST_INFO);
            fd_set(glob, FD_PLANNERGLOBAL_BOUNDPARAMS, bp);
            fd_set(q, FD_QUERY_COMMANDTYPE, 1); // CMD_SELECT
            fd_set_batch(
                r,
                [
                    (FD_PLANNERINFO_PARSE, p2u(q)),
                    (FD_PLANNERINFO_GLOB, p2u(glob)),
                    (FD_PLANNERINFO_QUERY_LEVEL, 1),
                    (FD_PLANNERINFO_PLANNER_CXT, p2u(cx)),
                ],
            );
            fd_set_batch(
                r,
                [
                    (FD_PLANNERINFO_WT_PARAM_ID, (-1i64) as u64),
                    (FD_PLANNERINFO_JOIN_DOMAINS, p2u(jds)),
                ],
            );
            let relid = fd_get(a.p[1], FD_RELATIONDATA_RD_ID);
            fd_set_batch(
                rte,
                [
                    (FD_RANGETBLENTRY_RTEKIND, 0),
                    (FD_RANGETBLENTRY_RELID, relid),
                    (FD_RANGETBLENTRY_RELKIND, u64::from(b'r')),
                    (FD_RANGETBLENTRY_RELLOCKMODE, 1),
                ],
            );
            fd_set(rte, FD_RANGETBLENTRY_INFROMCL, 1);
            let rtbl = pg_leaf::list1(rte)?;
            fd_set(q, FD_QUERY_RTABLE, p2u(rtbl));
            invoke::call!(
                addRTEPermissionInfo,
                ptr_ptr_ptr,
                p2u(fd_addr(q, FD_QUERY_RTEPERMINFOS)),
                p2u(rte)
            )?;
            invoke::call!(setup_simple_rel_arrays, void_ptr, p2u(r))?;
            invoke::call!(build_simple_rel, ptr_ptr_int_ptr, p2u(r), 1, 0)?;
            let cl_cp = pg_leaf::make_or_copy(0, a.p[2])?;
            let est = invoke::call!(estimate_expression_value, ptr_ptr_ptr, p2u(r), p2u(cl_cp))?;
            let sel = f64::from_bits(invoke::call!(
                clauselist_selectivity,
                f64_ptr_ptr_int_int_ptr,
                p2u(r),
                est,
                1,
                0,
                0
            )?);
            let _ = pg_leaf::switch(old);
            invoke::call!(MemoryContextDelete, void_ptr, p2u(cx))?;
            a.d[0] = sel;
            Ok(true)
        }
        9 if a.u[1] == 1 => {
            let hp = hybrid_fields(a.p[0]);
            let par = hp.par;
            let es = fd_get(a.p[0], FD_PLANSTATE_STATE);
            let dsa = fd_get(u2p(es), FD_ESTATE_ES_QUERY_DSA);
            if a.u[2] == 3 {
                fd_set_batch(par, [(FD_SIFTPAR_SH, p2), (FD_SIFTPAR_AREA, dsa)]);
            } else {
                let sbp = hp.sb_pages;
                let nblk = invoke::call!(sift_vis_nblocks, u32_ptr, p3)?;
                let nsb = (nblk + sbp - 1) / sbp;
                let tmp = hybrid_context(c"sift hybrid par dir")?;
                let old = pg_leaf::switch(tmp);
                let ist = u2p(invoke::call!(
                    sift_state_open,
                    ptr_ptr_ptr,
                    p2u(a.p[4]),
                    p2u(tmp)
                )?);
                let mut len: usize = 0;
                let dir = fd_get(ist, FD_SIFTINDEXSTATE_DIR);
                let blob = invoke::call!(
                    sift_dir_export,
                    ptr_ptr_ptr,
                    dir,
                    p2u((&mut len as *mut usize).cast())
                )?;
                let sh_p = if a.u[2] == 2 {
                    fd_get(par, FD_SIFTPAR_SH)
                } else {
                    p2
                };
                fd_set_batch(par, [(FD_SIFTPAR_SH, sh_p), (FD_SIFTPAR_AREA, dsa)]);
                let nw = fd_get(a.p[1], FD_PARALLELCONTEXT_NWORKERS);
                if a.u[2] == 2 {
                    invoke::call!(sift_par_reinit, void_ptr_ptr_int_u32, sh_p, dsa, nw, nsb)?;
                } else {
                    invoke::call!(sift_par_init, void_ptr_int_u32, sh_p, nw, nsb)?;
                }
                invoke::call!(
                    sift_par_set_bind,
                    void_ptr_ptr_ptr_size,
                    sh_p,
                    dsa,
                    blob,
                    len as u64
                )?;
                invoke::call!(sift_state_close, void_ptr, p2u(ist))?;
                let _ = pg_leaf::switch(old);
                invoke::call!(MemoryContextDelete, void_ptr, p2u(tmp))?;
            }
            Ok(true)
        }
        9 if a.u[1] == 2 && a.u[2] != 0 => {
            let es = fd_get(a.p[0], FD_PLANSTATE_STATE);
            let dsa = fd_get(u2p(es), FD_ESTATE_ES_QUERY_DSA);
            if a.u[2] == 1 {
                if a.u[3] != 0 && dsa != 0 {
                    invoke::call!(dsa_free, void_ptr_i64, dsa, a.u[3])?;
                }
            } else {
                a.p[0] = if a.u[3] != 0 && dsa != 0 {
                    u2p(invoke::call!(dsa_get_address, ptr_ptr_u64, dsa, a.u[3])?)
                } else {
                    ptr::null_mut()
                };
            }
            Ok(true)
        }
        9 if a.u[1] == 3 => {
            let hp = hybrid_fields(a.p[0]);
            let (owner, eng) = (hp.owner, hp.eng);
            let old = pg_leaf::switch(a.p[4]);
            invoke::call!(
                sift_agg_par_launched,
                void_ptr_ptr_ptr,
                p2u(owner),
                p2u(a.p[4]),
                p2u(fd_addr(a.p[1], FD_SIFTAGGPARDSMHDR_MEM_BUDGET))
            )?;
            let mut run = a.p[3];
            if run.is_null() {
                let ec = u2p(fd_get(a.p[0], FD_PLANSTATE_PS_EXPRCONTEXT));
                let ptm = fd_get(ec, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
                let es = u2p(fd_get(a.p[0], FD_PLANSTATE_STATE));
                let snap = fd_get(es, FD_ESTATE_ES_SNAPSHOT);
                invoke::call!(
                    sift_agg_par_engine_make,
                    void_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr,
                    p2u(eng),
                    p2u(a.p[5]),
                    p2u(a.p[4]),
                    ptm,
                    p2u(a.p[6]),
                    p1,
                    0,
                    0,
                    snap
                )?;
                fd_set(eng, FD_SIFTAGGPARENGINE_SCAN_MORSEL, s1_cb(27));
                fd_set(eng, FD_SIFTAGGPARENGINE_SCAN_UNMATCHED, 0);
                run = u2p(invoke::call!(
                    sift_agg_par_run_new,
                    ptr_ptr_ptr_ptr,
                    p1,
                    p2u(eng),
                    0
                )?);
            }
            let _ = pg_leaf::switch(old);
            a.p[3] = run;
            // Delegate only the PG_TRY-guarded `sift_agg_par_next` with `ap_cur_par_shell` to C
            Ok(false)
        }
        _ => return tail::handle_part(a),
    }
}

pub(crate) fn build_scan_keys(
    p0: u64,
    p1: u64,
    p2: u64,
    arrays: bool,
) -> Result<(*mut c_void, *mut c_void, c_int, c_int), SiftError> {
    let (mut sk, mut rt, mut ak) = (
        ptr::null_mut::<c_void>(),
        ptr::null_mut::<c_void>(),
        ptr::null_mut::<c_void>(),
    );
    let (mut nk, mut nrt, mut na): (c_int, c_int, c_int) = (0, 0, 0);
    invoke::call!(
        ExecIndexBuildScanKeys,
        void_ptr_ptr_ptr_bool_ptr_ptr_ptr_ptr_ptr_ptr,
        p0,
        p1,
        p2,
        0,
        p2u((&mut sk as *mut *mut c_void).cast()),
        p2u((&mut nk as *mut c_int).cast()),
        p2u((&mut rt as *mut *mut c_void).cast()),
        p2u((&mut nrt as *mut c_int).cast()),
        if arrays { p2u((&raw mut ak).cast()) } else { 0 },
        if arrays { p2u((&raw mut na).cast()) } else { 0 }
    )?;
    Ok((sk, rt, nk, nrt))
}

fn hybrid_context(name: &core::ffi::CStr) -> Result<*mut c_void, SiftError> {
    let context = crate::plan::host::snapshot::planner_settings().current_context;
    Ok(u2p(invoke::call!(
        sift_mem_allocset_create,
        ptr_ptr_ptr,
        p2u(context),
        p2u(name.as_ptr().cast())
    )?))
}
