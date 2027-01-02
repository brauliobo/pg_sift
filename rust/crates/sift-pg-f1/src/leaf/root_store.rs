//! PostgreSQL root leaf dispatchers (`RootColumn`, `RootQuery`, `RootOwner`), ported from `postgres/am/table/f1_store.c`.

use crate::abi::consts::SIFT_SB_PAGES;
use crate::abi::pg_req::{RootColumn, RootOwner, RootQuery};
use crate::conn::pg::walk::sift_conn_leaves;
use crate::host::{sift_list_lookup_format1, sift_mem_budget_bytes, sift_vis_count};
use crate::leaf::pg_store::{F1_BUDGET_MAINT_MEM, F1_FORMAT_MAJOR, SiftColF1RelC};
use crate::leaf::write_buffer_exports::sift_cwbuf_summary;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut, run_ffi};
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::guard;
use sift_pg_base::zero::FromZeros;
use sift_pg_col::am::connection_api::{
    sift_col_alter_reconcile, sift_col_parse_compression, sift_conn_route_check_parents,
};
use sift_pg_col::am::index_api::{sift_col_index_defs, sift_col_rel_private};
use sift_pg_col::am::index_options::{CSiftColIndexMeta, CSiftColIndexStats, CSiftColRel};
use sift_pg_core::codec_policy::SiftCcPolicy as SiftCcPolicyC;
use sift_pg_sys::pg as pg_sys;

const CMD_UPDATE: pg_sys::CmdType = pg_sys::CmdType(2);
const CMD_INSERT: pg_sys::CmdType = pg_sys::CmdType(3);
const CMD_DELETE: pg_sys::CmdType = pg_sys::CmdType(4);
const CMD_MERGE: pg_sys::CmdType = pg_sys::CmdType(5);
const ONCONFLICT_NONE: pg_sys::OnConflictAction = pg_sys::OnConflictAction(0);
const ONCONFLICT_UPDATE: pg_sys::OnConflictAction = pg_sys::OnConflictAction(2);
const RVR_MISSING_OK: u32 = 1;
const PORTAL_STMTS_OFF: usize = 88;

