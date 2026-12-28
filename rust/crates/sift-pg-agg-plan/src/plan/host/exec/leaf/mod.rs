pub(crate) mod lazy;
#[cfg(feature = "host-pg")]
pub mod tail;
use super::p2u;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::{SiftApArgs, arr_rw, fd_addr, fd_get, node_tags, struct_size};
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
pub fn strview_bytes(sv: &ApStrView2) -> *const c_void {
    if sv.len <= 12 {
        sv.prefix.as_ptr().cast()
    } else {
        sv.u as usize as *const c_void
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
pub fn star_build(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    let ga = a.p[1];
    match sub {
        1 if a.i[0] == 0 => {
            let cx = fd_ptr(ga, FD_AGGGENAGG_CX);
            let bv = fd_get(ga, FD_AGGGENAGG_TBYVAL);
            let tl = fd_get(ga, FD_AGGGENAGG_TLEN);
            let ptm = fd_ptr(cx, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
            let old = pg::switch(ptm);
            let cp = pg::copy_datum(a.u[1], bv as i64, tl as i64)?;
            let _ = pg::switch(old);
            a.u[0] = cp;
            Ok(true)
        }
        5 if a.i[0] < 0 => {
            a.u[0] = fd_get(a.p[0], FD_SIFTAGGGROUP_NSETS);
            Ok(true)
        }
        6 if a.i[0] == 1 => {
            let as_p = pg::make_or_copy(41, ptr::null_mut())?;
            fd_set_ptr(as_p, FD_AGGSTATE_TMPCONTEXT, a.p[0]);
            a.p[0] = as_p;
            Ok(true)
        }
        6 if a.i[0] == 2 => {
            a.u[0] = invoke::cut_ptr(sift_agg_cut_of as *mut c_void, a.p[0])?;
            Ok(true)
        }
        6 if a.i[0] == 3 => {
            let st = a.p[0];
            let is_cs = node_tags(st, false).2 == 35; // CustomScanState
            if !is_cs {
                a.u[0] = 0;
                return Ok(true);
            }
            let pl = fd_ptr(st, FD_PLANSTATE_PLAN);
            let has_sp = ((inspect::method_flags(pl) >> 2) & 1) != 0;
            let sp = fd_ptr(st, FD_SIFTAGGSTATE_SPEC);
            let nsrc = fd_get(st, FD_SIFTAGGSTATE_NSOURCES);
            let srcs = fd_ptr(st, FD_SIFTAGGSTATE_SOURCES);
            if !has_sp
                || sp.is_null()
                || (fd_get(sp, FD_SIFTAGGSPEC_NORD) as i64) <= 0
                || nsrc != 1
                || srcs.is_null()
            {
                a.u[0] = 0;
                return Ok(true);
            }
            let ops = fd_ptr(srcs, FD_SIFTAGGSCANSRC_OPS);
            let pa = fd_ptr(ops, FD_SIFTSTOREOPS_PREAGG);
            let kc = fd_ptr(pa, FD_SIFTPREAGGOPS_KEEPS_CUBES);
            if kc.is_null() {
                a.u[0] = 0;
                return Ok(true);
            }
            let rid = fd_get(sp, FD_SIFTAGGSPEC_RELID);
            let it = fd_get(sp, FD_SIFTAGGSPEC_IS_TABLE);
            a.u[0] = invoke::bool_u32_bool(kc, rid, it)?;
            Ok(true)
        }
        _ => {
            let _ = sift_agg_cut_of as *const c_void;
            Ok(false)
        }
    }
}
pub fn star_exec(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    let [p0, p1, p2, p3] = [a.p[0], a.p[1], a.p[2], a.p[3]];
    match sub {
        0 => {
            match a.i[0] {
                0 => a.p[0] = invoke::ptr_bool(BufFileCreateTemp as *mut c_void, 0)?,
                1 => {
                    invoke::void_ptr(BufFileClose as *mut c_void, p0)?;
                }
                2 => {
                    let (mut fn_, mut off): (c_int, i64) = (0, 0);
                    invoke::void_ptr_ptr_ptr(
                        BufFileTell as *mut c_void,
                        p0,
                        (&raw mut fn_).cast(),
                        (&raw mut off).cast(),
                    )?;
                    *a = SiftApArgs::default().with_u(&[fn_ as u32 as u64, off as u64]);
                }
                3 => {
                    a.u[0] = u64::from(
                        invoke::int_ptr_int_offset_int(
                            BufFileSeek as *mut c_void,
                            p0,
                            a.u[1],
                            a.u[2],
                            0,
                        )? != 0,
                    )
                }
                4 => {
                    invoke::void_ptr_ptr_size(BufFileWrite as *mut c_void, p0, p1, a.u[2])?;
                }
                _ => {
                    invoke::void_ptr_ptr_size(BufFileReadExact as *mut c_void, p0, p1, a.u[2])?;
                }
            }
            Ok(true)
        }
        1 if a.i[0] != 11 && a.i[0] != 14 => {
            match a.i[0] {
                0 => {
                    invoke::void_ptr_i16_u32(
                        TupleDescInitEntryCollation as *mut c_void,
                        p0,
                        a.u[1],
                        a.u[2],
                    )?;
                }
                1 => a.p[0] = invoke::ptr_ptr(CreateTupleDescCopy as *mut c_void, p0)?,
                2 => a.p[0] = invoke::ptr_ptr(ExecTypeFromTL as *mut c_void, p0)?,
                3 => {
                    let td = fd_ptr(a.p[4], FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR);
                    a.p[0] = invoke::ptr_ptr_ptr_ptr_ptr_ptr(
                        ExecBuildProjectionInfo as *mut c_void,
                        p0,
                        p1,
                        p2,
                        p3,
                        td,
                    )?;
                }
                4 => a.p[0] = invoke::ptr(CreateStandaloneExprContext as *mut c_void)?,
                5 => {
                    invoke::void_ptr(ReScanExprContext as *mut c_void, p0)?;
                }
                6 => {
                    invoke::void_ptr_bool(FreeExprContext as *mut c_void, p0, 1)?;
                }
                7 => {
                    let ea = pg::eval_switch(a.p[0], a.p[1])?;
                    a.u[0] = ea.value;
                    a.u[1] = ea.is_null;
                }
                8 => {
                    let fi = pg::context_zero(a.p[0], struct_size(SZ_FMGRINFO))?;
                    invoke::void_u32_ptr_ptr(fmgr_info_cxt as *mut c_void, a.u[1], fi, p0)?;
                    a.p[0] = fi;
                }
                9 => {
                    invoke::void_ptr_i16_ptr_u32_i32_int(
                        TupleDescInitEntry as *mut c_void,
                        p0,
                        a.u[1],
                        p1,
                        a.u[2],
                        a.i[1] as u64,
                        0,
                    )?;
                }
                10 => {
                    a.u[0] = u64::from(
                        invoke::u64_ptr_u32_u64_u64(
                            FunctionCall2Coll as *mut c_void,
                            p0,
                            a.u[1],
                            a.u[2],
                            a.u[3],
                        )? != 0,
                    )
                }
                12 => {
                    let mut raw: *const u8 = ptr::null();
                    let mut len: u32 = 0;
                    a.u[0] = invoke::bool_ptr_ptr_ptr(
                        sift_bsort_next_raw as *mut c_void,
                        p0,
                        (&raw mut raw).cast(),
                        (&raw mut len).cast(),
                    )?;
                    a.p[0] = raw.cast_mut().cast();
                }
                13 => {
                    invoke::void_ptr_u32_u64_i64(a.p[0], p1, a.u[1], a.u[2], a.i[1] as u64)?;
                }
                15 => {
                    let base = a.p[2];
                    let rcx = fd_ptr(base, FD_SIFTAGGPGEXPR_RESULT_CX);
                    let ec = fd_ptr(base, FD_SIFTAGGPGEXPR_ECONTEXT);
                    let cx = if !rcx.is_null() {
                        rcx
                    } else {
                        fd_ptr(ec, FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY)
                    };
                    let old = pg::switch(cx);
                    invoke::void_u32_ptr_u16_u64(
                        sift_agg_result_put as *mut c_void,
                        a.u[1],
                        p0,
                        a.u[2],
                        a.u[3],
                    )?;
                    let _ = pg::switch(old);
                }
                16 => {
                    a.p[0] = invoke::ptr_ptr_ptr_int_ptr_ptr_ptr_ptr_u64_i64_bool(
                        sift_bsort_begin_tuple as *mut c_void,
                        p0,
                        p1,
                        (a.i[1] & 0xFFFF) as u64,
                        p2,
                        p3,
                        a.p[4],
                        a.p[5],
                        (a.i[1] >> 16) as u64,
                        (-1i64) as u64,
                        0,
                    )?
                }
                _ => {
                    a.p[0] = invoke::ptr_ptr_u64_i64_bool_bool_ptr_ptr(
                        sift_bsort_begin_raw as *mut c_void,
                        p0,
                        a.u[1],
                        (-1i64) as u64,
                        0,
                        1,
                        p1,
                        p2,
                    )?
                }
            }
            Ok(true)
        }
        _ => return tail::scan_shapes(a),
    }
}
