#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn dispatch_part(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match op {
        1002 => {
            a.u[0] = match a.u[0] {
                0 => {
                    ap.u[0] = 4;
                    ap.u[1] = a.u[1];
                    ap_op(102, &mut ap)?;
                    ap.u[0]
                }
                1 => {
                    ap.u[0] = 4;
                    ap.u[1] = a.u[1];
                    ap_op(102, &mut ap)?;
                    ap.u[4]
                }
                2 => {
                    ap.u[0] = 8;
                    ap.u[1] = a.u[1];
                    ap.u[2] = a.u[2];
                    ap_op(102, &mut ap)?;
                    ap.u[0]
                }
                6 => {
                    ap.u[0] = 22;
                    ap.u[1] = a.u[1];
                    ap.p[0] = a.p[0];
                    ap_op(103, &mut ap)?;
                    ap.u[0]
                }
                7 => {
                    ap.u[0] = 6;
                    ap.u[1] = a.u[1];
                    ap_op(103, &mut ap)?;
                    ap.u[0]
                }
                8 => {
                    ap.u[0] = 5;
                    ap.u[1] = a.u[1];
                    ap_op(103, &mut ap)?;
                    ap.u[0]
                }
                10 => {
                    ap.u[0] = 5;
                    ap.u[1] = a.u[1];
                    ap_op(102, &mut ap)?;
                    ap.u[0]
                }
                14 => {
                    ap.u[0] = 4;
                    ap.u[1] = a.u[1];
                    ap_op(102, &mut ap)?;
                    ap.u[2]
                }
                17 => {
                    ap.u[0] = 6;
                    ap.i[0] = 1;
                    ap.p[0] = a.p[0];
                    ap.u[2] = a.u[1];
                    ap_op(104, &mut ap)?;
                    ap.u[0]
                }
                18 => {
                    ap.u[0] = 1;
                    ap.u[1] = a.u[1];
                    ap.i[0] = 0x800;
                    ap_op(103, &mut ap)?;
                    ap.u[6]
                } // TYPECACHE_RANGE_INFO
                _ => 0,
            };
        }
        1003 => match a.u[0] {
            0 => {
                ap.u[0] = 2;
                ap.u[1] = a.u[1];
                ap_op(104, &mut ap)?;
                *a = SiftPbLeafArgs {
                    u: [ap.u[0], ap.u[1], ap.u[2], 0, 0, 0, 0, 0],
                    d: [ap.d[0], ap.d[1], 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            1 | 3 => {
                ap.u[0] = 3;
                ap.u[1] = a.u[1];
                ap.i[0] = a.i[0];
                ap_op(104, &mut ap)?;
                let fl = ap.u[1];
                a.u[0] = if ap.u[0] == 0 {
                    0
                } else if a.u[0] == 1 {
                    u64::from(
                        (fl & 1) != 0
                            && (fl & 2) != 0
                            && ap.i[0] > 0
                            && a.i[0] == ap.i[0]
                            && (fl & 16) != 0,
                    )
                } else {
                    u64::from(
                        (fl & 1) != 0
                            && (fl & 4) != 0
                            && ap.i[0] == 1
                            && ap.i[2] == a.i[0]
                            && (fl & 16) != 0
                            && (fl & 32) != 0,
                    )
                };
            }
            2 => {
                ap.u[0] = 4;
                ap.u[1] = a.u[1];
                ap.i[0] = a.i[0];
                ap_op(104, &mut ap)?;
                a.u[0] = ap.u[0];
            }
            4 | 5 => {
                let (tbl, ca) = if a.u[0] == 5 {
                    let ix = a.p[0];
                    let [nc, itl, ik, ioid] = fd_batch(
                        ix,
                        [
                            FD_INDEXOPTINFO_NCOLUMNS,
                            FD_INDEXOPTINFO_INDEXTLIST,
                            FD_INDEXOPTINFO_INDEXKEYS,
                            FD_INDEXOPTINFO_INDEXOID,
                        ],
                    );
                    let mut ra = SiftApArgs::default();
                    ra.u[0] = 8;
                    ra.u[1] = ioid;
                    ap_op(103, &mut ra)?;
                    let tbl = ra.u[0];
                    let ca = if a.i[0] >= 0 && a.i[0] < nc as i64 {
                        let te = u2p(list_q(1, u2p(itl), a.i[0], ptr::null_mut(), 0));
                        let mut et = SiftApArgs::default();
                        et.p[0] = u2p(fd_get(te, FD_TARGETENTRY_EXPR));
                        ap_op(100, &mut et)?;
                        let mut ti = SiftApArgs::default();
                        ti.u[0] = 1;
                        ti.u[1] = et.u[0];
                        ap_op(101, &mut ti)?;
                        if ti.u[5] != 0 {
                            crate::agg_plan_ffi::ap_host::arr_rw(
                                u2p(ik),
                                4,
                                a.i[0] as u64,
                                false,
                                1,
                            ) as i64
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    (tbl, ca)
                } else if a.u[2] != 0 {
                    (a.u[1], a.i[0])
                } else {
                    let mut ix = SiftApArgs::default();
                    ix.u[0] = 3;
                    ix.u[1] = a.u[1];
                    ix.i[0] = a.i[0];
                    ap_op(104, &mut ix)?;
                    if ix.u[0] != 0 {
                        (ix.u[2], ix.i[3])
                    } else {
                        (0, 0)
                    }
                };
                if tbl != 0 && ca > 0 {
                    ap.u[0] = 5;
                    ap.u[1] = tbl;
                    ap.i[0] = ca;
                    ap_op(104, &mut ap)?;
                    *a = SiftPbLeafArgs {
                        u: [ap.u[0], 0, 0, 0, 0, 0, 0, 0],
                        d: [ap.d[0], ap.d[1], 0.0, 0.0, 0.0, 0.0],
                        ..Default::default()
                    };
                } else {
                    *a = SiftPbLeafArgs::default();
                }
            }
            7 => {
                ap.u[0] = 1;
                ap.u[1] = a.u[1];
                ap.p[0] = a.p[0];
                ap_op(104, &mut ap)?;
                *a = SiftPbLeafArgs {
                    u: [ap.u[2], 0, 0, 0, 0, 0, 0, 0],
                    d: [ap.d[0], 0.0, 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            _ => {
                ap.u[0] = 5;
                ap.u[1] = a.u[1];
                ap.u[2] = a.u[2];
                ap.i[0] = a.i[0];
                ap_op(104, &mut ap)?;
                a.u[0] = u64::from(ap.u[0] != 0 && ap.u[1] != 0);
            }
        },
        1004 => match a.u[0] {
            0 => {
                ap.u[0] = 5;
                ap.u[1] = a.u[1];
                ap_op(105, &mut ap)?;
                *a = SiftPbLeafArgs {
                    d: [ap.d[0], ap.d[1], 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            1 => {
                ap.u[0] = 0;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap.i[0] = a.i[0];
                ap_op(105, &mut ap)?;
                *a = SiftPbLeafArgs {
                    d: [ap.d[0], 0.0, 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            2 => {
                ap.u[0] = 18;
                ap.p[0] = a.p[0];
                ap.d[0] = a.d[0];
                ap.d[1] = a.d[1];
                ap.d[2] = a.d[2];
                ap_op(106, &mut ap)?;
                *a = SiftPbLeafArgs {
                    d: [ap.d[0], 0.0, 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            3 => {
                ap.u[0] = 4;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap_op(105, &mut ap)?;
                *a = SiftPbLeafArgs {
                    d: [ap.d[0], ap.d[1], 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            4 => {
                ap.u[0] = 1;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap.i[0] = a.i[0];
                ap_op(105, &mut ap)?;
                *a = SiftPbLeafArgs {
                    d: [ap.d[0], 0.0, 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            5 => {
                ap.u[0] = 3;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap.d[0] = a.d[0];
                ap_op(105, &mut ap)?;
                *a = SiftPbLeafArgs {
                    d: [ap.d[0], 0.0, 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            _ => *a = SiftPbLeafArgs::default(),
        },
        1005 => match a.u[0] {
            0 => {
                ap.u[0] = 9;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap.i[0] = a.u[1] as i64;
                ap_op(105, &mut ap)?;
                a.u[0] = ap.u[0];
            }
            1 => {
                ap.u[0] = 8;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap_op(105, &mut ap)?;
                *a = SiftPbLeafArgs {
                    u: [ap.u[0], ap.u[1], 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
            2 | 3 => {
                let node = if a.u[0] == 2 {
                    let mut va = SiftApArgs::default();
                    va.u[0] = 1;
                    va.u[1] = a.u[1];
                    va.i[0] = a.i[0];
                    make_node_op(&mut va)?
                } else {
                    a.p[1]
                };
                ap.u[0] = 6;
                ap.p[0] = a.p[0];
                ap.p[1] = node;
                ap_op(105, &mut ap)?;
                *a = SiftPbLeafArgs {
                    u: [ap.u[1], 0, 0, 0, 0, 0, 0, 0],
                    d: [ap.d[0], 0.0, 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            4 => {
                ap.u[0] = 10;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap.u[1] = a.u[1];
                ap_op(105, &mut ap)?;
                *a = SiftPbLeafArgs {
                    u: [ap.u[0], ap.u[1], 0, 0, 0, 0, 0, 0],
                    i: [ap.i[0], ap.i[1], 0, 0],
                    d: [ap.d[0], 0.0, 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            5 => {
                ap.u[0] = 6;
                ap.p[0] = a.p[0];
                ap.p[1] = a.p[1];
                ap.i[0] = 2;
                ap_op(105, &mut ap)?;
                a.d[0] = ap.d[1];
            }
            6 => {
                let mut va = SiftApArgs::default();
                va.u[0] = 1;
                va.u[1] = fd_get(a.p[1], FD_RELOPTINFO_RELID);
                va.i[0] = a.i[0];
                let v = make_node_op(&mut va)?;
                ap.u[0] = 6;
                ap.p[0] = a.p[0];
                ap.p[1] = v;
                ap.i[0] = 3;
                ap_op(105, &mut ap)?;
                if ap.u[0] == 0 {
                    a.u[0] = 0;
                } else {
                    *a = SiftPbLeafArgs {
                        p: [
                            ap.p[0],
                            ap.p[1],
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                            ptr::null_mut(),
                        ],
                        u: [1, 0, 0, 0, 0, 0, 0, 0],
                        i: [ap.i[0], 0, 0, 0],
                        d: [ap.d[0], ap.d[1], 0.0, 0.0, 0.0, 0.0],
                    };
                }
            }
            _ => {
                if !a.p[0].is_null() {
                    ap.u[0] = 7;
                    ap.p[0] = a.p[0];
                    ap_op(105, &mut ap)?;
                }
            }
        },
        1006 => {
            if a.u[0] == 0 || a.u[0] == 2 {
                ap.u[0] = 18;
                ap.u[1] = a.u[1];
                ap.i[0] = 1;
                ap_op(103, &mut ap)?;
                let rel = ap.p[0];
                let (ok, il, am) = if a.u[0] == 0 {
                    let mut ra = SiftApArgs::default();
                    ra.u[0] = 1;
                    ra.p[0] = rel;
                    ra.i[0] = 1;
                    ap_op(304, &mut ra)?;
                    let mut il_a = SiftApArgs::default();
                    il_a.u[0] = 16;
                    il_a.p[0] = rel;
                    ap_op(103, &mut il_a)?;
                    (true, il_a.p[0], ra.u[0])
                } else {
                    let mut td = SiftApArgs::default();
                    td.u[0] = 10;
                    td.p[0] = rel;
                    ap_q(11, &mut td);
                    let natts = td.u[0] as i64;
                    let mut ok = false;
                    if a.i[0] > 0 && a.i[0] <= natts {
                        let mut ta = SiftApArgs::default();
                        ta.u[0] = 10;
                        ta.p[0] = rel;
                        ta.i[0] = a.i[0];
                        ap_q(11, &mut ta);
                        if (ta.u[3] & 2) != 0 {
                            let mut nv = SiftApArgs::default();
                            nv.u[0] = 4;
                            nv.u[1] = a.u[1];
                            nv.i[0] = a.i[0];
                            ap_op(104, &mut nv)?;
                            ok = nv.u[0] != 0;
                        }
                    }
                    let il = if ok {
                        let mut il_a = SiftApArgs::default();
                        il_a.u[0] = 16;
                        il_a.p[0] = rel;
                        ap_op(103, &mut il_a)?;
                        il_a.p[0]
                    } else {
                        ptr::null_mut()
                    };
                    (ok, il, u64::from(ok))
                };
                let _ = ok;
                *a = SiftPbLeafArgs {
                    p: [
                        rel,
                        il,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    u: [am, 0, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            } else {
                if a.u[0] == 3 {
                    let _ = list_op(28, a.p[1], ptr::null_mut(), 0, 0)?;
                }
                ap.u[0] = 10;
                ap.p[0] = a.p[0];
                ap.i[0] = 1;
                ap_op(103, &mut ap)?;
            }
        }
        1007 => match a.u[0] {
            0 => {
                ap.u[0] = 6;
                ap.u[1] = fd_get(a.p[0], FD_CONST_CONSTVALUE);
                ap_op(106, &mut ap)?;
                let ln = ap.u[0] as u32;
                let dst = mem_op(
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    u64::from(ln.max(1)),
                    0,
                    0,
                )?;
                if ln > 0 {
                    unsafe {
                        ptr::copy_nonoverlapping(
                            ap.p[0].cast::<u8>(),
                            dst.cast::<u8>(),
                            ln as usize,
                        )
                    };
                }
                a.p[0] = dst;
                a.u[0] = u64::from(ln);
            }
            1 | 4 => {
                ap.u[0] = 4;
                ap.p[0] = u2p(fd_get(a.p[0], FD_CONST_CONSTVALUE));
                ap_op(107, &mut ap)?;
                *a = SiftPbLeafArgs {
                    u: [ap.u[0], 0, 0, 0, 0, 0, 0, 0],
                    d: [ap.d[0], 0.0, 0.0, 0.0, 0.0, 0.0],
                    ..Default::default()
                };
            }
            3 => {
                ap.u[0] = 0;
                ap.u[1] = fd_get(a.p[0], FD_CONST_CONSTVALUE);
                ap_op(107, &mut ap)?;
                a.u[0] = ap.i[1].max(0) as u64;
            }
            5 => {
                ap.u[0] = 11;
                ap.u[1] = fd_get(a.p[0], FD_CONST_CONSTVALUE);
                ap_op(106, &mut ap)?;
                a.p[0] = ap.p[0];
            }
            6 => {
                let [cnl, cty] = fd_batch(a.p[0], [FD_CONST_CONSTISNULL, FD_CONST_CONSTTYPE]);
                let [onl, oty, ov] = fd_batch(
                    a.p[1],
                    [
                        FD_CONST_CONSTISNULL,
                        FD_CONST_CONSTTYPE,
                        FD_CONST_CONSTVALUE,
                    ],
                );
                if cnl == 0 && onl == 0 && cty == 1186 && (oty == 1114 || oty == 1184) {
                    ap.u[0] = 12;
                    ap.p[0] = a.p[0];
                    ap_q(11, &mut ap);
                    *a = SiftPbLeafArgs {
                        u: [1, 0, 0, 0, 0, 0, 0, 0],
                        i: [ap.u[1] as i64, ap.u[2] as i64, ap.u[3] as i64, ov as i64],
                        ..Default::default()
                    };
                } else {
                    *a = SiftPbLeafArgs::default();
                }
            }
            _ => {
                let is7 = a.u[0] == 7;
                let ac = if is7 { a.p[1] } else { a.p[0] };
                if fd_get(ac, FD_CONST_CONSTISNULL) != 0 {
                    a.u[0] = 0;
                    return Ok(());
                }
                ap.u[0] = 0;
                ap.u[1] = fd_get(ac, FD_CONST_CONSTVALUE);
                ap_op(107, &mut ap)?;
                let (ar, et) = (ap.p[0], ap.u[0]);
                if is7 {
                    let mut lt = SiftApArgs::default();
                    lt.p[0] = a.p[0];
                    ap_op(100, &mut lt)?;
                    if et != lt.u[0] && !crate::agg_plan_ffi::ap_inlines::sift_int_pair(lt.u[0], et)
                    {
                        a.u[0] = 0;
                        return Ok(());
                    }
                }
                if !matches!(et, 21 | 23 | 20 | 1082 | 1114 | 1184) {
                    a.u[0] = 0;
                    return Ok(());
                }
                let mut ti = SiftApArgs::default();
                ti.u[0] = 0;
                ti.u[1] = et;
                ap_op(101, &mut ti)?;
                let mut da = SiftApArgs::default();
                da.u[0] = 1;
                da.p[0] = ar;
                da.u[1] = et;
                da.i[0] = ti.i[0];
                da.i[1] = ti.u[0] as i64;
                da.i[2] = ti.u[1] as i64;
                ap_op(107, &mut da)?;
                let n = da.i[0] as usize;
                let mut on = if is7 { a.u[1] as usize } else { 0 };
                let buf = if is7 {
                    ptr::null_mut()
                } else {
                    mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (n.max(1) * 8) as u64,
                        0,
                        0,
                    )?
                };
                for i in 0..n {
                    // SAFETY: `da.p[0]`/`da.p[1]` are `Datum[n]`/`bool[n]` from `deconstruct_array`.
                    if unsafe { *da.p[1].cast::<bool>().add(i) } {
                        continue;
                    }
                    let raw = unsafe { *da.p[0].cast::<u64>().add(i) };
                    let v: i64 = if et == 21 {
                        raw as i16 as i64
                    } else if et == 23 || et == 1082 {
                        raw as i32 as i64
                    } else {
                        raw as i64
                    };
                    if is7 {
                        if on >= 64 {
                            a.u[0] = 0;
                            return Ok(());
                        }
                        unsafe {
                            *a.p[2].cast::<i64>().add(on) = v;
                            *a.p[3].cast::<i64>().add(on) = v + 1;
                        }
                    } else {
                        unsafe { *buf.cast::<u64>().add(on) = v as u64 };
                    }
                    on += 1;
                }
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
                    u: [1, on as u64, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
            }
        },
        1008 => {
            if a.u[0] == 4 {
                let qts = u2p(tfn(
                    243,
                    pg_analyze_and_rewrite_fixedparams as *mut c_void,
                    &[p2u(a.p[0]), p2u(a.p[1]), 0, 0, 0],
                )?);
                a.p[0] = u2p(tfn(
                    244,
                    pg_plan_queries as *mut c_void,
                    &[p2u(qts), p2u(a.p[1]), 2048, 0],
                )?);
            } else {
                ap.p = a.p;
                ap.i = a.i;
                let r = op_d(0, a.u[0], ap)?;
                a.p = r.p;
                a.i = r.i;
            }
        }
        _ => return super::tail2::dispatch_part(op, a),
    }
    Ok(())
}
