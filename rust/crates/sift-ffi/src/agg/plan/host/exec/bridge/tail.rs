#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(crate) fn handle_part(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    let k = a.u[1];
    let k = a.u[1];
    match k {
        9 => {
            let s = a.p[0];
            let es = a.p[1];
            let m = u2p(fd_get(s, FD_SIFTAGGSPEC_MARKER));
            if m.is_null() || (fd_get(m, FD_SIFTAGGMARKER_ORD) as i64) < 0 || (a.i[0] & 1) != 0 {
                return Ok(true);
            }
            let relid = fd_get(s, FD_SIFTAGGSPEC_RELID);
            let ix = u2p(tfn(214, index_open as *mut c_void, &[relid, 1])?);
            let indrelid = fd_get(
                u2p(fd_get(ix, FD_RELATIONDATA_RD_INDEX)),
                FD_FORMDATA_PG_INDEX_INDRELID,
            );
            let hp = u2p(tfn(214, table_open as *mut c_void, &[indrelid, 1])?);
            let [ord, mcol, mks] = fd_batch(
                m,
                [
                    FD_SIFTAGGMARKER_ORD,
                    FD_SIFTAGGMARKER_MEMBER_COL,
                    FD_SIFTAGGMARKER_KEYS,
                ],
            );
            let mut td = SiftApArgs::default();
            td.u[0] = 10;
            td.p[0] = ix;
            td.i[0] = mcol as i64;
            ap_q(11, &mut td);
            let (at_ty, at_tm, at_coll) = (td.u[0], td.u[1], td.u[2]);
            let [kty, kval] = fd_batch(u2p(mks), [FD_CONST_CONSTTYPE, FD_CONST_CONSTVALUE]);
            let (ks, nk) = if kty != 1016 {
                let p = mem_op(
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    8,
                    0,
                    0,
                )?;
                unsafe { *p.cast::<u64>() = kval };
                (p, 1i64)
            } else {
                let mut da = SiftApArgs::default();
                da.u[0] = 0;
                da.u[1] = kval;
                ap_op(107, &mut da)?;
                let mut dc = SiftApArgs::default();
                dc.u[0] = 1;
                dc.p[0] = da.p[0];
                dc.u[1] = 20;
                dc.i[0] = 8;
                dc.i[1] = 1;
                dc.i[2] = i64::from(b'd');
                ap_op(107, &mut dc)?;
                (dc.p[0], dc.i[0])
            };
            let ops = u2p(tfn(27, sift_store_ops_require as *mut c_void, &[relid, 0])?);
            let sc = u2p(fd_get(ops, FD_SIFTSTOREOPS_SCOPE));
            let [snap, qcx] = fd_batch(es, [FD_ESTATE_ES_SNAPSHOT, FD_ESTATE_ES_QUERY_CXT]);
            let mut mm = SiftScopeMembers {
                n: 0,
                member: ptr::null_mut(),
                nkeys: ptr::null_mut(),
            };
            tfn(
                330,
                u2p(fd_get(sc, FD_SIFTSCOPEOPS_KEY_MEMBERS)),
                &[
                    p2u(hp),
                    p2u(ix),
                    ord,
                    snap,
                    20,
                    p2u(ks),
                    nk as u64,
                    at_ty,
                    0,
                    0,
                    qcx,
                    0,
                    p2u((&mut mm as *mut SiftScopeMembers).cast()),
                    p2u(fd_addr(m, FD_SIFTAGGMARKER_ROUTER)),
                ],
            )?;
            let mut g0 = SiftApArgs::default();
            ap_q(10, &mut g0);
            let wm = g0.i[0];
            let nd = (mm.n as usize) * 12;
            let chk = if mm.n > 0 && mm.member.is_null() {
                nd.max((wm as usize) * 1024 + 1)
            } else {
                nd
            };
            if chk > (wm as usize) * 1024 {
                crate::agg::plan::host::inlines::sift_budget_check(
                    chk as u64,
                    wm,
                    c"the members of the scope keys".as_ptr(),
                    c"work_mem".as_ptr(),
                    ptr::null(),
                )?;
            }
            fd_set(m, FD_SIFTAGGMARKER_MEMBERS, u64::from(mm.n));
            let mut tc = SiftApArgs::default();
            tc.u[0] = 1;
            tc.u[1] = at_ty;
            tc.i[0] = 1;
            ap_op(103, &mut tc)?;
            let eq = tc.u[0];
            let mut oc = SiftApArgs::default();
            oc.u[0] = 4;
            oc.u[1] = eq;
            ap_op(102, &mut oc)?;
            let mut g2 = SiftApArgs::default();
            g2.u[0] = 2;
            ap_q(10, &mut g2);
            let idx_var = g2.u[7] & 0xFFFF_FFFF;
            let mut mv = SiftApArgs::default();
            mv.u[0] = 1;
            mv.u[1] = idx_var;
            mv.i[0] = mcol as i64;
            mv.u[2] = at_ty;
            mv.i[1] = at_tm as i64;
            mv.u[3] = at_coll;
            let vr = make_node_op(&mut mv)?;
            let mut ti = SiftApArgs::default();
            ti.u[0] = 0;
            ti.u[1] = at_ty;
            ap_op(101, &mut ti)?;
            let mut ca = SiftApArgs::default();
            ca.u[0] = 2;
            ca.p[0] = mm.member.cast();
            ca.i[0] = i64::from(mm.n);
            ca.u[1] = at_ty;
            ca.i[1] = ti.i[0];
            ca.u[2] = (ti.u[0] & 1) | ((ti.u[1] & 0xFF) << 8);
            ap_op(107, &mut ca)?;
            let arr_ty = tfn(60, get_array_type as *mut c_void, &[at_ty])?;
            let mut mc = SiftApArgs::default();
            mc.u[0] = 2;
            mc.u[1] = arr_ty;
            mc.i[0] = -1;
            mc.i[1] = -1;
            mc.u[3] = p2u(ca.p[0]);
            let cn = make_node_op(&mut mc)?;
            let args = list_op(6, vr, cn, 0, 0)?.p[0];
            let mut ms = SiftApArgs::default();
            ms.u[0] = 0;
            ms.u[1] = 11; // ScalarArrayOpExpr
            let sa = make_node_op(&mut ms)?;
            fd_set_batch(
                sa,
                [
                    (FD_SCALARARRAYOPEXPR_OPNO, eq),
                    (FD_SCALARARRAYOPEXPR_OPFUNCID, oc.u[0]),
                    (FD_SCALARARRAYOPEXPR_USEOR, 1),
                    (FD_SCALARARRAYOPEXPR_INPUTCOLLID, at_coll),
                ],
            );
            fd_set(sa, FD_SCALARARRAYOPEXPR_ARGS, p2u(args));
            fd_set(m, FD_SIFTAGGMARKER_QUAL, p2u(sa));
            let iq = list_op(0, u2p(fd_get(s, FD_SIFTAGGSPEC_INDEXQUAL)), sa, 0, 0)?.p[0];
            fd_set(s, FD_SIFTAGGSPEC_INDEXQUAL, p2u(iq));
            let rtr = fd_get(m, FD_SIFTAGGMARKER_ROUTER);
            if rtr != 0 {
                let (mut kp, mut tt) = (0i64, 0i64);
                tfn(
                    33,
                    u2p(fd_get(sc, FD_SIFTSCOPEOPS_ROUTER_COUNTS)),
                    &[
                        rtr,
                        p2u((&mut kp as *mut i64).cast()),
                        p2u((&mut tt as *mut i64).cast()),
                    ],
                )?;
                fd_set(m, FD_SIFTAGGMARKER_UNITS_SKIPPED, (tt - kp) as u64);
            }
            tfn(40, table_close as *mut c_void, &[p2u(hp), 0])?;
            tfn(40, index_close as *mut c_void, &[p2u(ix), 0])?;
        }
        10 => {
            let ar = a.p[0];
            fd_set(ar, FD_SIFTAGGFUSEARM_KEY_SET_N, a.i[0] as u64);
            let sp = fd_addr(ar, FD_SIFTAGGFUSEARM_KEY_SET_SPAN).cast::<[i64; 2]>();
            for i in 0..a.i[0] as usize {
                let lo = unsafe { *a.p[1].cast::<i64>().add(i) };
                let hi = unsafe { *a.p[2].cast::<i64>().add(i) };
                unsafe { *sp.add(i) = [lo, hi] };
            }
        }
        11 => {
            const CAP: usize = 128; // SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS
            let mut att = [0i32; CAP];
            let mut key = [0i32; CAP];
            let mut xd = [ptr::null::<c_void>(); CAP];
            let mut dm = [ptr::null::<c_void>(); CAP];
            let mut ps = [SiftStarPush {
                kind: 0,
                keys: ptr::null(),
                rows: ptr::null(),
                nkeys: 0,
                lo: 0,
                hi: 0,
                nranges: 0,
                ranges: ptr::null_mut(),
                empty: false,
            }; CAP];
            let np = tfn(
                375,
                sift_agg_star_attr_pushes as *mut c_void,
                &[
                    p2u(a.p[0]),
                    p2u(att.as_mut_ptr().cast()),
                    p2u(xd.as_mut_ptr().cast()),
                    p2u(dm.as_mut_ptr().cast()),
                    p2u(key.as_mut_ptr().cast()),
                    p2u(ps.as_mut_ptr().cast()),
                ],
            )? as usize;
            let nk = a.i[0] as usize;
            let ix = a.p[1];
            let sk_sz = struct_size(SZ_SCANKEYDATA) as usize;
            let out = mem_op(
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ((nk + 3 * np).max(1) * sk_sz) as u64,
                0,
                0,
            )?;
            if nk > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(a.p[2].cast::<u8>(), out.cast::<u8>(), nk * sk_sz)
                };
            }
            let mut no = nk;
            let mut fl = ptr::null_mut::<c_void>();
            let [rix, opfs, colls] = fd_batch(
                ix,
                [
                    FD_RELATIONDATA_RD_INDEX,
                    FD_RELATIONDATA_RD_OPFAMILY,
                    FD_RELATIONDATA_RD_INDCOLLATION,
                ],
            );
            let indnatts = fd_get(u2p(rix), FD_FORMDATA_PG_INDEX_INDNATTS) as i64;
            for i in 0..np {
                let ki = key[i] as u64;
                let at = arr_rw(
                    fd_addr(xd[i].cast_mut(), FD_SIFTAGGXDIM_FATT),
                    2,
                    ki,
                    false,
                    1,
                ) as i64;
                let ty = arr_rw(
                    fd_addr(xd[i].cast_mut(), FD_SIFTAGGXDIM_FTYPE),
                    4,
                    ki,
                    false,
                    0,
                );
                let ii = arr_rw(
                    fd_addr(dm[i].cast_mut(), FD_SIFTSTARDIM_SHAPE_KCLS),
                    4,
                    ki,
                    false,
                    0,
                ) == 0;
                let fm = if at >= 1 && at <= indnatts {
                    arr_rw(u2p(opfs), 4, (at - 1) as u64, false, 0)
                } else {
                    0
                };
                let opf_mem = |st: i64| -> Result<u64, SiftError> {
                    if fm == 0 {
                        return Ok(0);
                    }
                    let mut oa = SiftApArgs::default();
                    oa.u[0] = 10;
                    oa.u[1] = fm;
                    oa.u[2] = ty;
                    oa.u[3] = ty;
                    oa.i[0] = st;
                    ap_op(102, &mut oa)?;
                    Ok(oa.u[0])
                };
                let (eq, ge, le) = (opf_mem(3)?, opf_mem(4)?, opf_mem(2)?);
                let bd = ii && ps[i].kind != 0 && ge != 0 && le != 0;
                let in_ok = ps[i].kind == 1 && (!ii || u64::from(ps[i].nkeys) <= a.u[2]) && eq != 0;
                if !bd && !in_ok {
                    continue;
                }
                let coll = arr_rw(u2p(colls), 4, (at - 1) as u64, false, 0);
                let opcode = |opno: u64| -> Result<u64, SiftError> {
                    let mut oa = SiftApArgs::default();
                    oa.u[0] = 4;
                    oa.u[1] = opno;
                    ap_op(102, &mut oa)?;
                    Ok(oa.u[0])
                };
                if bd {
                    tfn(
                        367,
                        ScanKeyEntryInitialize as *mut c_void,
                        &[
                            p2u(out) + (no * sk_sz) as u64,
                            0,
                            at as u64,
                            4,
                            ty,
                            coll,
                            opcode(ge)?,
                            int_key_datum(ty as u32, ps[i].lo),
                        ],
                    )?;
                    no += 1;
                    tfn(
                        367,
                        ScanKeyEntryInitialize as *mut c_void,
                        &[
                            p2u(out) + (no * sk_sz) as u64,
                            0,
                            at as u64,
                            2,
                            ty,
                            coll,
                            opcode(le)?,
                            int_key_datum(ty as u32, ps[i].hi),
                        ],
                    )?;
                    no += 1;
                }
                if in_ok {
                    let nks = ps[i].nkeys as usize;
                    let vl = mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (nks.max(1) * 8) as u64,
                        0,
                        0,
                    )?
                    .cast::<u64>();
                    let nat = if !ii {
                        tfn(5, sift_agg_type_native as *mut c_void, &[ty])? != 0
                    } else {
                        false
                    };
                    let arena = if !ii {
                        fd_get(dm[i], FD_SIFTSTARDIM_ARENA)
                    } else {
                        0
                    };
                    let col_arr = if !ii {
                        u2p(arr_rw(
                            fd_addr(dm[i].cast_mut(), FD_SIFTSTARDIM_COL),
                            8,
                            ki,
                            false,
                            0,
                        ))
                        .cast::<u32>()
                    } else {
                        ptr::null()
                    };
                    let len_arr = if !ii {
                        u2p(arr_rw(
                            fd_addr(dm[i].cast_mut(), FD_SIFTSTARDIM_LEN),
                            8,
                            ki,
                            false,
                            0,
                        ))
                        .cast::<u32>()
                    } else {
                        ptr::null()
                    };
                    for j in 0..nks {
                        let d = if ii {
                            int_key_datum(ty as u32, unsafe { *ps[i].keys.add(j) })
                        } else {
                            let row = unsafe { *ps[i].rows.add(j) } as usize;
                            let ptr_j = arena + u64::from(unsafe { *col_arr.add(row) });
                            if nat {
                                tfn(
                                    26,
                                    cstring_to_text_with_len as *mut c_void,
                                    &[ptr_j, u64::from(unsafe { *len_arr.add(row) })],
                                )?
                            } else {
                                ptr_j
                            }
                        };
                        unsafe { *vl.add(j) = d };
                    }
                    let mut ti = SiftApArgs::default();
                    ti.u[0] = 0;
                    ti.u[1] = ty;
                    ap_op(101, &mut ti)?;
                    let mut ca = SiftApArgs::default();
                    ca.u[0] = 2;
                    ca.p[0] = vl.cast();
                    ca.i[0] = nks as i64;
                    ca.u[1] = ty;
                    ca.i[1] = ti.i[0];
                    ca.u[2] = (ti.u[0] & 1) | ((ti.u[1] & 0xFF) << 8);
                    ap_op(107, &mut ca)?;
                    // SK_SEARCHARRAY == 0x0020
                    tfn(
                        367,
                        ScanKeyEntryInitialize as *mut c_void,
                        &[
                            p2u(out) + (no * sk_sz) as u64,
                            0x0020,
                            at as u64,
                            3,
                            ty,
                            coll,
                            opcode(eq)?,
                            p2u(ca.p[0]),
                        ],
                    )?;
                    no += 1;
                }
                fl = crate::agg::plan::host::client::bms_op(
                    1,
                    fl,
                    ptr::null_mut(),
                    i64::from(att[i]),
                    0,
                )?;
            }
            unsafe { *a.p[3].cast::<c_int>() = no as c_int };
            let nfl = crate::agg::plan::host::client::bms_q(1, fl, ptr::null(), 0);
            tfn(
                40,
                sift_agg_star_set_key_filters as *mut c_void,
                &[p2u(a.p[0]), nfl],
            )?;
            a.p[0] = out;
        }
        12 => {
            let sc = u2p(fd_get(a.p[0], FD_SCOPEPLAN_SCOPE));
            match a.u[2] {
                0 => a.u[0] = tfn(0, u2p(fd_get(sc, FD_SIFTSCOPEOPS_READABLE)), &[p2u(a.p[1])])?,
                1 => {
                    let dr = fd_get(sc, FD_SIFTSCOPEOPS_DERIVED_READINESS);
                    let snap = tfn(69, GetActiveSnapshot as *mut c_void, &[])?;
                    a.u[0] = if dr != 0 {
                        tfn(370, u2p(dr), &[p2u(a.p[1]), p2u(a.p[2]), snap])?
                    } else {
                        tfn(
                            222,
                            u2p(fd_get(sc, FD_SIFTSCOPEOPS_READINESS)),
                            &[p2u(a.p[1]), snap],
                        )?
                    };
                }
                2 => {
                    a.i[0] =
                        tfn(56, u2p(fd_get(sc, FD_SIFTSCOPEOPS_NSCOPES)), &[p2u(a.p[1])])? as i64
                }
                _ => {
                    a.u[0] = u64::from(fd_get(sc, FD_SIFTSCOPEOPS_DERIVED_LAYOUT) != 0)
                        | (u64::from(fd_get(sc, FD_SIFTSCOPEOPS_DERIVED_READINESS) != 0) << 1)
                }
            }
        }
        13 => {
            let ops = a.p[0];
            match a.u[2] {
                0 => {
                    let rp = if !ops.is_null() {
                        fd_get(ops, FD_SIFTSTOREOPS_RANGE_PRUNE)
                    } else {
                        0
                    };
                    a.d[0] = if rp != 0 {
                        f64::from_bits(tfn(371, u2p(rp), &[a.u[3], p2u(a.p[1])])?)
                    } else {
                        1.0
                    };
                }
                1 => {
                    let pa = if !ops.is_null() {
                        fd_get(ops, FD_SIFTSTOREOPS_PREAGG)
                    } else {
                        0
                    };
                    let ans = if pa != 0 {
                        fd_get(u2p(pa), FD_SIFTPREAGGOPS_ANSWERED)
                    } else {
                        0
                    };
                    let jb = if !ops.is_null() {
                        fd_get(ops, FD_SIFTSTOREOPS_JSONB)
                    } else {
                        0
                    };
                    let utl = if jb != 0 {
                        fd_get(u2p(jb), FD_SIFTJSONBOPS_UNNEST_TWO_LEVEL)
                    } else {
                        0
                    };
                    a.u[0] = if ans != 0 {
                        1 | (u64::from(utl != 0) << 1)
                    } else {
                        0
                    };
                }
                2 => {
                    let pa = u2p(fd_get(ops, FD_SIFTSTOREOPS_PREAGG));
                    a.d[0] = f64::from_bits(tfn(
                        372,
                        u2p(fd_get(pa, FD_SIFTPREAGGOPS_ANSWERED)),
                        &[a.u[3], 0, p2u(a.p[1]), p2u(a.p[2])],
                    )?);
                }
                _ => {
                    let jb = if !ops.is_null() {
                        fd_get(ops, FD_SIFTSTOREOPS_JSONB)
                    } else {
                        0
                    };
                    a.u[0] = if jb != 0 {
                        let [pc, ic, ev] = fd_batch(
                            u2p(jb),
                            [
                                FD_SIFTJSONBOPS_PATH_CASTS,
                                FD_SIFTJSONBOPS_INT_CASTS,
                                FD_SIFTJSONBOPS_EXACT_VALUES,
                            ],
                        );
                        u64::from(pc != 0) | (u64::from(ic != 0) << 1) | (u64::from(ev != 0) << 2)
                    } else {
                        0
                    };
                }
            }
        }
        _ => return Ok(false),
    }
    let _ = (
        SiftScopeMembers {
            n: 0,
            member: ptr::null_mut(),
            nkeys: ptr::null_mut(),
        }
        .n,
        sift_store_ops_require as *const c_void,
        index_open as *const c_void,
        table_open as *const c_void,
        index_close as *const c_void,
        table_close as *const c_void,
        get_array_type as *const c_void,
        ap_op as *const c_void,
        ap_q as *const c_void,
        arr_rw as *const c_void,
        list_op as *const c_void,
        make_node_op as *const c_void,
    );
    Ok(true)
}
