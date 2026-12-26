#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn op_408_0_3_part(a: &mut SiftApArgs) -> Result<bool, SiftError> {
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
                        u2p(list_q(1, rtbl, scanrelid as i64 - 1, ptr::null_mut(), 0))
                    } else {
                        ptr::null_mut()
                    };
                    let vo = if !rte.is_null() && fd_get(rte, FD_RANGETBLENTRY_PERMINFOINDEX) > 0 {
                        let perms = fd_get(es, FD_ESTATE_ES_RTEPERMINFOS);
                        let pi = u2p(tfn(
                            22,
                            getRTEPermissionInfo as *mut c_void,
                            &[perms, p2u(rte)],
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
                        || fd_get(rte, FD_RANGETBLENTRY_RTEKIND) != 0
                        || fd_get(rte, FD_RANGETBLENTRY_SECURITY_BARRIER) != 0
                        || fd_get(rte, FD_RANGETBLENTRY_SECURITYQUALS) != 0
                        || tfn(397, check_enable_rls as *mut c_void, &[relid, vo, 1])? == 2
                        || (vo != 0
                            && tfn(397, check_enable_rls as *mut c_void, &[relid, 0, 1])? == 2);
                    if bad {
                        a.u[0] = 0;
                    } else {
                        let td = u2p(fd_get(heap, FD_RELATIONDATA_RD_ATT));
                        let tl = u2p(fd_get(u2p(pl), FD_PLAN_TARGETLIST));
                        *a = SiftApArgs {
                            p: [
                                heap,
                                td,
                                tl,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                            ],
                            u: [
                                kind | (scanrelid << 8) | (((-7i32) as u32 as u64) << 32),
                                0,
                                0,
                                0,
                                0,
                                0,
                                0,
                                0,
                            ],
                            ..Default::default()
                        };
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
                                *a = SiftApArgs {
                                    p: [
                                        u2p(fd_get(
                                            a.p[0],
                                            FD_BITMAPINDEXSCANSTATE_BISS_RELATIONDESC,
                                        )),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                    ],
                                    u: [1, 0, 0, 0, 0, 0, 0, 0],
                                    ..Default::default()
                                }
                            }
                            49 => {
                                *a = SiftApArgs {
                                    p: [
                                        u2p(fd_get(a.p[0], FD_BITMAPANDSTATE_BITMAPPLANS)),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                    ],
                                    u: [
                                        2,
                                        fd_get(a.p[0], FD_BITMAPANDSTATE_NPLANS),
                                        0,
                                        0,
                                        0,
                                        0,
                                        0,
                                        0,
                                    ],
                                    ..Default::default()
                                }
                            }
                            50 => {
                                *a = SiftApArgs {
                                    p: [
                                        u2p(fd_get(a.p[0], FD_BITMAPORSTATE_BITMAPPLANS)),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                        ptr::null_mut(),
                                    ],
                                    u: [
                                        3,
                                        fd_get(a.p[0], FD_BITMAPORSTATE_NPLANS),
                                        0,
                                        0,
                                        0,
                                        0,
                                        0,
                                        0,
                                    ],
                                    ..Default::default()
                                }
                            }
                            _ => a.u[0] = 0,
                        }
                    }
                }
                2 => {
                    let ix = a.p[0];
                    let [rrel, rix, iopt, icoll, opf] = fd_batch(
                        ix,
                        [
                            FD_RELATIONDATA_RD_REL,
                            FD_RELATIONDATA_RD_INDEX,
                            FD_RELATIONDATA_RD_INDOPTION,
                            FD_RELATIONDATA_RD_INDCOLLATION,
                            FD_RELATIONDATA_RD_OPFAMILY,
                        ],
                    );
                    let [am, tups] = fd_batch(
                        u2p(rrel),
                        [FD_FORMDATA_PG_CLASS_RELAM, FD_FORMDATA_PG_CLASS_RELTUPLES],
                    );
                    let [nka, val, rdy] = fd_batch(
                        u2p(rix),
                        [
                            FD_FORMDATA_PG_INDEX_INDNKEYATTS,
                            FD_FORMDATA_PG_INDEX_INDISVALID,
                            FD_FORMDATA_PG_INDEX_INDISREADY,
                        ],
                    );
                    let mut r1 = SiftApArgs::default();
                    r1.u[0] = 1;
                    r1.p[0] = ix;
                    r1.i[0] = 1;
                    ap_op_raw(304, &mut r1)?;
                    let ex = tfn(21, RelationGetIndexExpressions as *mut c_void, &[p0])?;
                    let pr = tfn(21, RelationGetIndexPredicate as *mut c_void, &[p0])?;
                    let nblk = tfn(
                        259,
                        RelationGetNumberOfBlocksInFork as *mut c_void,
                        &[p0, 0],
                    )?;
                    *a = SiftApArgs {
                        p: [
                            r1.p[0],
                            u2p(iopt),
                            u2p(icoll),
                            u2p(opf),
                            u2p(ex),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [
                            (nka as u32 as u64)
                                | (u64::from(am == 403 && val != 0 && rdy != 0) << 32),
                            nblk,
                            u64::from(val != 0 && pr == 0),
                            0,
                            0,
                            0,
                            0,
                            0,
                        ],
                        d: [
                            f64::from(f32::from_bits(tups as u32)),
                            0.0,
                            0.0,
                            0.0,
                            0.0,
                            0.0,
                        ],
                        ..Default::default()
                    };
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
                    let mut oa = SiftApArgs::default();
                    oa.u[0] = 10;
                    oa.u[1] = opf;
                    oa.u[2] = opc;
                    oa.u[3] = a.u[2];
                    oa.i[0] = a.u[3] as i64;
                    ap_op(102, &mut oa)?;
                    let mut opr = oa.u[0];
                    if opr == 0 {
                        let mut o2 = SiftApArgs::default();
                        o2.u[0] = 10;
                        o2.u[1] = opf;
                        o2.u[2] = a.u[2];
                        o2.u[3] = a.u[2];
                        o2.i[0] = a.u[3] as i64;
                        ap_op(102, &mut o2)?;
                        opr = o2.u[0];
                    }
                    if opr != 0 {
                        let mut oc = SiftApArgs::default();
                        oc.u[0] = 4;
                        oc.u[1] = opr;
                        ap_op(102, &mut oc)?;
                        a.u[0] = oc.u[0];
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
                    let sc = if ops != 0 {
                        fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE)
                    } else {
                        0
                    };
                    let pm = if sc != 0 {
                        fd_get(u2p(sc), FD_SIFTSCOPEOPS_PROBE_MEMBERS)
                    } else {
                        0
                    };
                    let sm = if f_ix != 0
                        && pm != 0
                        && tfn(68, ActiveSnapshotSet as *mut c_void, &[])? != 0
                    {
                        u2p(tfn(214, try_index_open as *mut c_void, &[a.u[1], 1])?)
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
                    let nk = tfn(
                        348,
                        sift_agg_route_keys as *mut c_void,
                        &[
                            cty,
                            cv,
                            p2u(kbuf.as_mut_ptr().cast()),
                            64,
                            p2u((&mut skeys as *mut *mut i64).cast()),
                        ],
                    )? as i64;
                    let ok = if nk > 0 {
                        let snap = tfn(69, GetActiveSnapshot as *mut c_void, &[])?;
                        tfn(
                            347,
                            u2p(pm),
                            &[
                                f_ix,
                                p2u(sm),
                                a.i[1] as u64,
                                snap,
                                p2u(skeys.cast()),
                                nk as u64,
                                p2,
                                a.u[2],
                                p3,
                            ],
                        )? != 0
                    } else {
                        false
                    };
                    if ok {
                        crate::agg_plan_ffi::ap_inlines::pgstat_count_index_scan(sm)?;
                    }
                    tfn(40, index_close as *mut c_void, &[p2u(sm), 0])?;
                    if !skeys.is_null() && skeys != kbuf.as_mut_ptr() {
                        let _ = mem_op(3, skeys.cast(), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    }
                    a.u[0] = u64::from(ok);
                }
            }
            Ok(true)
        }
        3 if matches!(
            a.i[0],
            0 | 1 | 2 | 3 | 4 | 5 | 6 | 8 | 9 | 11 | 12 | 13 | 14 | 15
        ) && (a.i[0] != 13 || a.i[1] == 0) =>
        {
            let lz = a.p[0];
            match a.i[0] {
                0 => {
                    let ssz = struct_size(SZ_SORTSUPPORTDATA) as usize;
                    let ssup = unsafe {
                        fd_addr(lz, FD_SIFTSTARLAZY_TB_SSUP)
                            .cast::<u8>()
                            .add(a.u[1] as usize * ssz)
                    }
                    .cast::<c_void>();
                    unsafe { ptr::write_bytes(ssup.cast::<u8>(), 0, ssz) };
                    let cx = fd_get(lz, FD_SIFTSTARLAZY_CX);
                    fd_set_batch(
                        ssup,
                        [
                            (FD_SORTSUPPORTDATA_SSUP_CXT, cx),
                            (FD_SORTSUPPORTDATA_SSUP_COLLATION, a.u[3]),
                            (FD_SORTSUPPORTDATA_SSUP_NULLS_FIRST, u64::from(a.u[4] != 0)),
                            (FD_SORTSUPPORTDATA_SSUP_NULLS_FIRST, u64::from(a.u[4] != 0)),
                        ],
                    );
                    tfn(
                        386,
                        PrepareSortSupportFromOrderingOp as *mut c_void,
                        &[a.u[2], p2u(ssup)],
                    )?;
                }
                1 => {
                    let [hp, ntb, ql] = fd_batch(
                        lz,
                        [
                            FD_SIFTSTARLAZY_HEAP,
                            FD_SIFTSTARLAZY_SPEC_NTB,
                            FD_SIFTSTARLAZY_QUAL,
                        ],
                    );
                    let sl = tfn(22, table_slot_create as *mut c_void, &[hp, 0])?;
                    let bsl = if (ntb as i64) > 0 {
                        tfn(22, table_slot_create as *mut c_void, &[hp, 0])?
                    } else {
                        0
                    };
                    fd_set_batch(
                        lz,
                        [
                            (FD_SIFTSTARLAZY_SLOT, sl),
                            (FD_SIFTSTARLAZY_BEST_SLOT, bsl),
                            (FD_SIFTSTARLAZY_MEMO_CAP, 64),
                            (FD_SIFTSTARLAZY_MEMO_ARENA_CAP, 1024),
                        ],
                    );
                    if ql != 0 {
                        let ec = tfn(69, CreateStandaloneExprContext as *mut c_void, &[])?;
                        let es = fd_get(a.p[1], FD_PLANSTATE_STATE);
                        let pli = fd_get(u2p(es), FD_ESTATE_ES_PARAM_LIST_INFO);
                        fd_set(u2p(ec), FD_EXPRCONTEXT_ECXT_SCANTUPLE, sl);
                        fd_set(u2p(ec), FD_EXPRCONTEXT_ECXT_PARAM_LIST_INFO, pli);
                        fd_set(lz, FD_SIFTSTARLAZY_ECONTEXT, ec);
                    }
                    let memo = mem_op(
                        1,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        64 * struct_size(SZ_LAZYMEMOENTRY),
                        0,
                        0,
                    )?;
                    let arena = mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        1024,
                        0,
                        0,
                    )?;
                    fd_set(lz, FD_SIFTSTARLAZY_MEMO, p2u(memo));
                    fd_set(lz, FD_SIFTSTARLAZY_MEMO_ARENA, p2u(arena));
                    if a.u[1] != 0 {
                        tfn(31, sift_agg_exec_detach_bypassed as *mut c_void, &[p1])?;
                    }
                    a.p[0] = fd_addr(lz, FD_SIFTSTARLAZY_RD_SHAPE);
                }
                5 => {
                    let ty = a.u[3] as u32;
                    let d = match ty {
                        21 => a.u[4] as i16 as u16 as u64,
                        23 => a.u[4] as i32 as u32 as u64,
                        25 | 1043 | 1042 => {
                            let sv = unsafe { &*a.p[1].cast::<ApStrView2>() };
                            tfn(
                                26,
                                cstring_to_text_with_len as *mut c_void,
                                &[p2u(strview_bytes(sv)), u64::from(sv.len)],
                            )?
                        }
                        _ => a.u[4],
                    };
                    tfn(
                        314,
                        ScanKeyInit as *mut c_void,
                        &[p0, a.u[1], a.u[2] & 0xFFFF, a.u[2] >> 16, d],
                    )?;
                    fd_set(a.p[0], FD_SCANKEYDATA_SK_COLLATION, a.i[1] as u64);
                }
                6 => {
                    let mut sa = SiftApArgs::default();
                    sa.u[0] = 15;
                    sa.p[0] = a.p[1];
                    sa.i[0] = a.u[1] as i64;
                    ap_op_raw(404, &mut sa)?;
                    let k = a.u[2] as usize;
                    let c = p2u(fd_addr(lz, FD_SIFTSTARLAZY_RD_PAY))
                        + (k as u64) * struct_size(SZ_STARCELL);
                    let sr = a.p[2];
                    let pi = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_I)) + (k as u64) * 8;
                    let pp = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_P)) + (k as u64) * 8;
                    let pl = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_LEN)) + (k as u64) * 4;
                    let pn = p2u(fd_addr(sr, FD_SIFTSTARROW_PAY_NULL)) + (k as u64);
                    tfn(
                        396,
                        sift_star_put_cell as *mut c_void,
                        &[c, sa.u[0], sa.u[1], 0, 0, pi, pp, pl, pn],
                    )?;
                }
                11 => {
                    let ssz = struct_size(SZ_STARCELL);
                    let kc = u2p(p2u(fd_addr(lz, FD_SIFTSTARLAZY_RD_KEY)) + a.u[1] * ssz);
                    let pc = u2p(p2u(fd_addr(lz, FD_SIFTSTARLAZY_RD_PAY)) + a.u[1] * ssz);
                    let [kcls, knat] = fd_batch(kc, [FD_STARCELL_CLS, FD_STARCELL_NATIVE]);
                    let pcls = fd_get(pc, FD_STARCELL_CLS);
                    a.u[0] = (kcls & 0xFFFF_FFFF) | (knat << 8) | ((pcls & 0xFFFF_FFFF) << 16);
                }
                13 => {
                    let [ps, hp, ql] = fd_batch(
                        a.p[0],
                        [
                            FD_SIFTAGGFIRSTROW_PS,
                            FD_SIFTAGGFIRSTROW_HEAP,
                            FD_SIFTAGGFIRSTROW_QUAL,
                        ],
                    );
                    let es = fd_get(u2p(ps), FD_PLANSTATE_STATE);
                    let [qcx, snap] =
                        fd_batch(u2p(es), [FD_ESTATE_ES_QUERY_CXT, FD_ESTATE_ES_SNAPSHOT]);
                    let old = mem_op(6, u2p(qcx), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    if ql == 0 {
                        let nq = tfn(22, ExecInitQual as *mut c_void, &[p1, ps])?;
                        fd_set(a.p[0], FD_SIFTAGGFIRSTROW_QUAL, nq);
                    }
                    let ec = u2p(tfn(21, CreateExprContext as *mut c_void, &[es])?);
                    let s1 = u2p(tfn(22, table_slot_create as *mut c_void, &[hp, 0])?);
                    let mut td = SiftApArgs::default();
                    td.u[0] = 10;
                    td.p[0] = u2p(hp);
                    ap_q(11, &mut td);
                    let mut s2a = SiftApArgs::default();
                    s2a.u[0] = 19;
                    s2a.p[0] = td.p[1];
                    s2a.i[0] = 0;
                    ap_op_raw(404, &mut s2a)?;
                    let sc = crate::agg_plan_ffi::ap_inlines::sift_table_beginscan(
                        u2p(hp),
                        u2p(snap),
                        0,
                        ptr::null_mut(),
                    )?;
                    let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    *a = SiftApArgs {
                        p: [
                            ec,
                            s1,
                            s2a.p[0],
                            sc,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        ..Default::default()
                    };
                }
                2 => {
                    let [isc, risc, sl, bsl, ec, ci, ix, cx] = fd_batch(
                        lz,
                        [
                            FD_SIFTSTARLAZY_ISCAN,
                            FD_SIFTSTARLAZY_RANGE_ISCAN,
                            FD_SIFTSTARLAZY_SLOT,
                            FD_SIFTSTARLAZY_BEST_SLOT,
                            FD_SIFTSTARLAZY_ECONTEXT,
                            FD_SIFTSTARLAZY_CLOSE_INDEX,
                            FD_SIFTSTARLAZY_INDEX,
                            FD_SIFTSTARLAZY_CX,
                        ],
                    );
                    if isc != 0 {
                        tfn(31, index_endscan as *mut c_void, &[isc])?;
                    }
                    if risc != 0 {
                        tfn(31, index_endscan as *mut c_void, &[risc])?;
                    }
                    if sl != 0 {
                        tfn(31, ExecDropSingleTupleTableSlot as *mut c_void, &[sl])?;
                    }
                    if bsl != 0 {
                        tfn(31, ExecDropSingleTupleTableSlot as *mut c_void, &[bsl])?;
                    }
                    if ec != 0 {
                        tfn(260, FreeExprContext as *mut c_void, &[ec, 1])?;
                    }
                    if ci != 0 && ix != 0 {
                        tfn(40, index_close as *mut c_void, &[ix, 1])?;
                    }
                    tfn(31, MemoryContextDelete as *mut c_void, &[cx])?;
                }
                3 => {
                    let [cx, hp, ix, snap, iss, lim, bsl] = fd_batch(
                        lz,
                        [
                            FD_SIFTSTARLAZY_CX,
                            FD_SIFTSTARLAZY_HEAP,
                            FD_SIFTSTARLAZY_INDEX,
                            FD_SIFTSTARLAZY_SNAPSHOT,
                            FD_SIFTSTARLAZY_ISS_PS,
                            FD_SIFTSTARLAZY_LIMIT_PS,
                            FD_SIFTSTARLAZY_BEST_SLOT,
                        ],
                    );
                    let fd_sp = if a.i[1] != 0 {
                        FD_SIFTSTARLAZY_RANGE_ISCAN
                    } else {
                        FD_SIFTSTARLAZY_ISCAN
                    };
                    let old = mem_op(6, u2p(cx), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    let mut sc = fd_get(lz, fd_sp);
                    if sc == 0 {
                        sc = p2u(crate::agg_plan_ffi::ap_inlines::sift_index_beginscan(
                            u2p(hp),
                            u2p(ix),
                            u2p(snap),
                            a.u[1] as i64,
                        )?);
                        fd_set(lz, fd_sp, sc);
                        crate::agg_plan_ffi::ap_inlines::sift_index_scan_set_instrument(
                            u2p(sc),
                            u2p(iss),
                        )?;
                    }
                    tfn(316, index_rescan as *mut c_void, &[sc, p1, a.u[1], 0, 0])?;
                    let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    for ps in [iss, lim] {
                        if ps != 0 {
                            let ins = fd_get(u2p(ps), FD_PLANSTATE_INSTRUMENT);
                            if ins != 0 {
                                let nl =
                                    f64::from_bits(fd_get(u2p(ins), FD_INSTRUMENTATION_NLOOPS))
                                        + 1.0;
                                fd_set(u2p(ins), FD_INSTRUMENTATION_NLOOPS, nl.to_bits());
                            }
                        }
                    }
                    if bsl != 0 {
                        let mut ca = SiftApArgs::default();
                        ca.u[0] = 10;
                        ca.p[0] = u2p(bsl);
                        ap_op_raw(404, &mut ca)?;
                    }
                }
                4 => {
                    let [cx, isc, risc, sl] = fd_batch(
                        lz,
                        [
                            FD_SIFTSTARLAZY_CX,
                            FD_SIFTSTARLAZY_ISCAN,
                            FD_SIFTSTARLAZY_RANGE_ISCAN,
                            FD_SIFTSTARLAZY_SLOT,
                        ],
                    );
                    let old = mem_op(6, u2p(cx), ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    let ok = tfn(
                        261,
                        index_getnext_slot as *mut c_void,
                        &[if a.u[1] != 0 { risc } else { isc }, a.u[2], sl],
                    )?;
                    let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    a.u[0] = ok;
                }
                8 => {
                    let src = fd_addr(a.p[0], FD_TUPLETABLESLOT_TTS_TID);
                    unsafe { ptr::copy_nonoverlapping(src.cast::<u8>(), a.p[1].cast::<u8>(), 6) };
                }
                9 => {
                    let [sl, bsl] = fd_batch(lz, [FD_SIFTSTARLAZY_SLOT, FD_SIFTSTARLAZY_BEST_SLOT]);
                    unsafe {
                        ptr::copy_nonoverlapping(
                            fd_addr(u2p(sl), FD_TUPLETABLESLOT_TTS_TID).cast::<u8>(),
                            fd_addr(u2p(bsl), FD_TUPLETABLESLOT_TTS_TID).cast::<u8>(),
                            6,
                        )
                    };
                }
                12 => {
                    a.p[0] = mem_op(
                        8,
                        a.p[0],
                        ptr::null_mut(),
                        ptr::null_mut(),
                        struct_size(SZ_SIFTSTARLAZY),
                        0,
                        0,
                    )?
                }
                14 => {
                    arr_rw(fd_addr(a.p[0], FD_SIFTAGGPIPE_DIM), 8, a.u[1], true, p1);
                    arr_rw(fd_addr(a.p[0], FD_SIFTAGGPIPE_FOUND), 8, a.u[1], true, p2);
                    arr_rw(
                        fd_addr(a.p[0], FD_SIFTAGGPIPE_NPARTS),
                        4,
                        a.u[1],
                        true,
                        a.u[2],
                    );
                    arr_rw(
                        fd_addr(a.p[0], FD_SIFTAGGPIPE_PART),
                        4,
                        a.u[1],
                        true,
                        a.u[3],
                    );
                }
                _ => {
                    let opf = arr_rw(
                        u2p(fd_get(a.p[0], FD_RELATIONDATA_RD_OPFAMILY)),
                        4,
                        a.u[2],
                        false,
                        0,
                    );
                    let mut oa = SiftApArgs::default();
                    oa.u[0] = 8;
                    oa.u[1] = a.u[1];
                    oa.u[2] = opf;
                    ap_op(102, &mut oa)?;
                    a.u[0] = oa.u[0];
                }
            }
            Ok(true)
        }
        _ => Ok(false),
    }
}
