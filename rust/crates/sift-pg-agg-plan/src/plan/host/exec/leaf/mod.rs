pub(crate) mod lazy;
#[cfg(feature = "host-pg")]
pub mod tail;
use super::p2u;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::{arr_rw, fd_addr, fd_get, node_tags, struct_size};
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
        sv.u as usize as *const sift_abi::PgNode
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
            let old = pg::switch(ptm);
            let cp = pg::copy_datum(a.final_fn, bv as i64, tl as i64)?;
            let _ = pg::switch(old);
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
            a.action =
                invoke::cut_ptr(sift_agg_cut_of as *mut sift_abi::PgNode, a.aggregate.cast())?;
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
                    a.state =
                        (invoke::ptr_bool(BufFileCreateTemp as *mut sift_abi::PgNode, 0)?).cast()
                }
                1 => {
                    invoke::void_ptr(BufFileClose as *mut sift_abi::PgNode, p0.cast())?;
                }
                2 => {
                    let (mut fn_, mut off): (c_int, i64) = (0, 0);
                    invoke::void_ptr_ptr_ptr(
                        BufFileTell as *mut sift_abi::PgNode,
                        p0.cast(),
                        (&raw mut fn_).cast(),
                        (&raw mut off).cast(),
                    )?;
                    *a = crate::plan::host::operations::ApStarExec::default()
                        .with_u(&[fn_ as u32 as u64, off as u64]);
                }
                3 => {
                    a.action = u64::from(
                        invoke::int_ptr_int_offset_int(
                            BufFileSeek as *mut sift_abi::PgNode,
                            p0.cast(),
                            a.value,
                            a.flags,
                            0,
                        )? != 0,
                    )
                }
                4 => {
                    invoke::void_ptr_ptr_size(
                        BufFileWrite as *mut sift_abi::PgNode,
                        p0.cast(),
                        p1.cast(),
                        a.flags,
                    )?;
                }
                _ => {
                    invoke::void_ptr_ptr_size(
                        BufFileReadExact as *mut sift_abi::PgNode,
                        p0.cast(),
                        p1.cast(),
                        a.flags,
                    )?;
                }
            }
            Ok(true)
        }
        1 if a.kind != 11 && a.kind != 14 => {
            match a.kind {
                0 => {
                    invoke::void_ptr_i16_u32(
                        TupleDescInitEntryCollation as *mut sift_abi::PgNode,
                        p0.cast(),
                        a.value,
                        a.flags,
                    )?;
                }
                1 => {
                    a.state =
                        (invoke::ptr_ptr(CreateTupleDescCopy as *mut sift_abi::PgNode, p0.cast())?)
                            .cast()
                }
                2 => {
                    a.state = (invoke::ptr_ptr(ExecTypeFromTL as *mut sift_abi::PgNode, p0.cast())?)
                        .cast()
                }
                3 => {
                    let td = fd_ptr(
                        a.slot.cast_const().cast(),
                        FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR,
                    );
                    a.state = (invoke::ptr_ptr_ptr_ptr_ptr_ptr(
                        ExecBuildProjectionInfo as *mut sift_abi::PgNode,
                        p0.cast(),
                        p1.cast(),
                        p2.cast(),
                        p3.cast(),
                        td,
                    )?)
                    .cast();
                }
                4 => {
                    a.state =
                        (invoke::ptr(CreateStandaloneExprContext as *mut sift_abi::PgNode)?).cast()
                }
                5 => {
                    invoke::void_ptr(ReScanExprContext as *mut sift_abi::PgNode, p0.cast())?;
                }
                6 => {
                    invoke::void_ptr_bool(FreeExprContext as *mut sift_abi::PgNode, p0.cast(), 1)?;
                }
                7 => {
                    let ea = pg::eval_switch(a.state.cast(), a.input.cast())?;
                    a.action = ea.value;
                    a.value = ea.is_null;
                }
                8 => {
                    let fi = pg::context_zero(a.state.cast(), struct_size(SZ_FMGRINFO))?;
                    invoke::void_u32_ptr_ptr(
                        fmgr_info_cxt as *mut sift_abi::PgNode,
                        a.value,
                        fi,
                        p0.cast(),
                    )?;
                    a.state = fi.cast();
                }
                9 => {
                    invoke::void_ptr_i16_ptr_u32_i32_int(
                        TupleDescInitEntry as *mut sift_abi::PgNode,
                        p0.cast(),
                        a.value,
                        p1.cast(),
                        a.flags,
                        a.index as u64,
                        0,
                    )?;
                }
                10 => {
                    a.action = u64::from(
                        invoke::u64_ptr_u32_u64_u64(
                            FunctionCall2Coll as *mut sift_abi::PgNode,
                            p0.cast(),
                            a.value,
                            a.flags,
                            a.count,
                        )? != 0,
                    )
                }
                12 => {
                    let mut raw: *const u8 = ptr::null();
                    let mut len: u32 = 0;
                    a.action = invoke::bool_ptr_ptr_ptr(
                        sift_bsort_next_raw as *mut sift_abi::PgNode,
                        p0.cast(),
                        (&raw mut raw).cast(),
                        (&raw mut len).cast(),
                    )?;
                    a.state = raw.cast_mut().cast();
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
                    let old = pg::switch(cx);
                    invoke::void_u32_ptr_u16_u64(
                        sift_agg_result_put as *mut sift_abi::PgNode,
                        a.value,
                        p0.cast(),
                        a.flags,
                        a.count,
                    )?;
                    let _ = pg::switch(old);
                }
                16 => {
                    a.state = (invoke::ptr_ptr_ptr_int_ptr_ptr_ptr_ptr_u64_i64_bool(
                        sift_bsort_begin_tuple as *mut sift_abi::PgNode,
                        p0.cast(),
                        p1.cast(),
                        (a.index & 0xFFFF) as u64,
                        p2.cast(),
                        p3.cast(),
                        a.slot.cast(),
                        a.plan.cast(),
                        (a.index >> 16) as u64,
                        (-1i64) as u64,
                        0,
                    )?)
                    .cast()
                }
                _ => {
                    a.state = (invoke::ptr_ptr_u64_i64_bool_bool_ptr_ptr(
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
        _ => return tail::scan_shapes(a),
    }
}
