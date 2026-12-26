#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{
    alloc_bytes, copy_string, host_op, pack, read_fields, scalar_op, unary_ast,
};

pub fn op_scope_part(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let sp = a.p[0];
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        14 => {
            let [sum, irel] = fd_batch(sp, [FD_SCOPEPLAN_SUMMARY, FD_SCOPEPLAN_IREL]);
            if sum != 0 {
                let mut ic = SiftApArgs::default();
                host_op!(ic, 103, u = [12], p = [u2p(sum)])?;
            }
            let mut rc = SiftApArgs::default();
            host_op!(rc, 103, u = [11], p = [u2p(irel)])?;
        }
        15 => {
            let [sum, irel] = fd_batch(sp, [FD_SCOPEPLAN_SUMMARY, FD_SCOPEPLAN_IREL]);
            a.i[0] = if sum != 0 {
                1
            } else {
                pack!(ap, p = [sp, u2p(irel)], u[2] = [2]);
                op_e(1, 12, ap)?.i[0]
            };
        }
        16 => {
            let mut st = SiftStatus::Ok;
            let mut eb = SiftErrBuf::default();
            // SAFETY: `holds_marker_walk` runs inside `ap_op(5, ...)`.
            let hm = unsafe { holds_marker_walk(a.p[0], ptr::null_mut(), &mut st, &mut eb) };
            let im = is_marker(a.p[0])?;
            *a = SiftPbLeafArgs::default().with_u(&[u64::from(hm), u64::from(im)]);
        }
        17 => {
            let sp_addr = fd_addr(a.p[0], FD_AGGPLAN_SPEC);
            let mut mk = u2p(fd_get(sp_addr, FD_SIFTAGGSPEC_MARKER));
            if mk.is_null() {
                mk = alloc_bytes(1, 64)?;
                fd_set(mk, FD_SIFTAGGMARKER_ORD, (-1i64) as u64);
                fd_set(sp_addr, FD_SIFTAGGSPEC_MARKER, p2u(mk));
            }
            if fd_get(mk, FD_SIFTAGGMARKER_WHY) == 0 {
                fd_set(mk, FD_SIFTAGGMARKER_WHY, p2u(a.p[1]));
            }
        }
        18 => {
            let [p, f] = [a.p[0], a.p[1]];
            read_fields!(
                p,
                ix = FD_AGGPLAN_INDEX,
                inf = FD_AGGPLAN_IN_FILTER,
                ops = FD_AGGPLAN_OPS,
                rl = FD_AGGPLAN_REL,
                rt = FD_AGGPLAN_ROOT,
                relid = FD_AGGPLAN_RELID
            );
            let mut rta = SiftApArgs::default();
            host_op!(rta, 201, u = [3, read::relopt_relid(rl)], p = [u2p(rt)])?;
            let rs = ix != 0
                && inf == 0
                && ops != 0
                && fd_get(u2p(ops), FD_SIFTSTOREOPS_SCOPE) != 0
                && fd_get(u2p(ops), FD_SIFTSTOREOPS_ZONE) != 0
                && (fd_get(rta.p[0], FD_RANGETBLENTRY_RELKIND) as u8) == b'r';
            let sp_addr = fd_addr(p, FD_AGGPLAN_SPEC);
            let mk = u2p(fd_get(sp_addr, FD_SIFTAGGSPEC_MARKER));
            let err_msg = |msg: &'static core::ffi::CStr| {
                SiftPbLeafArgs::default().with_p(&[msg.as_ptr().cast_mut().cast()])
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
            let fargs = u2p(read::func_args(f as u64));
            let nth_s = |i| {
                ast_op(
                    41,
                    u2p(list_ptr(fargs, i)),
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
                !n.is_null() && node_tags(n, false).1 == 7 && read::const_isnull(n as u64) == 0
            };
            if !is_c(a0) || !is_c(a1) || !is_c(a3) {
                *a = err_msg(c"scope index, name or keys are not constants");
                return Ok(());
            }
            if (read::const_value(a0 as u64) & 0xFFFF_FFFF) != relid {
                *a = err_msg(c"scope index is not the scanned index");
                return Ok(());
            }
            if read::const_type(a3 as u64) == 1016 {
                let aa = scalar_op(107, &[0, read::const_value(a3 as u64)])?;
                if aa.i[2] != 0 {
                    *a = err_msg(c"a scope key is NULL");
                    return Ok(());
                }
            }
            let mut col = 0i64;
            if !v.is_null()
                && node_tags(v, false).1 == 6
                && read::var_no(v as u64) == read::relopt_relid(rl)
                && read::var_levelsup(v as u64) == 0
            {
                let vatt = read::var_attno(v as u64) as i64;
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
            let io_a = scalar_op(103, &[20, relid])?;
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
                let ta = scalar_op(106, &[11, read::const_value(a1 as u64)])?;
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
                        let ly = alloc_bytes(
                            1,
                            crate::plan::host::client::struct_size(SZ_SIFTSCOPELAYOUT),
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
            host_op!(ic, 103, u = [12], p = [ir])?;
            if ord < 0 {
                *a = err_msg(if ord == -2 {
                    c"the scope summary of the index is not current"
                } else {
                    c"no scope of that name is declared on the member key"
                });
            } else {
                let m = if mk.is_null() {
                    let nm =
                        alloc_bytes(1, crate::plan::host::client::struct_size(SZ_SIFTAGGMARKER))?;
                    fd_set(sp_addr, FD_SIFTAGGSPEC_MARKER, p2u(nm));
                    nm
                } else {
                    mk
                };
                let ks_cp = unary_ast(20, a3, 0)?.p[0];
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
            read_fields!(
                a.p[0],
                ord = FD_SIFTAGGMARKER_ORD,
                mc = FD_SIFTAGGMARKER_MEMBER_COL,
                ks = FD_SIFTAGGMARKER_KEYS,
                why = FD_SIFTAGGMARKER_WHY,
                left = FD_SIFTAGGMARKER_LEFT
            );
            let l0 = list_op(10, ptr::null_mut(), ptr::null_mut(), ord as i64, 0)?.p[0];
            let l0 = list_op(1, l0, ptr::null_mut(), mc as i64, 0)?.p[0];
            let mk_s1 = |p: u64| -> Result<*mut c_void, SiftError> {
                if p == 0 {
                    return Ok(ptr::null_mut());
                }
                let mut ms = SiftApArgs::default();
                pack!(ms, u = [12, 1], p = [u2p(p)]);
                let s = make_node_op(&mut ms)?;
                Ok(list_op(5, s, ptr::null_mut(), 0, 0)?.p[0])
            };
            let mut la = SiftApArgs::default();
            host_op!(la, 1, u = [9], p = [l0, u2p(ks), mk_s1(why)?, mk_s1(left)?])?;
            a.p[0] = la.p[0];
        }
        20 => {
            let l = a.p[0];
            let m = alloc_bytes(1, 64)?;
            let l0 = u2p(list_ptr(l, 0));
            let s_of = |idx: i64| -> u64 {
                let sub = u2p(list_ptr(l, idx));
                if sub.is_null() {
                    return 0;
                }
                let mut sa = SiftApArgs::default();
                sa.u[0] = 3;
                sa.p[0] = u2p(list_ptr(sub, 0));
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
                    (FD_SIFTAGGMARKER_KEYS, list_ptr(l, 1)),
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
            read_fields!(
                m,
                ord = FD_SIFTAGGMARKER_ORD,
                ks = FD_SIFTAGGMARKER_KEYS,
                qual = FD_SIFTAGGMARKER_QUAL,
                mems = FD_SIFTAGGMARKER_MEMBERS,
                us = FD_SIFTAGGMARKER_UNITS_SKIPPED,
                why = FD_SIFTAGGMARKER_WHY,
                left = FD_SIFTAGGMARKER_LEFT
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
                host_op!(io_a, 103, u = [20, a.u[1]], i = [1])?;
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
                let mp = copy_string(msg.as_ptr().cast_mut().cast())?;
                exp_txt(c"Scope Index", mp)?;
                let mut ic = SiftApArgs::default();
                host_op!(ic, 103, u = [12], p = [ix], i = [1])?;
                let ck = tfn(56, sift_agg_scope_const_keys as *mut c_void, &[ks])? as i64;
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
            let br = unary_ast(41, a.p[1], 0)?.p[0];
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
            *a = SiftPbLeafArgs::default()
                .with_u(&[u64::from(is_v)])
                .with_i(&[ic, pc]);
        }
        24 => fd_set(sp, FD_SCOPEPLAN_SPEC_MEMBER_ROLLUP, 1),
        25 => {
            let mut io_a = SiftApArgs::default();
            host_op!(io_a, 103, u = [20, a.u[1]], i = [1])?;
            let buf = alloc_bytes(0, 192 * 8)?;
            let mut cnt = 0i64;
            let has_ss = collect_legs_buf(io_a.p[0], buf.cast(), &mut cnt)?;
            let mut ic = SiftApArgs::default();
            host_op!(ic, 103, u = [12], p = [io_a.p[0]], i = [1])?;
            *a = SiftPbLeafArgs::default()
                .with_p(&[buf])
                .with_u(&[u64::from(has_ss)])
                .with_i(&[cnt]);
        }
        26 => {
            host_op!(ap, 103, u = [7, a.u[1]])?;
            a.u[0] = ap.u[0];
        }
        27 => {
            let rt = a.p[0];
            a.p[0] = ptr::null_mut();
            let ecs = u2p(fd_get(rt, FD_PLANNERINFO_EQ_CLASSES));
            let s2 = bms_op(0, ptr::null_mut(), ptr::null_mut(), a.i[2], 0)?;
            for i in 0..list_length(ecs) as i64 {
                let ms = u2p(fd_get(
                    u2p(list_ptr(ecs, i)),
                    FD_EQUIVALENCECLASS_EC_MEMBERS,
                ));
                let (mut ky, mut ot) = (ptr::null_mut(), ptr::null_mut());
                for j in 0..list_length(ms) as i64 {
                    let em = u2p(list_ptr(ms, j));
                    let [ex, er] = fd_batch(
                        em,
                        [FD_EQUIVALENCEMEMBER_EM_EXPR, FD_EQUIVALENCEMEMBER_EM_RELIDS],
                    );
                    let v = unary_ast(41, u2p(ex), 0)?.p[0];
                    if node_tags(v, false).1 == 6
                        && read::var_no(v as u64) == a.i[1] as u64
                        && read::var_attno(v as u64) as i64 == a.i[0]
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
                    a.p[0] = copy_string(msg.as_ptr().cast_mut().cast())?;
                    return Ok(());
                }
            }
        }
        28 => {
            let [ji, ab] = fd_batch(
                a.p[0],
                [FD_PLANNERINFO_JOIN_INFO_LIST, FD_PLANNERINFO_ALL_BASERELS],
            );
            *a = SiftPbLeafArgs::default().with_p(&[u2p(ji), u2p(ab)]);
        }
        29 => {
            let [sr, jt] = fd_batch(
                a.p[0],
                [
                    FD_SPECIALJOININFO_SYN_RIGHTHAND,
                    FD_SPECIALJOININFO_JOINTYPE,
                ],
            );
            *a = SiftPbLeafArgs::default().with_p(&[u2p(sr)]).with_u(&[jt]);
        }
        30 => {
            let ecs = u2p(fd_get(a.p[0], FD_PLANNERINFO_EQ_CLASSES));
            for i in 0..list_length(ecs) as i64 {
                let ec = u2p(list_ptr(ecs, i));
                read_fields!(
                    ec,
                    hc = FD_EQUIVALENCECLASS_EC_HAS_CONST,
                    hv = FD_EQUIVALENCECLASS_EC_HAS_VOLATILE,
                    ms = FD_EQUIVALENCECLASS_EC_MEMBERS
                );
                if hc != 0 || hv != 0 {
                    continue;
                }
                let (mut ky, mut ot) = (false, false);
                for j in 0..list_length(u2p(ms)) as i64 {
                    let v = ast_op(
                        41,
                        u2p(fd_get(
                            u2p(list_ptr(u2p(ms), j)),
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
                    if node_tags(v, false).1 == 6 && read::var_levelsup(v as u64) == 0 {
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
