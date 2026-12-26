#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn op_scope_part(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let sp = a.p[0];
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        14 => {
            let [sum, irel] = fd_batch(sp, [FD_SCOPEPLAN_SUMMARY, FD_SCOPEPLAN_IREL]);
            if sum != 0 {
                let mut ic = SiftApArgs::default();
                ic.u[0] = 12;
                ic.p[0] = u2p(sum);
                ap_op(103, &mut ic)?;
            }
            let mut rc = SiftApArgs::default();
            rc.u[0] = 11;
            rc.p[0] = u2p(irel);
            ap_op(103, &mut rc)?;
        }
        15 => {
            let [sum, irel] = fd_batch(sp, [FD_SCOPEPLAN_SUMMARY, FD_SCOPEPLAN_IREL]);
            a.i[0] = if sum != 0 {
                1
            } else {
                ap.p[0] = sp;
                ap.p[1] = u2p(irel);
                ap.u[2] = 2;
                op_e(1, 12, ap)?.i[0]
            };
        }
        16 => {
            let mut st = SiftStatus::Ok;
            let mut eb = SiftErrBuf::default();
            // SAFETY: `holds_marker_walk` runs inside `ap_op(5, ...)`.
            let hm = unsafe { holds_marker_walk(a.p[0], ptr::null_mut(), &mut st, &mut eb) };
            let im = is_marker(a.p[0])?;
            *a = SiftPbLeafArgs {
                u: [u64::from(hm), u64::from(im), 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
        }
        17 => {
            let sp_addr = fd_addr(a.p[0], FD_AGGPLAN_SPEC);
            let mut mk = u2p(fd_get(sp_addr, FD_SIFTAGGSPEC_MARKER));
            if mk.is_null() {
                mk = mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    64,
                    0,
                    0,
                )?;
                fd_set(mk, FD_SIFTAGGMARKER_ORD, (-1i64) as u64);
                fd_set(sp_addr, FD_SIFTAGGSPEC_MARKER, p2u(mk));
            }
            if fd_get(mk, FD_SIFTAGGMARKER_WHY) == 0 {
                fd_set(mk, FD_SIFTAGGMARKER_WHY, p2u(a.p[1]));
            }
        }
        18 => {
            let [p, f] = [a.p[0], a.p[1]];
            let [ix, inf, ops, rl, rt, relid] = fd_batch(
                p,
                [
                    FD_AGGPLAN_INDEX,
                    FD_AGGPLAN_IN_FILTER,
                    FD_AGGPLAN_OPS,
                    FD_AGGPLAN_REL,
                    FD_AGGPLAN_ROOT,
                    FD_AGGPLAN_RELID,
                ],
            );
            let mut rta = SiftApArgs::default();
            rta.u[0] = 3;
            rta.p[0] = u2p(rt);
            rta.u[1] = fd_get(u2p(rl), FD_RELOPTINFO_RELID);
            ap_op(201, &mut rta)?;
            let rs = ix != 0
                && inf == 0
                && ops != 0
                && fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE) != 0
                && fd_get(u2p(ops), FD_SIFTSTOREOPS_ZONE) != 0
                && (fd_get(rta.p[0], FD_RANGETBLENTRY_RELKIND) as u8) == b'r';
            let sp_addr = fd_addr(p, FD_AGGPLAN_SPEC);
            let mk = u2p(fd_get(sp_addr, FD_SIFTAGGSPEC_MARKER));
            let err_msg = |msg: &'static core::ffi::CStr| SiftPbLeafArgs {
                p: [
                    msg.as_ptr().cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                ..Default::default()
            };
            if !rs {
                *a = err_msg(c"the scan reads no scope");
                return Ok(());
            }
            if a.u[1] == 0 {
                *a = err_msg(c"scope qual inside another expression");
                return Ok(());
            }
            if !mk.is_null() && (fd_get(mk, FD_SIFTAGGMARKER_ORD) as i64) >= 0 {
                if fd_get(mk, FD_SIFTAGGMARKER_LEFT) == 0 {
                    fd_set(
                        mk,
                        FD_SIFTAGGMARKER_LEFT,
                        p2u(c"second scope qual: a scan reads one scope".as_ptr().cast()),
                    );
                }
                *a = SiftPbLeafArgs::default();
                return Ok(());
            }
            let fargs = u2p(fd_get(f, FD_FUNCEXPR_ARGS));
            let nth_s = |i| {
                ast_op(
                    41,
                    u2p(list_q(1, fargs, i, ptr::null_mut(), 0)),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                )
                .map(|r| r.p[0])
            };
            let (a0, a1, v, a3) = (nth_s(0)?, nth_s(1)?, nth_s(2)?, nth_s(3)?);
            let is_c = |n: *mut c_void| {
                !n.is_null() && node_tags(n, false).1 == 7 && fd_get(n, FD_CONST_CONSTISNULL) == 0
            };
            if !is_c(a0) || !is_c(a1) || !is_c(a3) {
                *a = err_msg(c"scope index, name or keys are not constants");
                return Ok(());
            }
            if (fd_get(a0, FD_CONST_CONSTVALUE) & 0xFFFF_FFFF) != relid {
                *a = err_msg(c"scope index is not the scanned index");
                return Ok(());
            }
            if fd_get(a3, FD_CONST_CONSTTYPE) == 1016 {
                let mut aa = SiftApArgs::default();
                aa.u[0] = 0;
                aa.u[1] = fd_get(a3, FD_CONST_CONSTVALUE);
                ap_op(107, &mut aa)?;
                if aa.i[2] != 0 {
                    *a = err_msg(c"a scope key is NULL");
                    return Ok(());
                }
            }
            let mut col = 0i64;
            if !v.is_null()
                && node_tags(v, false).1 == 6
                && fd_get(v, FD_VAR_VARNO) == fd_get(u2p(rl), FD_RELOPTINFO_RELID)
                && fd_get(v, FD_VAR_VARLEVELSUP) == 0
            {
                let vatt = fd_get(v, FD_VAR_VARATTNO) as i64;
                let [nc, ik] = fd_batch(
                    u2p(ix),
                    [FD_INDEXOPTINFO_NCOLUMNS, FD_INDEXOPTINFO_INDEXKEYS],
                );
                for i in 0..nc as i64 {
                    if arr_rw(u2p(ik), 4, i as u64, false, 1) as i64 == vatt {
                        col = i + 1;
                        break;
                    }
                }
            }
            if col == 0 {
                *a = err_msg(c"member key is not a column of the scanned index");
                return Ok(());
            }
            let mut io_a = SiftApArgs::default();
            io_a.u[0] = 20;
            io_a.u[1] = relid;
            ap_op(103, &mut io_a)?;
            let ir = io_a.p[0];
            let sc_ops = fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE);
            let mut ord = -1i64;
            if tfn(
                0,
                u2p(fd_get(u2p(sc_ops), FD_SIFTSCOPEOPS_READABLE)),
                &[p2u(ir)],
            )? == 0
            {
                ord = -2;
            } else {
                let ss = u2p(tfn(21, sift_scope_specs as *mut c_void, &[p2u(ir)])?);
                let mut ta = SiftApArgs::default();
                ta.u[0] = 11;
                ta.u[1] = fd_get(a1, FD_CONST_CONSTVALUE);
                ap_op(106, &mut ta)?;
                let kn = unsafe { CStr::from_ptr(ta.p[0].cast()) }.to_bytes();
                let nsp = if ss.is_null() {
                    0
                } else {
                    fd_get(ss, FD_SIFTSCOPESPECS_N) as i64
                };
                for o in 0..nsp {
                    let s_o = u2p(arr_rw(
                        fd_addr(ss, FD_SIFTSCOPESPECS_S),
                        8,
                        o as u64,
                        false,
                        0,
                    ));
                    let sn = fd_get(s_o, FD_SIFTSCOPESPEC_KEY_NAME);
                    if sn != 0 && unsafe { CStr::from_ptr(u2p(sn).cast()) }.to_bytes() == kn {
                        let ly = mem_op(
                            1,
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            crate::agg_plan_ffi::ap_host::struct_size(SZ_SIFTSCOPELAYOUT),
                            0,
                            0,
                        )?;
                        if tfn(97, ptr::null_mut(), &[sc_ops, p2u(ir), o as u64, p2u(ly)])? != 0
                            && fd_get(ly, FD_SIFTSCOPELAYOUT_MEMBER_COL) as i64 == col
                        {
                            ord = o;
                        }
                        let _ = mem_op(3, ly, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                        break;
                    }
                }
            }
            let mut ic = SiftApArgs::default();
            ic.u[0] = 12;
            ic.p[0] = ir;
            ap_op(103, &mut ic)?;
            if ord < 0 {
                *a = err_msg(if ord == -2 {
                    c"the scope summary of the index is not current"
                } else {
                    c"no scope of that name is declared on the member key"
                });
            } else {
                let m = if mk.is_null() {
                    let nm = mem_op(
                        1,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        crate::agg_plan_ffi::ap_host::struct_size(SZ_SIFTAGGMARKER),
                        0,
                        0,
                    )?;
                    fd_set(sp_addr, FD_SIFTAGGSPEC_MARKER, p2u(nm));
                    nm
                } else {
                    mk
                };
                let ks_cp = ast_op(20, a3, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                fd_set_batch(
                    m,
                    [
                        (FD_SIFTAGGMARKER_ORD, ord as u64),
                        (FD_SIFTAGGMARKER_MEMBER_COL, col as u64),
                        (FD_SIFTAGGMARKER_KEYS, p2u(ks_cp)),
                    ],
                );
                a.u[0] = 1;
            }
        }
        19 => {
            let [ord, mc, ks, why, left] = fd_batch(
                a.p[0],
                [
                    FD_SIFTAGGMARKER_ORD,
                    FD_SIFTAGGMARKER_MEMBER_COL,
                    FD_SIFTAGGMARKER_KEYS,
                    FD_SIFTAGGMARKER_WHY,
                    FD_SIFTAGGMARKER_LEFT,
                ],
            );
            let l0 = list_op(10, ptr::null_mut(), ptr::null_mut(), ord as i64, 0)?.p[0];
            let l0 = list_op(1, l0, ptr::null_mut(), mc as i64, 0)?.p[0];
            let mk_s1 = |p: u64| -> Result<*mut c_void, SiftError> {
                if p == 0 {
                    return Ok(ptr::null_mut());
                }
                let mut ms = SiftApArgs::default();
                ms.u[0] = 12;
                ms.p[0] = u2p(p);
                ms.u[1] = 1;
                let s = make_node_op(&mut ms)?;
                Ok(list_op(5, s, ptr::null_mut(), 0, 0)?.p[0])
            };
            let mut la = SiftApArgs::default();
            la.u[0] = 9;
            la.p[0] = l0;
            la.p[1] = u2p(ks);
            la.p[2] = mk_s1(why)?;
            la.p[3] = mk_s1(left)?;
            ap_op(1, &mut la)?;
            a.p[0] = la.p[0];
        }
        20 => {
            let l = a.p[0];
            let m = mem_op(
                1,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                64,
                0,
                0,
            )?;
            let l0 = u2p(list_q(1, l, 0, ptr::null_mut(), 0));
            let s_of = |idx: i64| -> u64 {
                let sub = u2p(list_q(1, l, idx, ptr::null_mut(), 0));
                if sub.is_null() {
                    return 0;
                }
                let mut sa = SiftApArgs::default();
                sa.u[0] = 3;
                sa.p[0] = u2p(list_q(1, sub, 0, ptr::null_mut(), 0));
                ap_q(11, &mut sa)
            };
            fd_set_batch(
                m,
                [
                    (FD_SIFTAGGMARKER_ORD, list_q(2, l0, 0, ptr::null_mut(), 0)),
                    (
                        FD_SIFTAGGMARKER_MEMBER_COL,
                        list_q(2, l0, 1, ptr::null_mut(), 0),
                    ),
                    (FD_SIFTAGGMARKER_KEYS, list_q(1, l, 1, ptr::null_mut(), 0)),
                    (FD_SIFTAGGMARKER_WHY, s_of(2)),
                ],
            );
            fd_set(m, FD_SIFTAGGMARKER_LEFT, s_of(3));
            a.p[0] = m;
        }
        21 => {
            ap.p = a.p;
            ap.i = a.i;
            let _ = op_e(1, 9, ap)?;
        }
        22 => {
            let [m, es] = [a.p[0], a.p[1]];
            if m.is_null() {
                return Ok(());
            }
            let [ord, ks, qual, mems, us, why, left] = fd_batch(
                m,
                [
                    FD_SIFTAGGMARKER_ORD,
                    FD_SIFTAGGMARKER_KEYS,
                    FD_SIFTAGGMARKER_QUAL,
                    FD_SIFTAGGMARKER_MEMBERS,
                    FD_SIFTAGGMARKER_UNITS_SKIPPED,
                    FD_SIFTAGGMARKER_WHY,
                    FD_SIFTAGGMARKER_LEFT,
                ],
            );
            let exp_txt = |k: &'static core::ffi::CStr, v: *mut c_void| -> Result<(), SiftError> {
                let mut ea = SiftApArgs::default();
                ea.u[0] = 20;
                ea.p[0] = es;
                ea.p[1] = k.as_ptr().cast_mut().cast();
                ea.p[2] = v;
                ap_op(201, &mut ea)
            };
            let exp_int = |k: &'static core::ffi::CStr, v: i64| -> Result<(), SiftError> {
                let mut ea = SiftApArgs::default();
                ea.u[0] = 21;
                ea.p[0] = es;
                ea.p[1] = k.as_ptr().cast_mut().cast();
                ea.i[0] = v;
                ap_op(201, &mut ea)
            };
            if (ord as i64) >= 0 {
                let mut io_a = SiftApArgs::default();
                io_a.u[0] = 20;
                io_a.u[1] = a.u[1];
                io_a.i[0] = 1;
                ap_op(103, &mut io_a)?;
                let ix = io_a.p[0];
                let mut rn = SiftApArgs::default();
                rn.u[0] = 6;
                rn.i[0] = 5;
                rn.u[2] = 27;
                rn.p[0] = ix;
                ap_op(304, &mut rn)?;
                let ss = u2p(tfn(21, sift_scope_specs as *mut c_void, &[p2u(ix)])?);
                let s_o = u2p(arr_rw(fd_addr(ss, FD_SIFTSCOPESPECS_S), 8, ord, false, 0));
                let rns = unsafe { CStr::from_ptr(u2p(rn.u[0]).cast()) }
                    .to_str()
                    .unwrap_or("");
                let kns =
                    unsafe { CStr::from_ptr(u2p(fd_get(s_o, FD_SIFTSCOPESPEC_KEY_NAME)).cast()) }
                        .to_str()
                        .unwrap_or("");
                let msg = format!("{rns} ({kns})\0");
                let mp = mem_op(
                    4,
                    msg.as_ptr().cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?;
                exp_txt(c"Scope Index", mp)?;
                let mut ic = SiftApArgs::default();
                ic.u[0] = 12;
                ic.p[0] = ix;
                ic.i[0] = 1;
                ap_op(103, &mut ic)?;
                let ck = tfn(62, sift_agg_scope_const_keys as *mut c_void, &[ks])? as i64;
                exp_int(c"Scope Key Count", ck)?;
                exp_txt(
                    c"Scope Row Matching",
                    c"Once per member".as_ptr().cast_mut().cast(),
                )?;
                if fd_get(es, FD_EXPLAINSTATE_ANALYZE) != 0 && qual != 0 {
                    exp_int(c"Scope Members", mems as i64)?;
                    exp_int(c"Scope Storage Units Skipped", us as i64)?;
                }
            }
            if (ord as i64) < 0 && why != 0 {
                exp_txt(c"Scope Fallback", u2p(why))?;
            }
            if left != 0 {
                exp_txt(c"Remaining Scope Filter", u2p(left))?;
            }
        }
        23 => {
            let br = ast_op(41, a.p[1], ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
            let is_v = !br.is_null() && node_tags(br, false).1 == 6;
            let ic = if is_v {
                tfn(
                    58,
                    sift_agg_scope_index_col as *mut c_void,
                    &[p2u(sp), p2u(br)],
                )? as i64
            } else {
                0
            };
            let pc = tfn(
                58,
                sift_agg_scope_period_col as *mut c_void,
                &[p2u(sp), p2u(a.p[1])],
            )? as i64;
            *a = SiftPbLeafArgs {
                u: [u64::from(is_v), 0, 0, 0, 0, 0, 0, 0],
                i: [ic, pc, 0, 0],
                ..Default::default()
            };
        }
        24 => fd_set(sp, FD_SCOPEPLAN_SPEC_MEMBER_ROLLUP, 1),
        25 => {
            let mut io_a = SiftApArgs::default();
            io_a.u[0] = 20;
            io_a.u[1] = a.u[1];
            io_a.i[0] = 1;
            ap_op(103, &mut io_a)?;
            let buf = mem_op(
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                192 * 8,
                0,
                0,
            )?;
            let mut cnt = 0i64;
            let has_ss = collect_legs_buf(io_a.p[0], buf.cast(), &mut cnt)?;
            let mut ic = SiftApArgs::default();
            ic.u[0] = 12;
            ic.p[0] = io_a.p[0];
            ic.i[0] = 1;
            ap_op(103, &mut ic)?;
            *a = SiftPbLeafArgs {
                p: [
                    buf,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [u64::from(has_ss), 0, 0, 0, 0, 0, 0, 0],
                i: [cnt, 0, 0, 0],
                ..Default::default()
            };
        }
        26 => {
            ap.u[0] = 7;
            ap.u[1] = a.u[1];
            ap_op(103, &mut ap)?;
            a.u[0] = ap.u[0];
        }
        27 => {
            let rt = a.p[0];
            a.p[0] = ptr::null_mut();
            let ecs = u2p(fd_get(rt, FD_PLANNERINFO_EQ_CLASSES));
            let s2 = bms_op(0, ptr::null_mut(), ptr::null_mut(), a.i[2], 0)?;
            for i in 0..list_q(0, ecs, 0, ptr::null_mut(), 0) as i64 {
                let ms = u2p(fd_get(
                    u2p(list_q(1, ecs, i, ptr::null_mut(), 0)),
                    FD_EQUIVALENCECLASS_EC_MEMBERS,
                ));
                let (mut ky, mut ot) = (ptr::null_mut(), ptr::null_mut());
                for j in 0..list_q(0, ms, 0, ptr::null_mut(), 0) as i64 {
                    let em = u2p(list_q(1, ms, j, ptr::null_mut(), 0));
                    let [ex, er] = fd_batch(
                        em,
                        [FD_EQUIVALENCEMEMBER_EM_EXPR, FD_EQUIVALENCEMEMBER_EM_RELIDS],
                    );
                    let v = ast_op(41, u2p(ex), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                    if node_tags(v, false).1 == 6
                        && fd_get(v, FD_VAR_VARNO) == a.i[1] as u64
                        && fd_get(v, FD_VAR_VARATTNO) as i64 == a.i[0]
                    {
                        ky = u2p(ex);
                    } else if bms_q(6, u2p(er), s2, 0) != 0 && node_tags(v, false).1 != 6 {
                        ot = u2p(ex);
                    }
                }
                if !ky.is_null() && !ot.is_null() {
                    let dk = u2p(tfn(
                        24,
                        sift_agg_deparse_planning as *mut c_void,
                        &[p2u(rt), p2u(ky), 1],
                    )?);
                    let do_ = u2p(tfn(
                        24,
                        sift_agg_deparse_planning as *mut c_void,
                        &[p2u(rt), p2u(ot), 1],
                    )?);
                    let s1 = unsafe { CStr::from_ptr(dk.cast()) }.to_str().unwrap_or("");
                    let s2s = unsafe { CStr::from_ptr(do_.cast()) }.to_str().unwrap_or("");
                    let msg = format!("({s1} = {s2s})\0");
                    a.p[0] = mem_op(
                        4,
                        msg.as_ptr().cast_mut().cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        0,
                    )?;
                    return Ok(());
                }
            }
        }
        28 => {
            let [ji, ab] = fd_batch(
                a.p[0],
                [FD_PLANNERINFO_JOIN_INFO_LIST, FD_PLANNERINFO_ALL_BASERELS],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(ji),
                    u2p(ab),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                ..Default::default()
            };
        }
        29 => {
            let [sr, jt] = fd_batch(
                a.p[0],
                [
                    FD_SPECIALJOININFO_SYN_RIGHTHAND,
                    FD_SPECIALJOININFO_JOINTYPE,
                ],
            );
            *a = SiftPbLeafArgs {
                p: [
                    u2p(sr),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                ],
                u: [jt, 0, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
        }
        30 => {
            let ecs = u2p(fd_get(a.p[0], FD_PLANNERINFO_EQ_CLASSES));
            for i in 0..list_q(0, ecs, 0, ptr::null_mut(), 0) as i64 {
                let ec = u2p(list_q(1, ecs, i, ptr::null_mut(), 0));
                let [hc, hv, ms] = fd_batch(
                    ec,
                    [
                        FD_EQUIVALENCECLASS_EC_HAS_CONST,
                        FD_EQUIVALENCECLASS_EC_HAS_VOLATILE,
                        FD_EQUIVALENCECLASS_EC_MEMBERS,
                    ],
                );
                if hc != 0 || hv != 0 {
                    continue;
                }
                let (mut ky, mut ot) = (false, false);
                for j in 0..list_q(0, u2p(ms), 0, ptr::null_mut(), 0) as i64 {
                    let v = ast_op(
                        41,
                        u2p(fd_get(
                            u2p(list_q(1, u2p(ms), j, ptr::null_mut(), 0)),
                            FD_EQUIVALENCEMEMBER_EM_EXPR,
                        )),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        0,
                        0,
                    )?
                    .p[0];
                    if node_tags(v, false).1 == 6 && fd_get(v, FD_VAR_VARLEVELSUP) == 0 {
                        let [vn, va] = fd_batch(v, [FD_VAR_VARNO, FD_VAR_VARATTNO]);
                        ky |= vn == a.i[1] as u64 && va as i64 == a.i[0];
                        ot |= vn != a.i[1] as u64;
                    }
                }
                if ky && ot {
                    a.u[0] = 1;
                    return Ok(());
                }
            }
            a.u[0] = 0;
        }
        _ => {}
    }
    Ok(())
}