pub(crate) unsafe fn run_root_column(r: &mut RootColumn, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(&mut *err, || {
            let k = r.i32s_0;
            if k == 0 || k == 1 {
                let rel = &mut *r.p1.cast::<CSiftColRel>();
                if k == 0 {
                    let f1 = guard(|| pg_sys::palloc0(size_of::<SiftColF1RelC>()).cast::<SiftColF1RelC>())?;
                    rel.f1 = f1.cast();
                    let found = guard(|| {
                        sift_conn_leaves(
                            &*r.p0.cast::<HostRel>(),
                            PgRef::from_raw(r.p2.cast()),
                            r.i32s_3,
                            r.i32s_4,
                            PgRef::from_raw((*f1).conn_found.as_mut_ptr()),
                            &mut (*f1).nconn,
                        )
                    })?;
                    r.i32s_2 = found;
                } else {
                    let f1 = &mut *rel.f1.cast::<SiftColF1RelC>();
                    let ncols = (*rel.schema).ncols();
                    let pol = guard(|| {
                        pg_sys::palloc(size_of::<SiftCcPolicyC>() * ncols).cast::<sift_abi::handles::SiftCcPolicy>()
                    })?;
                    f1.policy = pol;
                    guard(|| sift_col_parse_compression(r.p0.cast(), r.p2.cast(), ncols as i32, pol.cast()))?;
                }
            } else if k == 3 {
                let p = r.p0.cast::<c_char>();
                let input = sift_pg_base::cstr::opt_c_str(p)
                    .ok_or_else(|| SiftError::invalid("missing identifier string"))?
                    .to_str()
                    .map_err(|_| SiftError::invalid("invalid UTF-8"))?;
                let (tok, rest) = sift_col_api::ident::ident_take(input, ",")?;
                let consumed = input.len() - rest.len();
                let out_ptr = guard(|| {
                    let buf = pg_sys::palloc(tok.len() + 1).cast::<u8>();
                    let dst = opt_slice_mut(buf, tok.len() + 1);
                    dst[..tok.len()].copy_from_slice(tok.as_bytes());
                    dst[tok.len()] = 0;
                    buf.cast::<c_void>()
                })?;
                r.p1 = out_ptr;
                r.p0 = p.add(consumed).cast();
            } else if k == 4 || k == 5 {
                if k == 4 {
                    guard(|| {
                        sift_col_alter_reconcile(r.p0.cast::<HostRel>().as_ref());
                        sift_list_lookup_format1(r.p0.cast());
                    })?;
                } else {
                    guard(|| {
                        sift_conn_route_check_parents(
                            r.p0.cast::<HostRel>().as_ref(),
                            r.p1.cast::<HostRel>().as_ref(),
                            F1_FORMAT_MAJOR,
                        );
                    })?;
                }
            } else if k == 6 {
                let (m, stats_ptr, heapoid) = guard(|| {
                    let m = pg_sys::palloc(size_of::<CSiftColIndexMeta>()).cast::<CSiftColIndexMeta>();
                    *m = *sift_col_index_defs(r.p0.cast()).cast::<CSiftColIndexMeta>();
                    let priv_rel =
                        sift_col_rel_private(r.p0.cast(), pg_sys::CurrentMemoryContext.cast()).cast::<CSiftColRel>();
                    (*m).cols = (*priv_rel).meta.cols;
                    (m.cast::<c_void>(), (&raw mut (*m).stats).cast::<c_void>(), (*m).heapoid)
                })?;
                r.p1 = m;
                r.p2 = stats_ptr;
                r.u32s_0 = heapoid;
            } else if k == 7 {
                let ms = &mut *r.p2.cast::<CSiftColIndexStats>();
                let heap: *mut HostRel = r.p0.cast();
                let (rp, vis, cln) = guard(|| {
                    let rp = pg_sys::RelationGetNumberOfBlocks(heap.cast());
                    let (mut vis, mut cln) = (0u32, 0u32);
                    sift_vis_count(heap, rp, &mut vis, &mut cln);
                    (rp, vis, cln)
                })?;
                ms.heap_pages = rp;
                ms.allvisible_frac = if rp > 0 { f64::from(vis) / f64::from(rp) } else { 0.0 };
                ms.clean_frac =
                    if rp > 0 { f64::from(cln) / f64::from(rp.div_ceil(SIFT_SB_PAGES as u32)) } else { 0.0 };
            } else {
                guard(|| {
                    sift_cwbuf_summary(
                        &*r.p0.cast::<HostRel>(),
                        &*r.p1.cast(),
                        Some(&mut r.u64s_0),
                        Some(&mut r.u64s_1),
                    );
                })?;
            }
            Ok(())
        })
    }
}

