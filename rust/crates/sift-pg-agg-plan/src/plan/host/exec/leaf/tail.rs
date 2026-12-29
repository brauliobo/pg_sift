use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, field_pointer, list_node, read};
use crate::plan::host::inlines;
use crate::plan::host::{invoke, operations, pg};
use sift_abi::PgNode;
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
                        core::ptr::null_mut::<PgNode>().cast()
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
                        let pi = invoke::ptr_ptr_ptr(
                            getRTEPermissionInfo as *mut PgNode,
                            perms,
                            rte.cast(),
                        )?;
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
                        || invoke::int_u32_u32_bool(check_enable_rls as *mut PgNode, relid, vo, 1)?
                            == 2
                        || (vo != 0
                            && invoke::int_u32_u32_bool(
                                check_enable_rls as *mut PgNode,
                                relid,
                                0,
                                1,
                            )? == 2);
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
                    let ex =
                        invoke::ptr_ptr(RelationGetIndexExpressions as *mut PgNode, p0.cast())?;
                    let pr = invoke::ptr_ptr(RelationGetIndexPredicate as *mut PgNode, p0.cast())?;
                    let nblk = invoke::u32_ptr_int(
                        RelationGetNumberOfBlocksInFork as *mut PgNode,
                        p0.cast(),
                        0,
                    )?;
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
                        && invoke::bool(ActiveSnapshotSet as *mut PgNode)? != 0
                    {
                        invoke::ptr_u32_u32(
                            try_index_open as *mut PgNode,
                            a.value,
                            sift_pg_base::pg::LockMode::ACCESS_SHARE.as_raw() as u64,
                        )?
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
                    let nk = invoke::int_u32_u64_ptr_int_ptr(
                        sift_agg_route_keys as *mut PgNode,
                        cty,
                        cv,
                        kbuf.as_mut_ptr().cast(),
                        64,
                        (&raw mut skeys).cast(),
                    )? as i64;
                    let ok = if nk > 0 {
                        let snap = invoke::ptr(GetActiveSnapshot as *mut PgNode)?;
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
                    invoke::void_ptr_u32(index_close as *mut PgNode, sm, 0)?;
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
