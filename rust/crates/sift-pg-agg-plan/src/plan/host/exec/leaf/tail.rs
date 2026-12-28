use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::client::read;
use crate::plan::host::inlines;
use crate::plan::host::{invoke, operations, pg};
use core::ffi::c_void;
pub fn scan_shapes(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    let [p0, _, p2, p3] = [a.p[0], a.p[1], a.p[2], a.p[3]];
    match sub {
        2 => {
            match a.i[0] {
                0 => {
                    let ps = a.p[0];
                    let pl = if !ps.is_null() {
                        fd_ptr(ps, FD_PLANSTATE_PLAN)
                    } else {
                        core::ptr::null_mut::<c_void>()
                    };
                    let kind: u64 = if ps.is_null()
                        || fd_get(ps, FD_PLANSTATE_INITPLAN) != 0
                        || !fd_ptr(ps, FD_PLANSTATE_SUBPLAN).is_null()
                        || fd_get(pl, FD_PLAN_INITPLAN) != 0
                    {
                        0
                    } else {
                        match node_tags(ps, false).2 {
                            40 => 1,
                            36 => 2,
                            39 => 3,
                            37 => 4,
                            _ => 0,
                        }
                    };
                    if kind == 0 {
                        a.u[0] = 0;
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
                        let perms = fd_ptr(es, FD_ESTATE_ES_RTEPERMINFOS);
                        let pi = invoke::ptr_ptr_ptr(
                            getRTEPermissionInfo as *mut c_void,
                            perms,
                            rte.cast(),
                        )?;
                        fd_get(pi, FD_RTEPERMISSIONINFO_CHECKASUSER)
                    } else {
                        0
                    };
                    let relid = if !heap.is_null() {
                        fd_get(heap, FD_RELATIONDATA_RD_ID)
                    } else {
                        0
                    };
                    let bad = heap.is_null()
                        || read::rte_kind(rte) != 0
                        || fd_get(rte.cast(), FD_RANGETBLENTRY_SECURITY_BARRIER) != 0
                        || !fd_ptr(rte.cast(), FD_RANGETBLENTRY_SECURITYQUALS).is_null()
                        || invoke::int_u32_u32_bool(check_enable_rls as *mut c_void, relid, vo, 1)?
                            == 2
                        || (vo != 0
                            && invoke::int_u32_u32_bool(
                                check_enable_rls as *mut c_void,
                                relid,
                                0,
                                1,
                            )? == 2);
                    if bad {
                        a.u[0] = 0;
                    } else {
                        let td = field_pointer(heap, FD_RELATIONDATA_RD_ATT);
                        let tl = field_pointer(pl, FD_PLAN_TARGETLIST);
                        *a = SiftApArgs::default()
                            .ptrs((heap, td, tl))
                            .with_u(&[kind | (scanrelid << 8) | (((-7i32) as u32 as u64) << 32)]);
                    }
                }
                1 => {
                    if p0.is_null()
                        || fd_get(a.p[0], FD_PLANSTATE_INITPLAN) != 0
                        || !fd_ptr(a.p[0], FD_PLANSTATE_SUBPLAN).is_null()
                    {
                        a.u[0] = 0;
                    } else {
                        match node_tags(a.p[0], false).2 {
                            38 => {
                                *a = SiftApArgs::default()
                                    .ptrs((field_pointer(
                                        a.p[0],
                                        FD_BITMAPINDEXSCANSTATE_BISS_RELATIONDESC,
                                    ),))
                                    .with_u(&[1])
                            }
                            49 => {
                                *a = SiftApArgs::default()
                                    .ptrs((field_pointer(a.p[0], FD_BITMAPANDSTATE_BITMAPPLANS),))
                                    .with_u(&[2, fd_get(a.p[0], FD_BITMAPANDSTATE_NPLANS)])
                            }
                            50 => {
                                *a = SiftApArgs::default()
                                    .ptrs((field_pointer(a.p[0], FD_BITMAPORSTATE_BITMAPPLANS),))
                                    .with_u(&[3, fd_get(a.p[0], FD_BITMAPORSTATE_NPLANS)])
                            }
                            _ => a.u[0] = 0,
                        }
                    }
                }
                2 => {
                    let ix = a.p[0];
                    let rrel = fd_ptr(ix, FD_RELATIONDATA_RD_REL);
                    let rix = fd_ptr(ix, FD_RELATIONDATA_RD_INDEX);
                    let iopt = fd_ptr(ix, FD_RELATIONDATA_RD_INDOPTION);
                    let icoll = fd_ptr(ix, FD_RELATIONDATA_RD_INDCOLLATION);
                    let opf = fd_ptr(ix, FD_RELATIONDATA_RD_OPFAMILY);
                    let am = fd_get(rrel, FD_FORMDATA_PG_CLASS_RELAM);
                    let tups = fd_get(rrel, FD_FORMDATA_PG_CLASS_RELTUPLES);
                    let nka = fd_get(rix, FD_FORMDATA_PG_INDEX_INDNKEYATTS);
                    let val = fd_get(rix, FD_FORMDATA_PG_INDEX_INDISVALID);
                    let rdy = fd_get(rix, FD_FORMDATA_PG_INDEX_INDISREADY);
                    let mut r1 = SiftApArgs::default();
                    r1.u[0] = 1;
                    r1.p[0] = ix;
                    r1.i[0] = 1;
                    operations::pg_scope_catalog(&mut r1)?;
                    let ex = invoke::ptr_ptr(RelationGetIndexExpressions as *mut c_void, p0)?;
                    let pr = invoke::ptr_ptr(RelationGetIndexPredicate as *mut c_void, p0)?;
                    let nblk =
                        invoke::u32_ptr_int(RelationGetNumberOfBlocksInFork as *mut c_void, p0, 0)?;
                    *a = SiftApArgs::default()
                        .ptrs((r1.p[0], iopt, icoll, opf, ex))
                        .with_u(&[
                            (nka as u32 as u64)
                                | (u64::from(am == 403 && val != 0 && rdy != 0) << 32),
                            nblk,
                            u64::from(val != 0 && pr.is_null()),
                        ])
                        .with_d(&[f64::from(f32::from_bits(tups as u32))]);
                }
                3 => {
                    let ix = a.p[0];
                    let opf = arr_rw(
                        field_pointer(ix, FD_RELATIONDATA_RD_OPFAMILY),
                        4,
                        a.u[1],
                        false,
                        0,
                    );
                    let opc = arr_rw(
                        field_pointer(ix, FD_RELATIONDATA_RD_OPCINTYPE),
                        4,
                        a.u[1],
                        false,
                        0,
                    );
                    let oa = pg::family_member(opf, opc, a.u[2], a.u[3] as i64)?;
                    let mut opr = oa;
                    if opr == 0 {
                        let o2 = pg::family_member(opf, a.u[2], a.u[2], a.u[3] as i64)?;
                        opr = o2;
                    }
                    if opr != 0 {
                        let oc = pg::operator_info(opr)?;
                        a.u[0] = oc.function;
                    } else {
                        a.u[0] = 0;
                    }
                }
                _ => {
                    let fs = a.p[0];
                    let (f_ix, ops) = if !fs.is_null() {
                        let i = fd_ptr(fs, FD_SIFTAGGSCANSRC_INDEX);
                        let o = fd_ptr(fs, FD_SIFTAGGSCANSRC_OPS);
                        (i, o)
                    } else {
                        (
                            core::ptr::null_mut::<c_void>(),
                            core::ptr::null_mut::<c_void>(),
                        )
                    };
                    let sc = fd_ptr(ops, FD_SIFTSTOREOPS_SCOPE);
                    let pm = fd_ptr(sc, FD_SIFTSCOPEOPS_PROBE_MEMBERS);
                    let sm = if !f_ix.is_null()
                        && !pm.is_null()
                        && invoke::bool(ActiveSnapshotSet as *mut c_void)? != 0
                    {
                        invoke::ptr_u32_u32(try_index_open as *mut c_void, a.u[1], 1)?
                    } else {
                        ptr::null_mut()
                    };
                    if sm.is_null() {
                        a.u[0] = 0;
                        return Ok(true);
                    }
                    let mut kbuf = [0i64; 64];
                    let mut skeys: *mut i64 = ptr::null_mut();
                    let base = a.p[1];
                    let cty = fd_get(base, FD_CONST_CONSTTYPE);
                    let cv = fd_get(base, FD_CONST_CONSTVALUE);
                    let nk = invoke::int_u32_u64_ptr_int_ptr(
                        sift_agg_route_keys as *mut c_void,
                        cty,
                        cv,
                        kbuf.as_mut_ptr().cast(),
                        64,
                        (&raw mut skeys).cast(),
                    )? as i64;
                    let ok = if nk > 0 {
                        let snap = invoke::ptr(GetActiveSnapshot as *mut c_void)?;
                        invoke::bool_ptr_ptr_int_ptr_ptr_int_ptr_int_ptr(
                            pm,
                            f_ix,
                            sm,
                            a.i[1] as u64,
                            snap,
                            skeys.cast(),
                            nk as u64,
                            p2,
                            a.u[2],
                            p3,
                        )? != 0
                    } else {
                        false
                    };
                    if ok {
                        inlines::pgstat_count_index_scan(sm)?;
                    }
                    invoke::void_ptr_u32(index_close as *mut c_void, sm, 0)?;
                    if !skeys.is_null() && skeys != kbuf.as_mut_ptr() {
                        let _ = pg::free(skeys.cast())?;
                    }
                    a.u[0] = u64::from(ok);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}