pub(crate) unsafe fn run_root_query(r: &mut RootQuery, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(&mut *err, || {
            let k = r.i32s_0;
            if k == 0 {
                let qd = &*r.p0.cast::<pg_sys::QueryDesc>();
                let ps = &*qd.plannedstmt;
                r.p1 = qd.estate.cast();
                r.p2 = ps.planTree;
                r.p3 = ps.subplans.cast();
                r.p4 = qd.plannedstmt;
                r.b0 = ps.commandType != pg_sys::CmdType::CMD_SELECT || ps.hasModifyingCTE;
                r.b1 = ps.commandType == CMD_DELETE || ps.hasModifyingCTE;
            } else if k == 1 {
                let mt = if !r.p0.is_null() && (*r.p0.cast::<pg_sys::Node>()).type_ == pg_sys::NodeTag::T_ModifyTable {
                    r.p0.cast::<pg_sys::ModifyTable>()
                } else {
                    ptr::null()
                };
                r.b0 = !mt.is_null() && (*mt).onConflictAction != ONCONFLICT_NONE;
                r.b1 = !mt.is_null()
                    && ((*mt).operation == CMD_UPDATE
                        || (*mt).operation == CMD_MERGE
                        || (*mt).onConflictAction == ONCONFLICT_UPDATE);
                r.u32s_0 =
                    if !mt.is_null() && (*mt).operation == CMD_INSERT && (*mt).onConflictAction == ONCONFLICT_UPDATE {
                        let ps = r.p1.cast::<pg_sys::PlannedStmt>();
                        let rte = (*(*(*ps).rtable).elements.add(((*mt).nominalRelation as usize) - 1))
                            .ptr_value
                            .cast::<pg_sys::RangeTblEntry>();
                        (*rte).relid
                    } else {
                        0
                    };
            } else if k == 2 {
                let ps = r.p0.cast::<pg_sys::PlannedStmt>();
                let (arr, n) = guard(|| {
                    let count = sift_pg_sys::version::planned_stmt_result_rel_count(ps);
                    if count == 0 {
                        (ptr::null_mut(), 0i32)
                    } else {
                        let buf = pg_sys::palloc(size_of::<pg_sys::Oid>() * count).cast::<pg_sys::Oid>();
                        let slice = sift_pg_base::guard::opt_slice_mut(buf, count);
                        let got = sift_pg_sys::version::planned_stmt_result_rel_collect(ps, slice);
                        (buf.cast::<c_void>(), got as i32)
                    }
                })?;
                r.p1 = arr;
                r.i32s_2 = n;
            } else if k == 3 {
                let active = pg_sys::ActivePortal;
                r.b0 = pg_sys::IsTransactionState() && !active.is_null();
                let err_stk = pg_sys::error_context_stack;
                let stmts = if r.b0 {
                    ptr::read_unaligned(active.cast::<u8>().add(PORTAL_STMTS_OFF).cast::<*mut pg_sys::List>())
                } else {
                    ptr::null_mut()
                };
                r.b1 =
                    r.b0 && pg_sys::list_length(stmts) == 1 && !(!err_stk.is_null() && !(*err_stk).previous.is_null());
                r.u32s_0 = 0;
                if r.b1 {
                    let ps = (*(*stmts).elements).ptr_value.cast::<pg_sys::PlannedStmt>();
                    if !(*ps).utilityStmt.is_null() && (*(*ps).utilityStmt).type_ == pg_sys::T_CopyStmt {
                        let cs = &*(*ps).utilityStmt.cast::<pg_sys::CopyStmt>();
                        if cs.is_from {
                            r.u32s_0 = guard(|| {
                                pg_sys::RangeVarGetRelidExtended(
                                    cs.relation,
                                    pg_sys::NoLock as i32,
                                    RVR_MISSING_OK,
                                    None,
                                    ptr::null_mut(),
                                )
                            })?;
                        }
                    }
                }
            } else {
                let found = guard(|| {
                    let tr = pg_sys::table_open(pg_sys::TriggerRelationId, pg_sys::AccessShareLock as i32);
                    let mut sk = pg_sys::ScanKeyData::new_zeroed();
                    pg_sys::ScanKeyInit(
                        &mut sk,
                        pg_sys::Anum_pg_trigger_tgrelid,
                        pg_sys::BTEqualStrategyNumber as u16,
                        pg_sys::F_OIDEQ,
                        pg_sys::ObjectIdGetDatum(r.u32s_0),
                    );
                    let sc = pg_sys::systable_beginscan(
                        tr,
                        pg_sys::TriggerRelidNameIndexId,
                        true,
                        ptr::null_mut(),
                        1,
                        &mut sk,
                    );
                    let mut hit = false;
                    while !hit {
                        let tp = pg_sys::systable_getnext(sc);
                        if tp.is_null() {
                            break;
                        }
                        let t = (*pg_sys::GETSTRUCT::<pg_sys::FormData_pg_trigger>(tp)).tgtype;
                        hit = (t & pg_sys::TRIGGER_TYPE_BEFORE) != 0
                            && (t & pg_sys::TRIGGER_TYPE_ROW) == 0
                            && (t & pg_sys::TRIGGER_TYPE_INSERT) != 0;
                    }
                    pg_sys::systable_endscan(sc);
                    pg_sys::table_close(tr, pg_sys::AccessShareLock as i32);
                    hit
                })?;
                r.b0 = found;
            }
            Ok(())
        })
    }
}

