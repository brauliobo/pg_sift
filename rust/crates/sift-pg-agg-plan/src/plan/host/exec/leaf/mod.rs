use crate::plan::host::client::{field_pointer, list_node, read};
use crate::plan::host::inlines;
use crate::plan::host::operations;
use sift_pg_base::pg::pg_try_call;
pub(crate) mod lazy;
use super::p2u;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, node_tags, struct_size};
use crate::plan::host::client::{fd_ptr, fd_set_ptr};
use crate::plan::host::fields::*;
use crate::plan::host::{inspect, invoke, pg};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_host::SiftError;
#[repr(C, align(16))]
#[derive(Debug)]
pub struct ApStrView2 {
    len: u32,
    prefix: [u8; 4],
    u: u64,
}
#[inline]
pub fn strview_bytes(sv: &ApStrView2) -> *const sift_abi::PgNode {
    if sv.len <= 12 {
        sv.prefix.as_ptr().cast()
    } else {
        crate::pg::u64_const::<sift_abi::PgNode>(sv.u)
    }
}
use crate::hooks::sift_agg_exec_detach_bypassed;
use crate::plan::host::externs::{
    CreateStandaloneExprContext, ExecInitQual, ScanKeyInit, index_getnext_slot, index_rescan,
};
use crate::plan::node::datum::sift_agg_result_put;
use crate::plan::order::bsort_cursor::{
    sift_bsort_begin_raw, sift_bsort_begin_tuple, sift_bsort_next_raw,
};
use crate::plan::pb::misc::sift_agg_cut_of;
use crate::plan::scope::route_plan::sift_agg_route_keys;
use crate::plan::scope::scan_shell::sift_star_put_cell;
use sift_pg_agg_abi::externs::{
    ActiveSnapshotSet, BufFileClose, BufFileCreateTemp, BufFileReadExact, BufFileSeek, BufFileTell,
    BufFileWrite, CreateExprContext, ExecDropSingleTupleTableSlot, FreeExprContext,
    FunctionCall2Coll, GetActiveSnapshot, MemoryContextDelete, RelationGetNumberOfBlocksInFork,
    TupleDescInitEntry, TupleDescInitEntryCollation, check_enable_rls, cstring_to_text_with_len,
    fmgr_info_cxt, index_close, index_endscan, table_slot_create, try_index_open,
};
unsafe extern "C" {
    pub fn CreateTupleDescCopy(td: *mut sift_abi::PgTupleDesc) -> *mut sift_abi::PgTupleDesc;
    pub fn ExecTypeFromTL(tl: *mut c_void) -> *mut c_void;
    pub fn ExecBuildProjectionInfo(
        tl: *mut c_void,
        ec: *mut c_void,
        sl: *mut sift_abi::HostSlot,
        ps: *mut c_void,
        td: *mut c_void,
    ) -> *mut c_void;
    pub fn ReScanExprContext(ec: *mut c_void);
    pub fn RelationGetIndexExpressions(rel: *mut c_void) -> *mut c_void;
    pub fn RelationGetIndexPredicate(rel: *mut c_void) -> *mut c_void;
    pub fn PrepareSortSupportFromOrderingOp(op: u32, ssup: *mut c_void);
    pub fn getRTEPermissionInfo(list: *mut c_void, rte: *mut c_void) -> *mut c_void;
}
pub fn star_build(a: &mut crate::plan::host::operations::ApStarBuild) -> Result<bool, SiftError> {
    let sub = a.action;
    let ga = a.context;
    match sub {
        1 if a.kind == 0 => {
            let cx = fd_ptr(ga.cast_const().cast(), FD_AGGGENAGG_CX);
            let bv = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_TBYVAL);
            let tl = fd_get(ga.cast_const().cast(), FD_AGGGENAGG_TLEN);
            let ptm = fd_ptr(cx, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
            let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(ptm.cast()) };
            let cp = pg::copy_datum(a.final_fn, bv as i64, tl as i64)?;
            a.action = cp;
            Ok(true)
        }
        5 if a.kind < 0 => {
            a.action = fd_get(a.aggregate.cast_const().cast(), FD_SIFTAGGGROUP_NSETS);
            Ok(true)
        }
        6 if a.kind == 1 => {
            let as_p = pg::make_or_copy(41, ptr::null_mut())?;
            fd_set_ptr(as_p, FD_AGGSTATE_TMPCONTEXT, a.aggregate);
            a.aggregate = as_p.cast();
            Ok(true)
        }
        6 if a.kind == 2 => {
            a.action = crate::plan::host::invoke::cut_ptr(
                sift_agg_cut_of as *mut sift_abi::PgNode,
                a.aggregate.cast(),
            )?;
            Ok(true)
        }
        6 if a.kind == 3 => {
            let st = a.aggregate;
            let is_cs = node_tags(st.cast_const().cast(), false).2 == 35; // CustomScanState
            if !is_cs {
                a.action = 0;
                return Ok(true);
            }
            let pl = fd_ptr(st.cast_const().cast(), FD_PLANSTATE_PLAN);
            let has_sp = ((inspect::method_flags(pl) >> 2) & 1) != 0;
            let sp = fd_ptr(st.cast_const().cast(), FD_SIFTAGGSTATE_SPEC);
            let nsrc = fd_get(st.cast_const().cast(), FD_SIFTAGGSTATE_NSOURCES);
            let srcs = fd_ptr(st.cast_const().cast(), FD_SIFTAGGSTATE_SOURCES);
            if !has_sp
                || sp.is_null()
                || (fd_get(sp, FD_SIFTAGGSPEC_NORD) as i64) <= 0
                || nsrc != 1
                || srcs.is_null()
            {
                a.action = 0;
                return Ok(true);
            }
            let ops = fd_ptr(srcs, FD_SIFTAGGSCANSRC_OPS);
            let pa = fd_ptr(ops, FD_SIFTSTOREOPS_PREAGG);
            let kc = fd_ptr(pa, FD_SIFTPREAGGOPS_KEEPS_CUBES);
            if kc.is_null() {
                a.action = 0;
                return Ok(true);
            }
            let rid = fd_get(sp, FD_SIFTAGGSPEC_RELID);
            let it = fd_get(sp, FD_SIFTAGGSPEC_IS_TABLE);
            a.action = invoke::bool_u32_bool(kc, rid, it)?;
            Ok(true)
        }
        _ => {
            let _ = sift_agg_cut_of as *const sift_abi::PgNode;
            Ok(false)
        }
    }
}
pub fn star_exec(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    let sub = a.action;
    let [p0, p1, p2, p3] = [a.state, a.input, a.context.cast(), a.output];
    match sub {
        0 => {
            match a.kind {
                0 => {
                    a.state = (unsafe {
                        pg_try_call(|| (BufFileCreateTemp(false)).cast::<sift_abi::PgNode>())
                    }?)
                    .cast()
                }
                1 => {
                    unsafe {
                        pg_try_call(|| {
                            BufFileClose(p0.cast());
                        })
                    }?;
                }
                2 => {
                    let (mut fn_, mut off): (c_int, i64) = (0, 0);
                    unsafe {
                        pg_try_call(|| {
                            BufFileTell(p0.cast(), (&raw mut fn_).cast(), (&raw mut off).cast());
                        })
                    }?;
                    *a = crate::plan::host::operations::ApStarExec::default()
                        .with_u(&[fn_ as u32 as u64, off as u64]);
                }
                3 => {
                    a.action = u64::from(
                        unsafe {
                            pg_try_call(|| {
                                (BufFileSeek(
                                    p0.cast(),
                                    (a.value) as i32,
                                    (a.flags) as i64,
                                    (0) as i32,
                                )) as i64 as u64
                            })
                        }? != 0,
                    )
                }
                4 => {
                    unsafe {
                        pg_try_call(|| {
                            BufFileWrite(p0.cast(), p1.cast(), (a.flags) as usize);
                        })
                    }?;
                }
                _ => {
                    unsafe {
                        pg_try_call(|| {
                            BufFileReadExact(p0.cast(), p1.cast(), (a.flags) as usize);
                        })
                    }?;
                }
            }
            Ok(true)
        }
        1 if a.kind != 11 && a.kind != 14 => {
            match a.kind {
                0 => {
                    unsafe {
                        pg_try_call(|| {
                            TupleDescInitEntryCollation(
                                p0.cast(),
                                (a.value) as i16,
                                (a.flags) as u32,
                            );
                        })
                    }?;
                }
                1 => {
                    a.state = (unsafe {
                        pg_try_call(|| (CreateTupleDescCopy(p0.cast())).cast::<sift_abi::PgNode>())
                    }?)
                    .cast()
                }
                2 => {
                    a.state = (unsafe {
                        pg_try_call(|| (ExecTypeFromTL(p0.cast())).cast::<sift_abi::PgNode>())
                    }?)
                    .cast()
                }
                3 => {
                    let td = fd_ptr(
                        a.slot.cast_const().cast(),
                        FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR,
                    );
                    a.state = (unsafe {
                        pg_try_call(|| {
                            (ExecBuildProjectionInfo(
                                p0.cast(),
                                p1.cast(),
                                p2.cast(),
                                p3.cast(),
                                td.cast(),
                            ))
                            .cast::<sift_abi::PgNode>()
                        })
                    }?)
                    .cast();
                }
                4 => {
                    a.state = (unsafe {
                        pg_try_call(|| (CreateStandaloneExprContext()).cast::<sift_abi::PgNode>())
                    }?)
                    .cast()
                }
                5 => {
                    unsafe {
                        pg_try_call(|| {
                            ReScanExprContext(p0.cast());
                        })
                    }?;
                }
                6 => {
                    unsafe {
                        pg_try_call(|| {
                            FreeExprContext(p0.cast(), true);
                        })
                    }?;
                }
                7 => {
                    let ea = pg::eval_switch(a.state.cast(), a.input.cast())?;
                    a.action = ea.value;
                    a.value = ea.is_null;
                }
                8 => {
                    let fi = pg::context_zero(a.state.cast(), struct_size(SZ_FMGRINFO))?;
                    unsafe {
                        pg_try_call(|| {
                            fmgr_info_cxt((a.value) as u32, fi.cast(), p0.cast());
                        })
                    }?;
                    a.state = fi.cast();
                }
                9 => {
                    unsafe {
                        pg_try_call(|| {
                            TupleDescInitEntry(
                                p0.cast(),
                                (a.value) as i16,
                                p1.cast(),
                                (a.flags) as u32,
                                (a.index as u64) as i32,
                                (0) as i32,
                            );
                        })
                    }?;
                }
                10 => {
                    a.action = u64::from(
                        unsafe {
                            pg_try_call(|| {
                                (FunctionCall2Coll(p0.cast(), (a.value) as u32, a.flags, a.count))
                                    as u64
                            })
                        }? != 0,
                    )
                }
                12 => {
                    let mut raw: *const u8 = ptr::null();
                    let mut len: u32 = 0;
                    a.action = unsafe {
                        pg_try_call(|| {
                            u64::from(sift_bsort_next_raw(
                                p0.cast(),
                                (&raw mut raw).cast(),
                                (&raw mut len).cast(),
                            ))
                        })
                    }?;
                    a.state = raw.cast_mut();
                }
                13 => {
                    invoke::void_ptr_u32_u64_i64(
                        a.state.cast(),
                        p1.cast(),
                        a.value,
                        a.flags,
                        a.index as u64,
                    )?;
                }
                15 => {
                    let base = a.context;
                    let rcx = fd_ptr(base.cast_const().cast(), FD_SIFTAGGPGEXPR_RESULT_CX);
                    let ec = fd_ptr(base.cast_const().cast(), FD_SIFTAGGPGEXPR_ECONTEXT);
                    let cx = if !rcx.is_null() {
                        rcx
                    } else {
                        fd_ptr(ec, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY)
                    };
                    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
                    unsafe {
                        pg_try_call(|| {
                            sift_agg_result_put(
                                a.value as u32,
                                p0.cast(),
                                a.flags as u16,
                                a.count as usize,
                            );
                        })
                    }?;
                }
                16 => {
                    a.state = (unsafe {
                        pg_try_call(|| {
                            (sift_bsort_begin_tuple(
                                p0.cast(),
                                p1.cast(),
                                ((a.index & 0xFFFF) as u64) as i32,
                                p2.cast(),
                                p3.cast(),
                                a.slot.cast(),
                                a.plan.cast(),
                                (a.index >> 16) as u64,
                                ((-1i64) as u64) as i64,
                                false,
                            ))
                            .cast::<sift_abi::PgNode>()
                        })
                    }?)
                    .cast()
                }
                _ => {
                    a.state = (crate::plan::host::invoke::ptr_ptr_u64_i64_bool_bool_ptr_ptr(
                        sift_bsort_begin_raw as *mut sift_abi::PgNode,
                        p0.cast(),
                        a.value,
                        (-1i64) as u64,
                        0,
                        1,
                        p1.cast(),
                        p2.cast(),
                    )?)
                    .cast()
                }
            }
            Ok(true)
        }
        _ => return scan_shapes(a),
    }
}
pub fn scan_shapes(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    let sub = a.action;
    let [p0, _, p2, p3] = [a.state, a.input, a.context.cast(), a.output];
    match sub {
        2 => {
            match a.kind {
                0 => {
                    let ps = a.state;
                    let pl = if !ps.is_null() {
                        fd_ptr(ps.cast_const().cast(), FD_PLANSTATE_PLAN)
                    } else {
                        core::ptr::null_mut()
                    };
                    let kind: u64 = if ps.is_null()
                        || fd_get(ps.cast_const().cast(), FD_PLANSTATE_INITPLAN) != 0
                        || !fd_ptr(ps.cast_const().cast(), FD_PLANSTATE_SUBPLAN).is_null()
                        || fd_get(pl, FD_PLAN_INITPLAN) != 0
                    {
                        0
                    } else {
                        match node_tags(ps.cast_const().cast(), false).2 {
                            40 => 1,
                            36 => 2,
                            39 => 3,
                            37 => 4,
                            _ => 0,
                        }
                    };
                    if kind == 0 {
                        a.action = 0;
                        return Ok(true);
                    }
                    let heap = field_pointer(ps, FD_SCANSTATE_SS_CURRENTRELATION);
                    let scanrelid = fd_get(pl, FD_SCAN_SCANRELID);
                    let es = field_pointer(ps, FD_PLANSTATE_STATE);
                    let rte = if !heap.is_null() {
                        let rtbl = field_pointer(es, FD_ESTATE_ES_RANGE_TABLE);
                        list_node(rtbl.cast(), scanrelid as i64 - 1)
                    } else {
                        ptr::null_mut()
                    };
                    let vo = if !rte.is_null()
                        && fd_get(rte.cast(), FD_RANGETBLENTRY_PERMINFOINDEX) > 0
                    {
                        let perms = fd_ptr(es.cast_const().cast(), FD_ESTATE_ES_RTEPERMINFOS);
                        let pi = unsafe {
                            pg_try_call(|| {
                                (getRTEPermissionInfo(perms.cast(), rte.cast()))
                                    .cast::<sift_abi::PgNode>()
                            })
                        }?;
                        fd_get(pi, FD_RTEPERMISSIONINFO_CHECKASUSER)
                    } else {
                        0
                    };
                    let relid = if !heap.is_null() {
                        fd_get(heap.cast_const().cast(), FD_RELATIONDATA_RD_ID)
                    } else {
                        0
                    };
                    let bad = heap.is_null()
                        || read::rte_kind(rte) != 0
                        || fd_get(rte.cast(), FD_RANGETBLENTRY_SECURITY_BARRIER) != 0
                        || !fd_ptr(rte.cast(), FD_RANGETBLENTRY_SECURITYQUALS).is_null()
                        || unsafe {
                            pg_try_call(|| {
                                (check_enable_rls((relid) as u32, (vo) as u32, true)) as i64 as u64
                            })
                        }? == 2
                        || (vo != 0
                            && unsafe {
                                pg_try_call(|| {
                                    (check_enable_rls((relid) as u32, (0) as u32, true)) as i64
                                        as u64
                                })
                            }? == 2);
                    if bad {
                        a.action = 0;
                    } else {
                        let td = field_pointer(heap, FD_RELATIONDATA_RD_ATT);
                        let tl = field_pointer(pl, FD_PLAN_TARGETLIST);
                        *a = crate::plan::host::operations::ApStarExec::default()
                            .ptrs((heap, td, tl))
                            .with_u(&[kind | (scanrelid << 8) | (((-7i32) as u32 as u64) << 32)]);
                    }
                }
                1 => {
                    if p0.is_null()
                        || fd_get(a.state.cast_const().cast(), FD_PLANSTATE_INITPLAN) != 0
                        || !fd_ptr(a.state.cast_const().cast(), FD_PLANSTATE_SUBPLAN).is_null()
                    {
                        a.action = 0;
                    } else {
                        match node_tags(a.state.cast_const().cast(), false).2 {
                            38 => {
                                *a = crate::plan::host::operations::ApStarExec::default()
                                    .ptrs((field_pointer(
                                        a.state,
                                        FD_BITMAPINDEXSCANSTATE_BISS_RELATIONDESC,
                                    ),))
                                    .with_u(&[1])
                            }
                            tag @ (49 | 50) => {
                                let (kind, p_fd, n_fd) = if tag == 49 {
                                    (2, FD_BITMAPANDSTATE_BITMAPPLANS, FD_BITMAPANDSTATE_NPLANS)
                                } else {
                                    (3, FD_BITMAPORSTATE_BITMAPPLANS, FD_BITMAPORSTATE_NPLANS)
                                };
                                *a = crate::plan::host::operations::ApStarExec::default()
                                    .ptrs((field_pointer(a.state, p_fd),))
                                    .with_u(&[kind, fd_get(a.state.cast_const().cast(), n_fd)])
                            }
                            _ => a.action = 0,
                        }
                    }
                }
                2 => {
                    let ix = a.state;
                    let rrel = fd_ptr(ix.cast_const().cast(), FD_RELATIONDATA_RD_REL);
                    let rix = fd_ptr(ix.cast_const().cast(), FD_RELATIONDATA_RD_INDEX);
                    let iopt = fd_ptr(ix.cast_const().cast(), FD_RELATIONDATA_RD_INDOPTION);
                    let icoll = fd_ptr(ix.cast_const().cast(), FD_RELATIONDATA_RD_INDCOLLATION);
                    let opf = fd_ptr(ix.cast_const().cast(), FD_RELATIONDATA_RD_OPFAMILY);
                    let am = fd_get(rrel, FD_FORMDATA_PG_CLASS_RELAM);
                    let tups = fd_get(rrel, FD_FORMDATA_PG_CLASS_RELTUPLES);
                    let nka = fd_get(rix, FD_FORMDATA_PG_INDEX_INDNKEYATTS);
                    let val = fd_get(rix, FD_FORMDATA_PG_INDEX_INDISVALID);
                    let rdy = fd_get(rix, FD_FORMDATA_PG_INDEX_INDISREADY);
                    let mut r1 = crate::plan::host::operations::ApScopeCatalog {
                        action: 1,
                        object: ix.cast(),
                        kind: 1,
                        ..Default::default()
                    };
                    operations::pg_scope_catalog(&mut r1)?;
                    let ex = unsafe {
                        pg_try_call(|| {
                            (RelationGetIndexExpressions(p0.cast())).cast::<sift_abi::PgNode>()
                        })
                    }?;
                    let pr = unsafe {
                        pg_try_call(|| {
                            (RelationGetIndexPredicate(p0.cast())).cast::<sift_abi::PgNode>()
                        })
                    }?;
                    let nblk = unsafe {
                        pg_try_call(|| {
                            (RelationGetNumberOfBlocksInFork(p0.cast(), (0) as i32)) as u64
                        })
                    }?;
                    *a = crate::plan::host::operations::ApStarExec::default()
                        .ptrs((r1.object, iopt, icoll, opf, ex))
                        .with_u(&[
                            (nka as u32 as u64)
                                | (u64::from(am == 403 && val != 0 && rdy != 0) << 32),
                            nblk,
                            u64::from(val != 0 && pr.is_null()),
                        ])
                        .with_d(&[f64::from(f32::from_bits(tups as u32))]);
                }
                3 => {
                    let ix = a.state;
                    let opf = arr_rw(
                        field_pointer(ix.cast_const().cast(), FD_RELATIONDATA_RD_OPFAMILY),
                        4,
                        a.value,
                        false,
                        0,
                    );
                    let opc = arr_rw(
                        field_pointer(ix.cast_const().cast(), FD_RELATIONDATA_RD_OPCINTYPE),
                        4,
                        a.value,
                        false,
                        0,
                    );
                    let oa = pg::family_member(opf, opc, a.flags, a.count as i64)?;
                    let mut opr = oa;
                    if opr == 0 {
                        let o2 = pg::family_member(opf, a.flags, a.flags, a.count as i64)?;
                        opr = o2;
                    }
                    if opr != 0 {
                        let oc = pg::operator_info(opr)?;
                        a.action = oc.function;
                    } else {
                        a.action = 0;
                    }
                }
                _ => {
                    let fs = a.state;
                    let (f_ix, ops) = if !fs.is_null() {
                        let i = fd_ptr(fs.cast_const().cast(), FD_SIFTAGGSCANSRC_INDEX);
                        let o = fd_ptr(fs.cast_const().cast(), FD_SIFTAGGSCANSRC_OPS);
                        (i, o)
                    } else {
                        (core::ptr::null_mut(), core::ptr::null_mut())
                    };
                    let sc = fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE);
                    let pm = fd_ptr(sc, FD_SIFTSCOPEOPS_PROBE_MEMBERS);
                    let sm = if !f_ix.is_null()
                        && !pm.is_null()
                        && unsafe { pg_try_call(|| u64::from(ActiveSnapshotSet())) }? != 0
                    {
                        unsafe {
                            pg_try_call(|| {
                                (try_index_open(
                                    a.value as u32,
                                    sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw(),
                                ))
                                .cast::<sift_abi::PgNode>()
                            })
                        }?
                    } else {
                        ptr::null_mut()
                    };
                    if sm.is_null() {
                        a.action = 0;
                        return Ok(true);
                    }
                    let mut kbuf = [0i64; 64];
                    let mut skeys: *mut i64 = ptr::null_mut();
                    let base = a.input;
                    let cty = fd_get(base.cast_const().cast(), FD_CONST_CONSTTYPE);
                    let cv = fd_get(base.cast_const().cast(), FD_CONST_CONSTVALUE);
                    let nk = unsafe {
                        pg_try_call(|| {
                            (sift_agg_route_keys(
                                (cty) as u32,
                                cv,
                                kbuf.as_mut_ptr().cast(),
                                (64) as i32,
                                (&raw mut skeys).cast(),
                            )) as i64 as u64
                        })
                    }? as i64;
                    let ok = if nk > 0 {
                        let snap = unsafe {
                            pg_try_call(|| {
                                if ActiveSnapshotSet() {
                                    (GetActiveSnapshot()).cast::<sift_abi::PgNode>()
                                } else {
                                    ptr::null_mut()
                                }
                            })
                        }?;
                        invoke::bool_ptr_ptr_int_ptr_ptr_int_ptr_int_ptr(
                            pm,
                            f_ix,
                            sm,
                            a.index as u64,
                            snap,
                            skeys.cast(),
                            nk as u64,
                            p2.cast(),
                            a.flags,
                            p3.cast(),
                        )? != 0
                    } else {
                        false
                    };
                    if ok {
                        inlines::pgstat_count_index_scan(sm)?;
                    }
                    unsafe {
                        pg_try_call(|| {
                            index_close(sm.cast(), 0);
                        })
                    }?;
                    if !skeys.is_null() && skeys != kbuf.as_mut_ptr() {
                        let _ = pg::free(skeys.cast())?;
                    }
                    a.action = u64::from(ok);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}
