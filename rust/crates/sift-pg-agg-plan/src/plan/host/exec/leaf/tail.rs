#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::{list_ptr, read};
use crate::plan::host::inlines::read_fields;
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn op_408_0_3_part(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let sub = a.u[0];
    let [p0, p1, p2, p3] = [p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2]), p2u(a.p[3])];
    match sub {
        2 => {
            match a.i[0] {
                0 => {
                    let ps = a.p[0];
                    let pl = if !ps.is_null() {
                        fd_get(ps, FD_PLANSTATE_PLAN)
                    } else {
                        0
                    };
                    let kind: u64 = if ps.is_null()
                        || fd_get(ps, FD_PLANSTATE_INITPLAN) != 0
                        || fd_get(ps, FD_PLANSTATE_SUBPLAN) != 0
                        || fd_get(u2p(pl), FD_PLAN_INITPLAN) != 0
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
                    let heap = u2p(fd_get(ps, FD_SCANSTATE_SS_CURRENTRELATION));
                    let scanrelid = fd_get(u2p(pl), FD_SCAN_SCANRELID);
                    let es = u2p(fd_get(ps, FD_PLANSTATE_STATE));
                    let rte = if !heap.is_null() {
                        let rtbl = u2p(fd_get(es, FD_ESTATE_ES_RANGE_TABLE));
                        u2p(list_ptr(rtbl.cast(), scanrelid as i64 - 1))
                    } else {
                        ptr::null_mut()
                    };
                    let vo = if !rte.is_null() && fd_get(rte, FD_RANGETBLENTRY_PERMINFOINDEX) > 0 {
                        let perms = fd_get(es, FD_ESTATE_ES_RTEPERMINFOS);
                        let pi = u2p(invoke::call!(
                            getRTEPermissionInfo,
                            ptr_ptr_ptr,
                            perms,
                            p2u(rte)
                        )?);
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
                        || read::rte_kind(rte as u64) != 0
                        || fd_get(rte, FD_RANGETBLENTRY_SECURITY_BARRIER) != 0
                        || fd_get(rte, FD_RANGETBLENTRY_SECURITYQUALS) != 0
                        || invoke::call!(check_enable_rls, int_u32_u32_bool, relid, vo, 1)? == 2
                        || (vo != 0
                            && invoke::call!(check_enable_rls, int_u32_u32_bool, relid, 0, 1)?
                                == 2);
                    if bad {
                        a.u[0] = 0;
                    } else {
                        let td = u2p(fd_get(heap, FD_RELATIONDATA_RD_ATT));
                        let tl = u2p(fd_get(u2p(pl), FD_PLAN_TARGETLIST));
                        *a = SiftApArgs::default()
                            .ptrs((heap, td, tl))
                            .with_u(&[kind | (scanrelid << 8) | (((-7i32) as u32 as u64) << 32)]);
                    }
                }
                1 => {
                    if p0 == 0
                        || fd_get(a.p[0], FD_PLANSTATE_INITPLAN) != 0
                        || fd_get(a.p[0], FD_PLANSTATE_SUBPLAN) != 0
                    {
                        a.u[0] = 0;
                    } else {
                        match node_tags(a.p[0], false).2 {
                            38 => {
                                *a = SiftApArgs::default()
                                    .ptrs((u2p(fd_get(
                                        a.p[0],
                                        FD_BITMAPINDEXSCANSTATE_BISS_RELATIONDESC,
                                    )),))
                                    .with_u(&[1])
                            }
                            49 => {
                                *a = SiftApArgs::default()
                                    .ptrs((u2p(fd_get(a.p[0], FD_BITMAPANDSTATE_BITMAPPLANS)),))
                                    .with_u(&[2, fd_get(a.p[0], FD_BITMAPANDSTATE_NPLANS)])
                            }
                            50 => {
                                *a = SiftApArgs::default()
                                    .ptrs((u2p(fd_get(a.p[0], FD_BITMAPORSTATE_BITMAPPLANS)),))
                                    .with_u(&[3, fd_get(a.p[0], FD_BITMAPORSTATE_NPLANS)])
                            }
                            _ => a.u[0] = 0,
                        }
                    }
                }
                2 => {
                    let ix = a.p[0];
                    read_fields!(
                        ix,
                        rrel = FD_RELATIONDATA_RD_REL,
                        rix = FD_RELATIONDATA_RD_INDEX,
                        iopt = FD_RELATIONDATA_RD_INDOPTION,
                        icoll = FD_RELATIONDATA_RD_INDCOLLATION,
                        opf = FD_RELATIONDATA_RD_OPFAMILY
                    );
                    let [am, tups] = fd_batch(
                        u2p(rrel),
                        [FD_FORMDATA_PG_CLASS_RELAM, FD_FORMDATA_PG_CLASS_RELTUPLES],
                    );
                    read_fields!(
                        u2p(rix),
                        nka = FD_FORMDATA_PG_INDEX_INDNKEYATTS,
                        val = FD_FORMDATA_PG_INDEX_INDISVALID,
                        rdy = FD_FORMDATA_PG_INDEX_INDISREADY
                    );
                    let mut r1 = SiftApArgs::default();
                    r1.u[0] = 1;
                    r1.p[0] = ix;
                    r1.i[0] = 1;
                    operations::pg_scope_catalog(&mut r1)?;
                    let ex = invoke::call!(RelationGetIndexExpressions, ptr_ptr, p0)?;
                    let pr = invoke::call!(RelationGetIndexPredicate, ptr_ptr, p0)?;
                    let nblk = invoke::call!(RelationGetNumberOfBlocksInFork, u32_ptr_int, p0, 0)?;
                    *a = SiftApArgs::default()
                        .ptrs((r1.p[0], u2p(iopt), u2p(icoll), u2p(opf), u2p(ex)))
                        .with_u(&[
                            (nka as u32 as u64)
                                | (u64::from(am == 403 && val != 0 && rdy != 0) << 32),
                            nblk,
                            u64::from(val != 0 && pr == 0),
                        ])
                        .with_d(&[f64::from(f32::from_bits(tups as u32))]);
                }
                3 => {
                    let ix = a.p[0];
                    let opf = arr_rw(
                        u2p(fd_get(ix, FD_RELATIONDATA_RD_OPFAMILY)),
                        4,
                        a.u[1],
                        false,
                        0,
                    );
                    let opc = arr_rw(
                        u2p(fd_get(ix, FD_RELATIONDATA_RD_OPCINTYPE)),
                        4,
                        a.u[1],
                        false,
                        0,
                    );
                    let oa = pg_leaf::family_member(opf, opc, a.u[2], a.u[3] as i64)?;
                    let mut opr = oa;
                    if opr == 0 {
                        let o2 = pg_leaf::family_member(opf, a.u[2], a.u[2], a.u[3] as i64)?;
                        opr = o2;
                    }
                    if opr != 0 {
                        let oc = pg_leaf::operator_info(opr)?;
                        a.u[0] = oc.function;
                    } else {
                        a.u[0] = 0;
                    }
                }
                _ => {
                    let fs = a.p[0];
                    let (f_ix, ops) = if !fs.is_null() {
                        let [i, o] = fd_batch(fs, [FD_SIFTAGGSCANSRC_INDEX, FD_SIFTAGGSCANSRC_OPS]);
                        (i, o)
                    } else {
                        (0, 0)
                    };
                    let sc = fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE);
                    let pm = fd_get(u2p(sc), FD_SIFTSCOPEOPS_PROBE_MEMBERS);
                    let sm = if f_ix != 0 && pm != 0 && invoke::call!(ActiveSnapshotSet, bool)? != 0
                    {
                        u2p(invoke::call!(try_index_open, ptr_u32_u32, a.u[1], 1)?)
                    } else {
                        ptr::null_mut()
                    };
                    if sm.is_null() {
                        a.u[0] = 0;
                        return Ok(true);
                    }
                    let mut kbuf = [0i64; 64];
                    let mut skeys: *mut i64 = ptr::null_mut();
                    let [cty, cv] = fd_batch(a.p[1], [FD_CONST_CONSTTYPE, FD_CONST_CONSTVALUE]);
                    let nk = invoke::call!(
                        sift_agg_route_keys,
                        int_u32_u64_ptr_int_ptr,
                        cty,
                        cv,
                        p2u(kbuf.as_mut_ptr().cast()),
                        64,
                        p2u((&mut skeys as *mut *mut i64).cast())
                    )? as i64;
                    let ok = if nk > 0 {
                        let snap = invoke::call!(GetActiveSnapshot, ptr)?;
                        invoke::bool_ptr_ptr_int_ptr_ptr_int_ptr_int_ptr(
                            u2p(pm),
                            f_ix,
                            p2u(sm),
                            a.i[1] as u64,
                            snap,
                            p2u(skeys.cast()),
                            nk as u64,
                            p2,
                            a.u[2],
                            p3,
                        )? != 0
                    } else {
                        false
                    };
                    if ok {
                        crate::plan::host::inlines::pgstat_count_index_scan(sm)?;
                    }
                    invoke::call!(index_close, void_ptr_u32, p2u(sm), 0)?;
                    if !skeys.is_null() && skeys != kbuf.as_mut_ptr() {
                        let _ = pg_leaf::free(skeys.cast())?;
                    }
                    a.u[0] = u64::from(ok);
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}
