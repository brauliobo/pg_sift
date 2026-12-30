pub use crate::hooks::key_value;
use crate::plan::host::client::{fd_ptr, fd_set_ptr, field_pointer};
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, pg};
use sift_pg_base::pg::pg_try_call;
#[cfg(feature = "host-pg")]
pub mod tail;
use super::{p2u, u2p};
use crate::hooks::{
    group_int_datum, runtime_ext_sift_mem_allocset_create as sift_mem_allocset_create,
    sift_agg_par_admit, sift_agg_par_dsm_block, sift_agg_par_dsm_size, sift_agg_par_engine_end,
    sift_agg_par_engine_make, sift_agg_par_launched, sift_agg_par_radix_parts,
    sift_agg_par_run_end, sift_agg_par_run_new, sift_agg_par_shape_fill,
    sift_agg_scaled_numeric_export as sift_agg_scaled_numeric, sift_arr_query_add,
    sift_col_numeric_key_fits, sift_col_rel, sift_dir_export, sift_hybrid_b_chunk,
    sift_hybrid_b_chunk_pages, sift_hybrid_b_emit, sift_hybrid_begin, sift_hybrid_set_batch_check,
    sift_hybrid_set_limit, sift_index_dir_export, sift_iter_begin, sift_iter_ranges,
    sift_mem_commit, sift_mem_raw_bytes, sift_par_get_bind, sift_par_init, sift_par_reinit,
    sift_par_set_bind, sift_par_worker_attach_custom, sift_plan_recheck, sift_rank_begin,
    sift_rank_feedback, sift_rank_next, sift_rank_ties, sift_shared_dir, sift_state_close,
    sift_state_open, sift_state_open_dir, sift_state_open_shared, sift_store_ops_require,
    sift_vis_fetch,
};
use crate::pg::externs::ReleaseBuffer;
use crate::plan::bridge::shells::hybrid_b_loop;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, fd_set, fd_set_batch, struct_size};
use crate::plan::host::externs::{
    ExecIndexBuildScanKeys, IndexGetRelation, deparse_expression, sift_ap_s1_cb,
};
use crate::plan::host::fields::*;
use crate::plan::node::direct::tuplestore_gettupleslot;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_col_am::preds::{SK_ISNULL, SK_SEARCHARRAY, SK_SEARCHNOTNULL, SK_SEARCHNULL};
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{
    BuildIndexInfo, CreateExprContext, GetMemoryChunkSpace, MemoryContextDelete,
    MemoryContextReset, PredicateLockRelation, TupleDescCopyEntry, clauselist_selectivity,
    cstring_to_text_with_len, dsa_free, dsa_get_address, dsm_find_mapping, get_hash_memory_limit,
    sift_agg_par_dsm_init, sift_agg_par_dsm_reinit, sift_rs_own, sift_rs_owned_drop,
    sift_vis_nblocks, table_slot_create, tuplestore_begin_heap, tuplestore_end,
    tuplestore_puttupleslot,
};
use sift_pg_base::abi::consts_shared::{SIFT_ARR_INT4, SIFT_ARR_TEXT};
unsafe extern "C" {
    pub fn dsa_allocate_extended(area: *mut sift_abi::PgDsaArea, sz: usize, fl: c_int) -> u64;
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
pub(crate) fn hybrid_fields(shell: *mut sift_abi::PgNode) -> HybridFields {
    unsafe { sift_ap_hybrid_fields(shell.cast()) }
}
pub fn handle(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    if a.action != 4 {
        return Ok(false);
    }
    let k = a.kind;
    let [p0, p1, p2, p3] = [a.state, a.input, a.context.cast(), a.output];
    match k {
        1 => {
            let hp = hybrid_fields(a.state.cast());
            let (rs_p, own_p) = (
                hp.rs.cast::<*mut sift_abi::PgNode>(),
                hp.rs_owned.cast::<*mut sift_abi::PgNode>(),
            );
            if !a.input.is_null() {
                let qcx = fd_ptr(a.context.cast_const().cast(), FD_ESTATE_ES_QUERY_CXT);
                let own = crate::plan::host::invoke::ptr_ptr_ptr_ptr(
                    sift_rs_own as *mut sift_abi::PgNode,
                    qcx,
                    p1.cast(),
                    p3.cast(),
                )?;
                unsafe {
                    *rs_p = a.input.cast();
                    *own_p = own;
                }
            } else {
                let cur = unsafe { *own_p };
                if !cur.is_null() {
                    unsafe {
                        pg_try_call(|| {
                            sift_rs_owned_drop(cur.cast());
                        })
                    }?;
                }
                unsafe {
                    *own_p = ptr::null_mut();
                    *rs_p = ptr::null_mut();
                }
            }
            Ok(true)
        }
        2 => {
            let hp = hybrid_fields(a.state.cast());
            let tsch = hp.tsch;
            let ops = unsafe {
                pg_try_call(|| {
                    (sift_store_ops_require((a.value) as u32, a.flags != 0))
                        .cast::<sift_abi::PgNode>()
                })
            }?;
            if a.flags != 0 {
                invoke::bool_u32_bool_ptr(
                    field_pointer(ops, FD_SIFTSTOREOPS_SCHEMA),
                    a.value,
                    1,
                    tsch.cast(),
                )?;
            }
            let af = if a.flags != 0 {
                field_pointer(tsch, FD_SIFTSTORESCHEMA_ATT_FIRST)
            } else {
                ptr::null_mut()
            };
            let rid = unsafe { pg_try_call(|| (IndexGetRelation((a.value) as u32, true)) as u64) }?;
            *a = crate::plan::host::operations::ApStarExec::default()
                .ptrs((ops.cast_mut(), af))
                .with_u(&[rid]);
            Ok(true)
        }
        3 => {
            let hp = hybrid_fields(a.state.cast());
            let ii =
                unsafe { pg_try_call(|| (BuildIndexInfo(p1.cast())).cast::<sift_abi::PgNode>()) }?;
            let hs = unsafe {
                pg_try_call(|| {
                    (table_slot_create(p2.cast(), ptr::null_mut())).cast::<sift_abi::PgNode>()
                })
            }?;
            unsafe {
                *hp.iinfo.cast::<*mut sift_abi::PgNode>() = ii;
                *hp.heapslot.cast::<*mut sift_abi::PgNode>() = hs;
            }
            let es = fd_ptr(a.state.cast_const().cast(), FD_PLANSTATE_STATE);
            let qcx = fd_ptr(es, FD_ESTATE_ES_QUERY_CXT);
            let ec1 = unsafe {
                pg_try_call(|| (CreateExprContext(es.cast())).cast::<sift_abi::PgNode>())
            }?;
            let ec2 = unsafe {
                pg_try_call(|| (CreateExprContext(es.cast())).cast::<sift_abi::PgNode>())
            }?;
            let mcx = unsafe {
                pg_try_call(|| {
                    (sift_mem_allocset_create(
                        qcx.cast(),
                        c"sift hybrid scan".as_ptr().cast_mut().cast(),
                    ))
                    .cast::<sift_abi::PgNode>()
                })
            }?;
            *a = crate::plan::host::operations::ApStarExec::default().ptrs((ec1, ec2, hs, mcx));
            Ok(true)
        }
        4 => {
            let (sk, rt, nk, nrt) = build_scan_keys(p0.cast(), p1.cast(), p2.cast(), true)?;
            *a = crate::plan::host::operations::ApStarExec::default()
                .ptrs((sk, rt))
                .with_u(&[
                    (nk as u32 as u64) | ((nrt as u32 as u64) << 32),
                    struct_size(SZ_SCANKEYDATA),
                ]);
            Ok(true)
        }
        5 => {
            let sk = if a.count != 0 {
                let rki = u2p((p1 as usize as u64) + a.value * struct_size(SZ_INDEXRUNTIMEKEYINFO));
                field_pointer(rki, FD_INDEXRUNTIMEKEYINFO_SCAN_KEY)
            } else {
                u2p((p1 as usize as u64) + a.value * struct_size(SZ_SCANKEYDATA))
            };
            let fl = fd_get(sk, FD_SCANKEYDATA_SK_FLAGS);
            let att = fd_get(sk, FD_SCANKEYDATA_SK_ATTNO);
            let sub = fd_get(sk, FD_SCANKEYDATA_SK_SUBTYPE);
            let arg = fd_get(sk, FD_SCANKEYDATA_SK_ARGUMENT);
            let flags = fl as u32;
            let sz = if flags & (SK_SEARCHARRAY | SK_ISNULL) == SK_SEARCHARRAY {
                pg::array_info(arg)?.count as u64
            } else {
                0
            };
            let ix = a.context;
            let ty = if !ix.is_null() {
                let relation_attr = inspect::relation_attr(ix.cast_const().cast(), att as i64);
                relation_attr.ty as u32
            } else {
                0
            };
            let ex = if ix.is_null()
                || flags & (SK_ISNULL | SK_SEARCHNULL | SK_SEARCHNOTNULL | SK_SEARCHARRAY) != 0
            {
                true
            } else if ty == 1700 {
                let cr = unsafe {
                    pg_try_call(|| (sift_col_rel(p2.cast())).cast::<sift_abi::PgNode>())
                }?;
                let first = arr_rw(field_pointer(cr, FD_SIFTCOLREL_FIRST), 4, att, false, 1);
                let cols = fd_get(
                    field_pointer(cr, FD_SIFTCOLREL_SCHEMA),
                    FD_SIFTCOLSCHEMA_COLS,
                );
                let sc = fd_get(
                    u2p(cols + first * struct_size(SZ_SIFTCOLDEF)),
                    FD_SIFTCOLDEF_SCALE,
                );
                unsafe {
                    pg_try_call(|| u64::from(sift_col_numeric_key_fits(sc as i32, arg as usize)))
                }? != 0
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
            *a = crate::plan::host::operations::ApStarExec::default().with_u(&[
                u64::from(flags),
                sz,
                u64::from(ex),
            ]);
            Ok(true)
        }
        6 => {
            let cr =
                unsafe { pg_try_call(|| (sift_col_rel(p1.cast())).cast::<sift_abi::PgNode>()) }?;
            let sc = field_pointer(cr, FD_SIFTCOLREL_SCHEMA);
            let d = u2p(fd_get(sc, FD_SIFTCOLSCHEMA_COLS) + a.value * struct_size(SZ_SIFTCOLDEF));
            let fl = fd_get(d, FD_SIFTCOLDEF_FLAGS);
            let ty = fd_get(d, FD_SIFTCOLDEF_TYPE);
            let scale = fd_get(d, FD_SIFTCOLDEF_SCALE);
            let lanes = fd_get(d, FD_SIFTCOLDEF_LANES);
            let arrlen_h = ty == 19 && lanes == 3 && (fl & 0x0004) == 0;
            let num_ok = if a.flags == 1700 && ty == 7 && lanes <= 1 {
                let relid = fd_get(a.input.cast_const().cast(), FD_RELATIONDATA_RD_ID);
                let ops = unsafe {
                    pg_try_call(|| {
                        (sift_store_ops_require((relid) as u32, false)).cast::<sift_abi::PgNode>()
                    })
                }?;
                let hy = field_pointer(ops, FD_SIFTSTOREOPS_HYBRID);
                fd_get(hy, FD_SIFTHYBRIDOPS_NUMERIC_KEYS) != 0
            } else {
                false
            };
            *a = crate::plan::host::operations::ApStarExec::default().with_u(&[
                (fl & 0xFFFF) | (u64::from(arrlen_h) << 16) | (u64::from(num_ok) << 17),
                scale,
            ]);
            Ok(true)
        }
        7 => {
            let ty = a.value;
            let eff_ty = if ty == 1043 { 25 } else { ty };
            unsafe {
                pg_try_call(|| {
                    key_value(eff_ty as u32, -1, a.flags as usize, p1.cast());
                })
            }?;
            if ty == 25 || ty == 1043 {
                let cv = unsafe { &mut *a.input.cast::<ApColValue>() };
                let dst = pg::context_alloc(a.context.cast(), u64::from(cv.len.max(1)))?;
                unsafe {
                    sift_pg_base::guard::copy_opt(
                        cv.v as usize as *const u8,
                        dst.cast::<u8>(),
                        cv.len as usize,
                    )
                };
                cv.v = (dst) as usize as u64;
            }
            Ok(true)
        }
        8 if a.value != 0 => {
            if a.value == 1 {
                let (mut val, mut nu) = (0u64, false);
                if unsafe {
                    pg_try_call(|| {
                        u64::from(array_iterate(
                            p1.cast(),
                            (&raw mut val).cast(),
                            (&raw mut nu).cast(),
                        ))
                    })
                }? == 0
                {
                    a.action = 0;
                } else if nu {
                    fd_set(a.context.cast(), FD_SIFTARRQUERY_HAS_NULL, 1);
                    *a = crate::plan::host::operations::ApStarExec::default().with_u(&[1]);
                } else {
                    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(a.slot.cast()) };
                    let kd = fd_get(a.context.cast_const().cast(), FD_SIFTARRQUERY_KIND);
                    let added = if kd == u64::from(SIFT_ARR_TEXT) {
                        let ta = pg::packed_bytes(val)?;
                        crate::plan::host::invoke::bool_ptr_ptr_int_i64_ptr(
                            sift_arr_query_add as *mut sift_abi::PgNode,
                            p2.cast(),
                            ta.data,
                            ta.len,
                            0,
                            p3.cast(),
                        )?
                    } else {
                        let iv = if kd == u64::from(SIFT_ARR_INT4) {
                            val as i32 as i64
                        } else {
                            val as i64
                        };
                        crate::plan::host::invoke::bool_ptr_ptr_int_i64_ptr(
                            sift_arr_query_add as *mut sift_abi::PgNode,
                            p2.cast(),
                            ptr::null_mut(),
                            0,
                            iv as u64,
                            p3.cast(),
                        )?
                    };
                    a.action = 1;
                    a.value = u64::from(added == 0);
                }
            } else {
                unsafe {
                    pg_try_call(|| {
                        array_free_iterator(p1.cast());
                    })
                }?;
                let base = a.context;
                let n = fd_get(base.cast_const().cast(), FD_SIFTARRQUERY_N);
                let hn = fd_get(base.cast_const().cast(), FD_SIFTARRQUERY_HAS_NULL);
                if a.flags == 0 && n > 0 {
                    let seen = pg::context_zero(a.output.cast(), n * 4)?;
                    fd_set_ptr(a.context.cast(), FD_SIFTARRQUERY_SEEN, seen);
                }
                *a = crate::plan::host::operations::ApStarExec::default().with_u(&[
                    n,
                    hn,
                    struct_size(SZ_SIFTARRQUERY),
                ]);
            }
            Ok(true)
        }
        9 if a.value == 0 => {
            let cx = hybrid_context(c"sift hybrid bound selectivity")?;
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
            let mk = |id: u64| -> Result<*mut sift_abi::PgNode, SiftError> {
                pg::make_or_copy(id, ptr::null_mut())
            };
            let q = mk(1)?; // Query
            let glob = mk(39)?; // PlannerGlobal
            let r = mk(35)?; // PlannerInfo
            let jd = mk(40)?; // JoinDomain
            let rte = mk(2)?; // RangeTblEntry
            let jds = pg::list1(jd)?;
            let es = field_pointer(a.state, FD_PLANSTATE_STATE);
            let bp = fd_get(es.cast_const().cast(), FD_ESTATE_ES_PARAM_LIST_INFO);
            fd_set(glob, FD_PLANNERGLOBAL_BOUNDPARAMS, bp);
            fd_set(q, FD_QUERY_COMMANDTYPE, 1); // CMD_SELECT
            fd_set_batch(
                r,
                [
                    (FD_PLANNERINFO_PARSE, (q) as usize as u64),
                    (FD_PLANNERINFO_GLOB, (glob) as usize as u64),
                    (FD_PLANNERINFO_QUERY_LEVEL, 1),
                    (FD_PLANNERINFO_PLANNER_CXT, (cx) as usize as u64),
                ],
            );
            fd_set(r, FD_PLANNERINFO_WT_PARAM_ID, (-1i64) as u64);
            fd_set_ptr(r, FD_PLANNERINFO_JOIN_DOMAINS, jds);
            let relid = fd_get(a.input.cast_const().cast(), FD_RELATIONDATA_RD_ID);
            fd_set(rte, FD_RANGETBLENTRY_RTEKIND, 0);
            fd_set(rte, FD_RANGETBLENTRY_RELID, relid);
            fd_set(rte, FD_RANGETBLENTRY_RELKIND, u64::from(b'r'));
            fd_set(rte, FD_RANGETBLENTRY_RELLOCKMODE, 1);
            fd_set(rte, FD_RANGETBLENTRY_INFROMCL, 1);
            let rtbl = pg::list1(rte)?;
            fd_set_ptr(q, FD_QUERY_RTABLE, rtbl);
            unsafe {
                pg_try_call(|| {
                    (addRTEPermissionInfo((fd_addr(q, FD_QUERY_RTEPERMINFOS)).cast(), rte.cast()))
                        .cast::<sift_abi::PgNode>()
                })
            }?;
            unsafe {
                pg_try_call(|| {
                    setup_simple_rel_arrays(r.cast());
                })
            }?;
            unsafe {
                pg_try_call(|| {
                    (build_simple_rel(r.cast(), (1) as i32, ptr::null_mut()))
                        .cast::<sift_abi::PgNode>()
                })
            }?;
            let cl_cp = pg::make_or_copy(0, a.context.cast())?;
            let est = unsafe {
                pg_try_call(|| {
                    (estimate_expression_value(r.cast(), cl_cp.cast())).cast::<sift_abi::PgNode>()
                })
            }?;
            let sel = f64::from_bits(unsafe {
                pg_try_call(|| {
                    (clauselist_selectivity(
                        r.cast(),
                        est.cast(),
                        (1) as i32,
                        (0) as i32,
                        ptr::null_mut(),
                    ))
                    .to_bits()
                })
            }?);
            drop(_mcxt);
            unsafe {
                pg_try_call(|| {
                    MemoryContextDelete(cx.cast());
                })
            }?;
            a.rows = sel;
            Ok(true)
        }
        9 if a.value == 1 => {
            let hp = hybrid_fields(a.state.cast());
            let par = hp.par;
            let es = fd_ptr(a.state.cast_const().cast(), FD_PLANSTATE_STATE);
            let dsa = fd_ptr(es, FD_ESTATE_ES_QUERY_DSA);
            if a.flags == 3 {
                fd_set_ptr(par.cast(), FD_SIFTPAR_SH, p2);
                fd_set_ptr(par.cast(), FD_SIFTPAR_AREA, dsa);
            } else {
                let sbp = hp.sb_pages;
                let nblk = unsafe { pg_try_call(|| (sift_vis_nblocks(p3.cast())) as u64) }?;
                let nsb = (nblk + sbp - 1) / sbp;
                let tmp = hybrid_context(c"sift hybrid par dir")?;
                let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(tmp.cast()) };
                let ist = crate::plan::host::invoke::ptr_ptr_ptr(
                    sift_state_open as *mut sift_abi::PgNode,
                    a.slot.cast(),
                    tmp,
                )?;
                let mut len: usize = 0;
                let dir = fd_ptr(ist, FD_SIFTINDEXSTATE_DIR);
                let blob = crate::plan::host::invoke::ptr_ptr_ptr(
                    sift_dir_export as *mut sift_abi::PgNode,
                    dir,
                    (&raw mut len).cast(),
                )?;
                let sh_p = if a.flags == 2 {
                    fd_ptr(par.cast_const().cast(), FD_SIFTPAR_SH)
                } else {
                    p2.cast()
                };
                fd_set_ptr(par.cast(), FD_SIFTPAR_SH, sh_p);
                fd_set_ptr(par.cast(), FD_SIFTPAR_AREA, dsa);
                let nw = fd_get(a.input.cast_const().cast(), FD_PARALLELCONTEXT_NWORKERS);
                if a.flags == 2 {
                    unsafe {
                        pg_try_call(|| {
                            sift_par_reinit(sh_p.cast(), dsa.cast(), (nw) as i32, (nsb) as u32);
                        })
                    }?;
                } else {
                    unsafe {
                        pg_try_call(|| {
                            sift_par_init(sh_p.cast(), (nw) as i32, (nsb) as u32);
                        })
                    }?;
                }
                unsafe {
                    pg_try_call(|| {
                        sift_par_set_bind(
                            sh_p.cast(),
                            dsa.cast(),
                            blob.cast(),
                            (len as u64) as usize,
                        );
                    })
                }?;
                unsafe {
                    pg_try_call(|| {
                        sift_state_close(ist.cast());
                    })
                }?;
                drop(_mcxt);
                unsafe {
                    pg_try_call(|| {
                        MemoryContextDelete(tmp.cast());
                    })
                }?;
            }
            Ok(true)
        }
        9 if a.value == 2 && a.flags != 0 => {
            let es = fd_ptr(a.state.cast_const().cast(), FD_PLANSTATE_STATE);
            let dsa = fd_ptr(es, FD_ESTATE_ES_QUERY_DSA);
            if a.flags == 1 {
                if a.count != 0 && !dsa.is_null() {
                    unsafe {
                        pg_try_call(|| {
                            dsa_free(dsa.cast(), a.count as u64);
                        })
                    }?;
                }
            } else {
                a.state = if a.count != 0 && !dsa.is_null() {
                    (unsafe {
                        pg_try_call(|| {
                            (dsa_get_address(dsa.cast(), a.count)).cast::<sift_abi::PgNode>()
                        })
                    }?)
                    .cast()
                } else {
                    ptr::null_mut()
                };
            }
            Ok(true)
        }
        9 if a.value == 3 => {
            let hp = hybrid_fields(a.state.cast());
            let (owner, eng) = (hp.owner, hp.eng);
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(a.slot.cast()) };
            crate::plan::host::invoke::void_ptr_ptr_ptr(
                sift_agg_par_launched as *mut sift_abi::PgNode,
                owner.cast(),
                a.slot.cast(),
                fd_addr(a.input.cast(), FD_SIFTAGGPARDSMHDR_MEM_BUDGET),
            )?;
            let mut run = a.output;
            if run.is_null() {
                let ec = field_pointer(a.state, FD_PLANSTATE_PS_EXPRCONTEXT);
                let ptm = fd_ptr(ec.cast_const().cast(), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
                let es = field_pointer(a.state, FD_PLANSTATE_STATE);
                let snap = fd_ptr(es.cast_const().cast(), FD_ESTATE_ES_SNAPSHOT);
                crate::plan::host::invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr(
                    sift_agg_par_engine_make as *mut sift_abi::PgNode,
                    eng.cast(),
                    a.plan.cast(),
                    a.slot.cast(),
                    ptm,
                    a.keys.cast(),
                    p1.cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    snap,
                )?;
                fd_set_ptr(eng.cast(), FD_SIFTAGGPARENGINE_SCAN_MORSEL, s1_cb(27));
                fd_set(eng.cast(), FD_SIFTAGGPARENGINE_SCAN_UNMATCHED, 0);
                run = (crate::plan::host::invoke::ptr_ptr_ptr_ptr(
                    sift_agg_par_run_new as *mut sift_abi::PgNode,
                    p1.cast(),
                    eng.cast(),
                    ptr::null_mut(),
                )?)
                .cast();
            }
            a.output = run;
            Ok(false)
        }
        _ => return tail::handle_part(a),
    }
}
pub(crate) fn build_scan_keys(
    p0: *mut sift_abi::PgNode,
    p1: *mut sift_abi::PgNode,
    p2: *mut sift_abi::PgNode,
    arrays: bool,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode, c_int, c_int), SiftError> {
    let (mut sk, mut rt, mut ak) = (
        ptr::null_mut::<sift_abi::PgNode>(),
        ptr::null_mut::<sift_abi::PgNode>(),
        ptr::null_mut::<sift_abi::PgNode>(),
    );
    let (mut nk, mut nrt, mut na): (c_int, c_int, c_int) = (0, 0, 0);
    unsafe {
        pg_try_call(|| {
            ExecIndexBuildScanKeys(
                p0.cast(),
                p1.cast(),
                p2.cast(),
                false,
                (&raw mut sk).cast(),
                (&raw mut nk).cast(),
                (&raw mut rt).cast(),
                (&raw mut nrt).cast(),
                if arrays {
                    (&raw mut ak).cast()
                } else {
                    ptr::null_mut()
                },
                if arrays {
                    (&raw mut na).cast()
                } else {
                    ptr::null_mut()
                },
            );
        })
    }?;
    Ok((sk.cast(), rt.cast(), nk, nrt))
}
fn hybrid_context(name: &core::ffi::CStr) -> Result<*mut sift_abi::PgNode, SiftError> {
    let context = snapshot::planner_settings().current_context;
    Ok(unsafe {
        pg_try_call(|| {
            (sift_mem_allocset_create(context.cast(), name.as_ptr().cast_mut().cast()))
                .cast::<sift_abi::PgNode>()
        })
    }?)
}
pub fn s1_cb(idx: u32) -> *mut sift_abi::PgNode {
    unsafe { sift_ap_s1_cb(idx) }
}
pub fn typealign(al: usize, len: usize) -> usize {
    (len + al - 1) & !(al - 1)
}