pub(crate) unsafe fn run_root_owner(r: &mut RootOwner, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(&mut *err, || {
            let k = r.i32s_0;
            let saved = pg_sys::CurrentResourceOwner;
            if !r.p0.is_null() {
                pg_sys::CurrentResourceOwner = r.p0;
            }
            let res = guard(|| {
                if k == 0 {
                    let kb = (sift_mem_budget_bytes(F1_BUDGET_MAINT_MEM, 1, 3) / 1024) as c_int;
                    r.p1 = pg_sys::tuplesort_begin_datum(
                        pg_sys::INT8OID,
                        pg_sys::Int8LessOperator,
                        0,
                        false,
                        kb,
                        ptr::null_mut(),
                        pg_sys::TUPLESORT_NONE as i32,
                    );
                } else if k == 1 {
                    pg_sys::tuplesort_putdatum(r.p1, r.i64s_0 as usize, false);
                } else if k == 2 {
                    if r.b0 {
                        pg_sys::tuplesort_rescan(r.p1);
                    } else if r.b1 {
                        pg_sys::tuplesort_end(r.p1);
                    } else {
                        pg_sys::tuplesort_performsort(r.p1);
                    }
                } else if k == 3 {
                    let mut d: pg_sys::Datum = 0;
                    let mut isn = false;
                    r.b0 = pg_sys::tuplesort_getdatum(r.p1, true, false, &mut d, &mut isn, ptr::null_mut());
                    r.i64s_0 = d as i64;
                } else if k == 4 {
                    let mut att: [pg_sys::AttrNumber; 3] = [1, 2, 3];
                    let mut ops: [pg_sys::Oid; 3] =
                        [pg_sys::Int8LessOperator, pg_sys::Int4LessOperator, pg_sys::Int8LessOperator];
                    let mut coll: [pg_sys::Oid; 3] = [0, 0, 0];
                    let mut nf: [bool; 3] = [false, false, false];
                    let tps: [pg_sys::Oid; 4] = [pg_sys::INT8OID, pg_sys::INT4OID, pg_sys::INT8OID, pg_sys::BYTEAOID];
                    let desc = pg_sys::tuple_desc(4, |d| {
                        for (i, &ty) in tps.iter().enumerate() {
                            pg_sys::TupleDescInitEntry(d, (i + 1) as i16, c"c".as_ptr(), ty, -1, 0);
                        }
                    });
                    let total = (pg_sys::VARHDRSZ as usize) + (r.u64s_0 as usize);
                    let img = pg_sys::palloc(total).cast::<u8>();
                    pg_sys::SET_VARSIZE(img.cast(), total);
                    r.p2 = pg_sys::MakeSingleTupleTableSlot(desc, &raw const pg_sys::TTSOpsVirtual).cast();
                    r.p3 = pg_sys::MakeSingleTupleTableSlot(desc, &raw const pg_sys::TTSOpsMinimalTuple).cast();
                    r.p4 = img.cast();
                    let kb = (sift_mem_budget_bytes(F1_BUDGET_MAINT_MEM, 1, 3) / 1024) as c_int;
                    let flags = if r.b0 { pg_sys::TUPLESORT_RANDOMACCESS } else { pg_sys::TUPLESORT_NONE } as i32;
                    r.p1 = pg_sys::tuplesort_begin_heap(
                        desc,
                        3,
                        att.as_mut_ptr(),
                        ops.as_mut_ptr(),
                        coll.as_mut_ptr(),
                        nf.as_mut_ptr(),
                        kb,
                        ptr::null_mut(),
                        flags,
                    );
                } else if k == 5 {
                    let put = r.p2.cast::<pg_sys::TupleTableSlot>();
                    let nbytes = r.u64s_0 as usize;
                    if nbytes > 0 && !r.p4.is_null() {
                        let dst = opt_slice_mut(r.p3.cast::<u8>().add(pg_sys::VARHDRSZ as usize), nbytes);
                        dst.copy_from_slice(opt_slice(r.p4.cast::<u8>(), nbytes));
                    }
                    pg_sys::ExecClearTuple(put);
                    let vals = opt_slice_mut((*put).tts_values, 4);
                    vals[0] = r.i64s_0 as usize;
                    vals[1] = r.i32s_2 as u32 as usize;
                    vals[2] = r.i64s_1 as usize;
                    vals[3] = r.p3 as usize;
                    opt_slice_mut((*put).tts_isnull, 4).fill(false);
                    pg_sys::ExecStoreVirtualTuple(put);
                    pg_sys::tuplesort_puttupleslot(r.p1, put);
                } else {
                    let mut isn = false;
                    r.b0 = pg_sys::tuplesort_gettupleslot(r.p1, true, false, r.p2.cast(), ptr::null_mut());
                    let nbytes = r.u64s_0 as usize;
                    if r.b0 && nbytes > 0 && !r.p3.is_null() {
                        let d = pg_sys::slot_getattr(r.p2.cast(), 4, &mut isn);
                        let packed = pg_sys::pg_detoast_datum_packed(d as *mut pg_sys::varlena);
                        let data = pg_sys::VARDATA_ANY(packed.cast());
                        opt_slice_mut(r.p3.cast::<u8>(), nbytes).copy_from_slice(opt_slice(data.cast::<u8>(), nbytes));
                    }
                }
            });
            pg_sys::CurrentResourceOwner = saved;
            res?;
            Ok(())
        })
    }
}
