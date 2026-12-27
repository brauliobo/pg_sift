//! Rust handlers for slimmed `agg_plan_pg_executor.c` ops `407` (`ap_e_s1_gen`) and
//! `408 sub 0..=3` (`BufFile`, `TupleDesc/Exec`, `PlanState/Relation`, `SiftStarLazy/FirstRow/Pipe`).

pub(crate) mod lazy;
#[cfg(feature = "host-pg")]
pub mod tail;

use crate::plan::host::inlines::read_fields;
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_host::SiftError;

use super::{p2u, u2p};
use crate::plan::host::client::{
    SiftApArgs, arr_rw, fd_addr, fd_batch, fd_get, fd_set, fd_set_batch, node_tags, struct_size,
};
use crate::plan::host::fields::*;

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
use crate::plan::node::datum::sift_agg_result_put;
use crate::plan::order::bsort_cursor::sift_bsort_begin_raw;
use crate::plan::order::bsort_cursor::sift_bsort_begin_tuple;
use crate::plan::order::bsort_cursor::sift_bsort_next_raw;
use crate::plan::pb::misc::sift_agg_cut_of;
use crate::plan::scope::route_plan::sift_agg_route_keys;
use crate::plan::scope::scan_shell::sift_star_put_cell;

use crate::plan::host::externs::CreateStandaloneExprContext;
use crate::plan::host::externs::ExecInitQual;
use crate::plan::host::externs::ScanKeyInit;
use crate::plan::host::externs::index_getnext_slot;
use crate::plan::host::externs::index_rescan;
use sift_pg_agg_abi::externs::BufFileClose;
use sift_pg_agg_abi::externs::BufFileReadExact;
use sift_pg_agg_abi::externs::BufFileSeek;
use sift_pg_agg_abi::externs::BufFileWrite;
use sift_pg_agg_abi::externs::CreateExprContext;
use sift_pg_agg_abi::externs::ExecDropSingleTupleTableSlot;
use sift_pg_agg_abi::externs::FreeExprContext;
use sift_pg_agg_abi::externs::FunctionCall2Coll;
use sift_pg_agg_abi::externs::GetActiveSnapshot;
use sift_pg_agg_abi::externs::MemoryContextDelete;
use sift_pg_agg_abi::externs::RelationGetNumberOfBlocksInFork;
use sift_pg_agg_abi::externs::TupleDescInitEntry;
use sift_pg_agg_abi::externs::TupleDescInitEntryCollation;
use sift_pg_agg_abi::externs::cstring_to_text_with_len;
use sift_pg_agg_abi::externs::index_close;
use sift_pg_agg_abi::externs::index_endscan;
use sift_pg_agg_abi::externs::table_slot_create;
use sift_pg_agg_abi::externs::try_index_open;

