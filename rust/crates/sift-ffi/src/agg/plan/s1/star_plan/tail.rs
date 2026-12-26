#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(crate) fn star_plan_leaf_part(io: &mut S1Io) -> Result<u64, SiftError> {
    let sub = io.i[0];
    let [a0, a1, a2, a3, a4, a5] = io.a;
    let i1 = io.i[1];
    let mut ap = SiftApArgs::default();
    match sub {
        34 => {
            if i1 == 0 {
                let sh = mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    struct_size(SZ_SIFTAGGJOINSHAPE),
                    0,
                    0,
                )?;
                fd_set_batch(
                    sh,
                    [
                        (FD_SIFTAGGJOINSHAPE_FACT, a0),
                        (FD_SIFTAGGJOINSHAPE_ND, a1),
                        (FD_SIFTAGGJOINSHAPE_ND, a1),
                        (FD_SIFTAGGJOINSHAPE_ND, a1),
                    ],
                );
                Ok(p2u(sh))
            } else if i1 == 1 {
                let dm = u2p(p2u(fd_addr(u2p(a0), FD_SIFTAGGJOINSHAPE_DIM))
                    + a1 * struct_size(SZ_SIFTAGGJOINDIM));
                // SAFETY: `dm` points to a writable `SiftAggJoinDim` entry.
                unsafe {
                    ptr::write_bytes(dm.cast::<u8>(), 0, struct_size(SZ_SIFTAGGJOINDIM) as usize)
                };
                fd_set_batch(
                    dm,
                    [
                        (FD_SIFTAGGJOINDIM_REL, a2),
                        (
                            FD_SIFTAGGJOINDIM_RELS,
                            fd_get(u2p(a2), FD_RELOPTINFO_RELIDS),
                        ),
                        (FD_SIFTAGGJOINDIM_MODE, a3),
                        (FD_SIFTAGGJOINDIM_NKEYS, a4),
                    ],
                );
                Ok(0)
            } else if i1 == 2 {
                let dm = u2p(p2u(fd_addr(u2p(a0), FD_SIFTAGGJOINSHAPE_DIM))
                    + a1 * struct_size(SZ_SIFTAGGJOINDIM));
                arr_rw(fd_addr(dm, FD_SIFTAGGJOINDIM_KEY), 8, a2, true, a3);
                arr_rw(fd_addr(dm, FD_SIFTAGGJOINDIM_PROBE), 8, a2, true, a4);
                arr_rw(
                    fd_addr(dm, FD_SIFTAGGJOINDIM_KOPNO),
                    4,
                    a2,
                    true,
                    a5 & 0xFFFF_FFFF,
                );
                arr_rw(fd_addr(dm, FD_SIFTAGGJOINDIM_KCOLL), 4, a2, true, a5 >> 32);
                Ok(0)
            } else {
                let mut nr: *mut c_void = ptr::null_mut();
                let mut ce = false;
                let er = tfn(
                    158,
                    sift_agg_join_fact_empty_reads as *mut c_void,
                    &[
                        a0,
                        a1,
                        a2,
                        a3,
                        a4,
                        p2u((&mut nr as *mut *mut c_void).cast()),
                        p2u((&mut ce as *mut bool).cast()),
                    ],
                )?;
                io.out[1] = u64::from(ce);
                io.out[2] = p2u(nr);
                Ok(er)
            }
        }
        35 => {
            if i1 == 0 {
                let gd = mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    16 * struct_size(SZ_SIFTAGGGUARDDIM),
                    0,
                    0,
                )?;
                Ok(p2u(gd))
            } else if i1 == 1 {
                let dm = u2p(a0 + a1 * struct_size(SZ_SIFTAGGGUARDDIM));
                // SAFETY: `dm` points to a writable `SiftAggGuardDim` entry.
                unsafe {
                    ptr::write_bytes(dm.cast::<u8>(), 0, struct_size(SZ_SIFTAGGGUARDDIM) as usize)
                };
                fd_set_batch(
                    dm,
                    [
                        (
                            FD_SIFTAGGGUARDDIM_RELS,
                            fd_get(u2p(a2), FD_RELOPTINFO_RELIDS),
                        ),
                        (FD_SIFTAGGGUARDDIM_MODE, a3),
                        (FD_SIFTAGGGUARDDIM_NKEYS, a4),
                        (FD_SIFTAGGGUARDDIM_NKEYS, a4),
                    ],
                );
                Ok(0)
            } else if i1 == 2 {
                let dm = u2p(a0 + a1 * struct_size(SZ_SIFTAGGGUARDDIM));
                arr_rw(fd_addr(dm, FD_SIFTAGGGUARDDIM_KEYS), 8, a2, true, a3);
                Ok(0)
            } else {
                let rids = fd_get(u2p(a2), FD_RELOPTINFO_RELIDS);
                if tfn(1, sift_agg_join_dim_quals_raise as *mut c_void, &[a0, rids])? == 0 {
                    return Ok(1);
                }
                let (mut gd, mut ga) = (0u32, 0u32);
                let ok = tfn(
                    159,
                    sift_agg_join_dim_guards as *mut c_void,
                    &[
                        a0,
                        a1,
                        rids,
                        a3,
                        a4,
                        a4,
                        p2u((&mut gd as *mut u32).cast()),
                        p2u((&mut ga as *mut u32).cast()),
                    ],
                )?;
                if ok != 0 {
                    io.out[1] = u64::from(gd);
                    io.out[2] = u64::from(ga);
                }
                Ok(ok)
            }
        }
        36 => {
            let dt = fd_get(u2p(a3), FD_VAR_VARTYPE);
            let mut r_out = 0.0f64;
            let mut ok_out = false;
            let b = tfn(
                160,
                sift_agg_dim_dense_bytes as *mut c_void,
                &[
                    a0,
                    a1,
                    a5 & 0xFFFF_FFFF,
                    a5 >> 32,
                    a2,
                    dt,
                    a4,
                    p2u((&mut r_out as *mut f64).cast()),
                    p2u((&mut ok_out as *mut bool).cast()),
                ],
            )?;
            io.out[1] = r_out.to_bits();
            io.out[2] = u64::from(ok_out);
            Ok(b)
        }
        37 => {
            let rows = f64::from_bits(fd_get(u2p(a0), FD_RELOPTINFO_ROWS));
            let msg =
                format!("a limited lookup table ({rows:.0} rows) passes its share of work_mem\0");
            let p = mem_op(
                4,
                msg.as_ptr().cast_mut().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                0,
            )?;
            tfn(
                72,
                sift_agg_arm_refused_by as *mut c_void,
                &[p2u(c"single".as_ptr().cast()), 12, p2u(p)],
            )?;
            Ok(0)
        }
        38 => tfn(
            101,
            sift_agg_dim_path as *mut c_void,
            &[a0, a1, a2, a5 & 0xFFFF_FFFF, a5 >> 32, a3, a4],
        ),
        39 => {
            let g = tfn(
                116,
                sift_agg_lookups_guess as *mut c_void,
                &[a0, a1, a3, a4, i1 as u64, io.f[0].to_bits()],
            )?;
            tfn(
                161,
                sift_agg_join_charge_and_lift as *mut c_void,
                &[a1, a2, g, 0.0f64.to_bits(), io.f[0].to_bits(), a5],
            )
        }
        40 => {
            ap.p[0] = u2p(a0);
            ap.p[1] = u2p(a1);
            ap.p[2] = u2p(a2);
            ap.p[3] = u2p(a3);
            ap.i[0] = 9;
            let _ = op_d(10, ap)?;
            Ok(0)
        }
        41 => {
            let [pl, jl, lat, pc] = fd_batch(
                u2p(a0),
                [
                    FD_PLANNERINFO_PLACEHOLDER_LIST,
                    FD_PLANNERINFO_JOIN_INFO_LIST,
                    FD_PLANNERINFO_HASLATERALRTES,
                    FD_PLANNERINFO_HASPSEUDOCONSTANTQUALS,
                ],
            );
            io.out[1] = pl;
            io.out[2] = jl;
            io.out[3] = lat | (pc << 1);
            tfn(22, sift_agg_plan_base_relids as *mut c_void, &[a0, a1])
        }
        43 => match i1 {
            0 => {
                ap.u[0] = 11;
                ap.p[0] = u2p(fd_get(u2p(a0), FD_PATH_PATHTARGET));
                ap_op(200, &mut ap)?;
                Ok(p2u(ap.p[0]))
            }
            1 => {
                let cp = ast_op(20, u2p(a1), ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                ap.u[0] = 12;
                ap.p[0] = u2p(a0);
                ap.p[1] = cp;
                ap_op(200, &mut ap)?;
                Ok(list_q(
                    0,
                    u2p(fd_get(u2p(a0), FD_PATHTARGET_EXPRS)),
                    0,
                    ptr::null_mut(),
                    0,
                ))
            }
            _ => {
                let mut sc = SiftApArgs::default();
                sc.u[0] = 13;
                sc.p[0] = u2p(a0);
                sc.p[1] = u2p(a2);
                ap_op(200, &mut sc)?;
                ap.u[0] = 6;
                ap.p[0] = u2p(a0);
                ap.p[1] = u2p(a1);
                ap.p[2] = u2p(a3);
                ap.p[3] = u2p(a2);
                ap_op(200, &mut ap)?;
                let proj = ap.p[0];
                let psafe = fd_get(u2p(a3), FD_PATH_PARALLEL_SAFE) != 0 && {
                    let mut ps = SiftApArgs::default();
                    ps.u[0] = 10;
                    ps.p[0] = u2p(a0);
                    ps.p[1] = u2p(fd_get(u2p(a2), FD_PATHTARGET_EXPRS));
                    ap_op(201, &mut ps)?;
                    ps.u[0] != 0
                };
                fd_set(proj, FD_PATH_PARALLEL_SAFE, u64::from(psafe));
                Ok(p2u(proj))
            }
        },
        44 => {
            if tfn(1, sift_agg_plan_query_ok as *mut c_void, &[a0, a1])? == 0 {
                return Ok(0);
            }
            if i1 > 0 {
                let msg = format!("{i1} tables, the fact table and up to 8 it looks up\0");
                let p = mem_op(
                    4,
                    msg.as_ptr().cast_mut().cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    0,
                )?;
                tfn(
                    72,
                    sift_agg_arm_refused_by as *mut c_void,
                    &[p2u(c"single".as_ptr().cast()), 12, p2u(p)],
                )?;
            }
            Ok(1)
        }
        45 | 46 => {
            let sp = ap_host::fd_addr(u2p(a0), FD_AGGPLAN_SPEC);
            let freg = fd_get(u2p(a0), FD_AGGPLAN_FREG);
            if sub == 45 {
                let [nd, nf, nfl, flt, pgx, jm] = fd_batch(
                    sp,
                    [
                        FD_SIFTAGGSPEC_NDERIVE,
                        FD_SIFTAGGSPEC_NFCOLS,
                        FD_SIFTAGGSPEC_NFILTERS,
                        FD_SIFTAGGSPEC_FILTER,
                        FD_SIFTAGGSPEC_PGEXPR,
                        FD_SIFTAGGSPEC_JMEMBERS,
                    ],
                );
                let _ = flt;
                let [dr, jlo, ju, hr] = fd_batch(
                    u2p(a0),
                    [
                        FD_AGGPLAN_DERIVE_RAISES,
                        FD_AGGPLAN_JEXPR_LAST_ORDER,
                        FD_AGGPLAN_JEXPR_UNORDERED,
                        FD_AGGPLAN_HEAP_ROWS,
                    ],
                );
                let nfr = tfn(56, sift_freg_count as *mut c_void, &[freg])?;
                let npg = list_q(0, u2p(pgx), 0, ptr::null_mut(), 0);
                let njm = list_q(0, u2p(jm), 0, ptr::null_mut(), 0);
                fd_set_batch(
                    u2p(a1),
                    [
                        (FD_SIFTAGGCOMPILESNAP_NDERIVE, nd),
                        (FD_SIFTAGGCOMPILESNAP_DERIVE_RAISES, dr),
                        (FD_SIFTAGGCOMPILESNAP_NFCOLS, nf),
                        (FD_SIFTAGGCOMPILESNAP_NFILTERS, nfl),
                    ],
                );
                fd_set_batch(
                    u2p(a1),
                    [
                        (FD_SIFTAGGCOMPILESNAP_NFREG, nfr),
                        (FD_SIFTAGGCOMPILESNAP_NPGEXPR, npg),
                        (FD_SIFTAGGCOMPILESNAP_NJMEMBERS, njm),
                        (FD_SIFTAGGCOMPILESNAP_JEXPR_LAST_ORDER, jlo),
                    ],
                );
                fd_set_batch(
                    u2p(a1),
                    [
                        (FD_SIFTAGGCOMPILESNAP_JEXPR_UNORDERED, ju),
                        (FD_SIFTAGGCOMPILESNAP_HEAP_ROWS, hr),
                    ],
                );
            } else {
                let [nd, dr, nf, nfl, nfr, npg, njm, jlo] = fd_batch(
                    u2p(a1),
                    [
                        FD_SIFTAGGCOMPILESNAP_NDERIVE,
                        FD_SIFTAGGCOMPILESNAP_DERIVE_RAISES,
                        FD_SIFTAGGCOMPILESNAP_NFCOLS,
                        FD_SIFTAGGCOMPILESNAP_NFILTERS,
                        FD_SIFTAGGCOMPILESNAP_NFREG,
                        FD_SIFTAGGCOMPILESNAP_NPGEXPR,
                        FD_SIFTAGGCOMPILESNAP_NJMEMBERS,
                        FD_SIFTAGGCOMPILESNAP_JEXPR_LAST_ORDER,
                    ],
                );
                let [ju, hr] = fd_batch(
                    u2p(a1),
                    [
                        FD_SIFTAGGCOMPILESNAP_JEXPR_UNORDERED,
                        FD_SIFTAGGCOMPILESNAP_HEAP_ROWS,
                    ],
                );
                let [flt, pgx, jm] = fd_batch(
                    sp,
                    [
                        FD_SIFTAGGSPEC_FILTER,
                        FD_SIFTAGGSPEC_PGEXPR,
                        FD_SIFTAGGSPEC_JMEMBERS,
                    ],
                );
                let flt2 = list_op(27, u2p(flt), ptr::null_mut(), nfl as i32 as i64, 0)?.p[0];
                tfn(40, sift_freg_truncate as *mut c_void, &[freg, nfr])?;
                let pgx2 = list_op(27, u2p(pgx), ptr::null_mut(), npg as i32 as i64, 0)?.p[0];
                let jm2 = list_op(27, u2p(jm), ptr::null_mut(), njm as i32 as i64, 0)?.p[0];
                fd_set_batch(
                    sp,
                    [
                        (FD_SIFTAGGSPEC_NDERIVE, nd),
                        (FD_SIFTAGGSPEC_NFCOLS, nf),
                        (FD_SIFTAGGSPEC_NFILTERS, nfl),
                        (FD_SIFTAGGSPEC_FILTER, p2u(flt2)),
                    ],
                );
                fd_set_batch(
                    sp,
                    [
                        (FD_SIFTAGGSPEC_PGEXPR, p2u(pgx2)),
                        (FD_SIFTAGGSPEC_JMEMBERS, p2u(jm2)),
                    ],
                );
                fd_set_batch(
                    u2p(a0),
                    [
                        (FD_AGGPLAN_DERIVE_RAISES, dr),
                        (FD_AGGPLAN_JEXPR_LAST_ORDER, jlo),
                        (FD_AGGPLAN_JEXPR_UNORDERED, ju),
                        (FD_AGGPLAN_HEAP_ROWS, hr),
                    ],
                );
            }
            let ext = fd_get(u2p(a0), FD_AGGPLAN_SPEC_EXT);
            Ok(if ext != 0 {
                ext
            } else {
                fd_get(u2p(a0), FD_AGGPLAN_XSEED)
            })
        }
        47 => {
            let [gc, parse] = fd_batch(
                u2p(a0),
                [FD_PLANNERINFO_PROCESSED_GROUPCLAUSE, FD_PLANNERINFO_PARSE],
            );
            if i1 >= list_q(0, u2p(gc), 0, ptr::null_mut(), 0) as i64 {
                return Ok(0);
            }
            let sgc = u2p(list_q(1, u2p(gc), i1, ptr::null_mut(), 0));
            let tl = u2p(fd_get(u2p(parse), FD_QUERY_TARGETLIST));
            ap.u[0] = 29;
            ap.p[0] = sgc;
            ap.p[1] = tl;
            ap_op(200, &mut ap)?;
            Ok(if ap.p[0].is_null() {
                0
            } else {
                fd_get(ap.p[0], FD_TARGETENTRY_RESNO)
            })
        }
        48 => {
            let [cl, pd, or] = fd_batch(
                u2p(a0),
                [
                    FD_RESTRICTINFO_IS_CLONE,
                    FD_RESTRICTINFO_IS_PUSHED_DOWN,
                    FD_RESTRICTINFO_OUTER_RELIDS,
                ],
            );
            let op = if cl != 0 {
                0
            } else {
                tfn(22, sift_agg_join_key_op as *mut c_void, &[a0, 0])?
            };
            let (va, vb, op_c) = if op != 0 {
                let [args, opno, coll] = fd_batch(
                    u2p(op),
                    [FD_OPEXPR_ARGS, FD_OPEXPR_OPNO, FD_OPEXPR_INPUTCOLLID],
                );
                let va = tfn(
                    21,
                    sift_agg_plain_var as *mut c_void,
                    &[list_q(1, u2p(args), 0, ptr::null_mut(), 0)],
                )?;
                let vb = tfn(
                    21,
                    sift_agg_plain_var as *mut c_void,
                    &[list_q(1, u2p(args), 1, ptr::null_mut(), 0)],
                )?;
                (va, vb, opno | (coll << 32))
            } else {
                (0, 0, 0)
            };
            let am = va != 0
                && bms_q(
                    2,
                    u2p(or),
                    ptr::null(),
                    fd_get(u2p(va), FD_VAR_VARNO) as i64,
                ) != 0;
            let bm = vb != 0
                && bms_q(
                    2,
                    u2p(or),
                    ptr::null(),
                    fd_get(u2p(vb), FD_VAR_VARNO) as i64,
                ) != 0;
            io.out[1] = va;
            io.out[2] = vb;
            io.out[3] = op_c;
            Ok(cl
                | (u64::from(op != 0) << 1)
                | (pd << 2)
                | (u64::from(am) << 5)
                | (u64::from(bm) << 6))
        }
        49 => {
            let [ev, pv] = fd_batch(
                u2p(a0),
                [FD_PLACEHOLDERINFO_PH_EVAL_AT, FD_PLACEHOLDERINFO_PH_VAR],
            );
            io.out[1] = ev;
            Ok(pv)
        }
        50 => {
            list_q(4, u2p(a0), i1, u2p(a1), 0);
            Ok(0)
        }
        _ => {
            ap.u[0] = 8;
            ap.u[1] = 1;
            ap.p[0] = u2p(a0);
            ap.i[0] = a1 as i64;
            Ok(ap_q(11, &mut ap))
        }
    }
}