use sift_pg_agg_abi::externs::ActiveSnapshotSet;
use sift_pg_agg_abi::externs::BufFileCreateTemp;
use sift_pg_agg_abi::externs::BufFileTell;
use sift_pg_agg_abi::externs::check_enable_rls;
use sift_pg_agg_abi::externs::fmgr_info_cxt;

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
            read_fields!(
                ga,
                cx = FD_AGGGENAGG_CX,
                bv = FD_AGGGENAGG_TBYVAL,
                tl = FD_AGGGENAGG_TLEN
            );
            let ptm = fd_get(u2p(cx), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY);
            let old = pg_leaf::switch(u2p(ptm));
            let cp = pg_leaf::copy_datum(a.u[1], bv as i64, tl as i64)?;
            let _ = pg_leaf::switch(old);
            a.u[0] = cp;
            Ok(true)
        }
        5 if a.i[0] < 0 => {
            a.u[0] = fd_get(a.p[0], FD_SIFTAGGGROUP_NSETS);
            Ok(true)
        }
        6 if a.i[0] == 1 => {
            let as_p = pg_leaf::make_or_copy(41, core::ptr::null_mut())?;
            fd_set(as_p, FD_AGGSTATE_TMPCONTEXT, p2u(a.p[0]));
            a.p[0] = as_p;
            Ok(true)
        }
        6 if a.i[0] == 2 => {
            a.u[0] = invoke::call!(sift_agg_cut_of, cut_ptr, p2u(a.p[0]))?;
            Ok(true)
        }
        6 if a.i[0] == 3 => {
            let st = a.p[0];
            let is_cs = node_tags(st, false).2 == 35; // CustomScanState
            if !is_cs {
                a.u[0] = 0;
                return Ok(true);
            }
            let pl = fd_get(st, FD_PLANSTATE_PLAN);
            let has_sp = ((inspect::method_flags(u2p(pl)) >> 2) & 1) != 0;
            read_fields!(
                st,
                sp = FD_SIFTAGGSTATE_SPEC,
                nsrc = FD_SIFTAGGSTATE_NSOURCES,
                srcs = FD_SIFTAGGSTATE_SOURCES
            );
            if !has_sp
                || sp == 0
                || (fd_get(u2p(sp), FD_SIFTAGGSPEC_NORD) as i64) <= 0
                || nsrc != 1
                || srcs == 0
            {
                a.u[0] = 0;
                return Ok(true);
            }
            let ops = fd_get(u2p(srcs), FD_SIFTAGGSCANSRC_OPS);
            let pa = fd_get(u2p(ops), FD_SIFTSTOREOPS_PREAGG);
            let kc = fd_get(u2p(pa), FD_SIFTPREAGGOPS_KEEPS_CUBES);
            if kc == 0 {
                a.u[0] = 0;
                return Ok(true);
            }
            let [rid, it] = fd_batch(u2p(sp), [FD_SIFTAGGSPEC_RELID, FD_SIFTAGGSPEC_IS_TABLE]);
            a.u[0] = invoke::bool_u32_bool(u2p(kc), rid, it)?;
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
    let [p0, p1, p2, p3] = [p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2]), p2u(a.p[3])];
    match sub {
        0 => {
            match a.i[0] {
                0 => a.p[0] = u2p(invoke::call!(BufFileCreateTemp, ptr_bool, 0)?),
                1 => {
                    invoke::call!(BufFileClose, void_ptr, p0)?;
                }
                2 => {
                    let (mut fn_, mut off): (c_int, i64) = (0, 0);
                    invoke::call!(
                        BufFileTell,
                        void_ptr_ptr_ptr,
                        p0,
                        p2u((&raw mut fn_).cast()),
                        p2u((&raw mut off).cast())
                    )?;
                    *a = SiftApArgs::default().with_u(&[fn_ as u32 as u64, off as u64]);
                }
                3 => {
                    a.u[0] = u64::from(
                        invoke::call!(BufFileSeek, int_ptr_int_offset_int, p0, a.u[1], a.u[2], 0)?
                            != 0,
                    )
                }
                4 => {
                    invoke::call!(BufFileWrite, void_ptr_ptr_size, p0, p1, a.u[2])?;
                }
                _ => {
                    invoke::call!(BufFileReadExact, void_ptr_ptr_size, p0, p1, a.u[2])?;
                }
            }
            Ok(true)
        }
        1 if a.i[0] != 11 && a.i[0] != 14 => {
            match a.i[0] {
                0 => {
                    invoke::call!(
                        TupleDescInitEntryCollation,
                        void_ptr_i16_u32,
                        p0,
                        a.u[1],
                        a.u[2]
                    )?;
                }
                1 => a.p[0] = u2p(invoke::call!(CreateTupleDescCopy, ptr_ptr, p0)?),
                2 => a.p[0] = u2p(invoke::call!(ExecTypeFromTL, ptr_ptr, p0)?),
                3 => {
                    let td = fd_get(a.p[4], FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR);
                    a.p[0] = u2p(invoke::call!(
                        ExecBuildProjectionInfo,
                        ptr_ptr_ptr_ptr_ptr_ptr,
                        p0,
                        p1,
                        p2,
                        p3,
                        td
                    )?);
                }
                4 => a.p[0] = u2p(invoke::call!(CreateStandaloneExprContext, ptr)?),
                5 => {
                    invoke::call!(ReScanExprContext, void_ptr, p0)?;
                }
                6 => {
                    invoke::call!(FreeExprContext, void_ptr_bool, p0, 1)?;
                }
                7 => {
                    let ea = pg_leaf::eval_switch(a.p[0], a.p[1])?;
                    a.u[0] = ea.value;
                    a.u[1] = ea.is_null;
                }
                8 => {
                    let fi = pg_leaf::context_zero(a.p[0], struct_size(SZ_FMGRINFO))?;
                    invoke::call!(fmgr_info_cxt, void_u32_ptr_ptr, a.u[1], p2u(fi), p0)?;
                    a.p[0] = fi;
                }
                9 => {
                    invoke::call!(
                        TupleDescInitEntry,
                        void_ptr_i16_ptr_u32_i32_int,
                        p0,
                        a.u[1],
                        p1,
                        a.u[2],
                        a.i[1] as u64,
                        0
                    )?;
                }
                10 => {
                    a.u[0] = u64::from(
                        invoke::call!(
                            FunctionCall2Coll,
                            u64_ptr_u32_u64_u64,
                            p0,
                            a.u[1],
                            a.u[2],
                            a.u[3]
                        )? != 0,
                    )
                }
                12 => {
                    let mut raw: *const u8 = ptr::null();
                    let mut len: u32 = 0;
                    a.u[0] = invoke::call!(
                        sift_bsort_next_raw,
                        bool_ptr_ptr_ptr,
                        p0,
                        p2u((&mut raw as *mut *const u8).cast()),
                        p2u((&raw mut len).cast())
                    )?;
                    a.p[0] = raw.cast_mut().cast();
                }
                13 => {
                    invoke::void_ptr_u32_u64_i64(a.p[0], p1, a.u[1], a.u[2], a.i[1] as u64)?;
                }
                15 => {
                    let [rcx, ec] = fd_batch(
                        a.p[2],
                        [FD_SIFTAGGPGEXPR_RESULT_CX, FD_SIFTAGGPGEXPR_ECONTEXT],
                    );
                    let cx = if rcx != 0 {
                        rcx
                    } else {
                        fd_get(u2p(ec), FD_EXPRCONTEXT_ECXT_PER_TUPLE_MEMORY)
                    };
                    let old = pg_leaf::switch(u2p(cx));
                    invoke::call!(
                        sift_agg_result_put,
                        void_u32_ptr_u16_u64,
                        a.u[1],
                        p0,
                        a.u[2],
                        a.u[3]
                    )?;
                    let _ = pg_leaf::switch(old);
                }
                16 => {
                    a.p[0] = u2p(invoke::call!(
                        sift_bsort_begin_tuple,
                        ptr_ptr_ptr_int_ptr_ptr_ptr_ptr_u64_i64_bool,
                        p0,
                        p1,
                        (a.i[1] & 0xFFFF) as u64,
                        p2,
                        p3,
                        p2u(a.p[4]),
                        p2u(a.p[5]),
                        (a.i[1] >> 16) as u64,
                        (-1i64) as u64,
                        0
                    )?)
                }
                _ => {
                    a.p[0] = u2p(invoke::call!(
                        sift_bsort_begin_raw,
                        ptr_ptr_u64_i64_bool_bool_ptr_ptr,
                        p0,
                        a.u[1],
                        (-1i64) as u64,
                        0,
                        1,
                        p1,
                        p2
                    )?)
                }
            }
            Ok(true)
        }
        _ => return tail::op_408_0_3_part(a),
    }
}
