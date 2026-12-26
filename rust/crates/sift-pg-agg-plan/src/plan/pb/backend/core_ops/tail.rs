#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{alloc_bytes, host_op, pack, read_fields, scalar_op};

pub fn dispatch_part(op: u32, a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match op {
        1002 => {
            a.u[0] = match a.u[0] {
                0 => scalar_op(102, &[4, a.u[1]])?.u[0],
                1 => scalar_op(102, &[4, a.u[1]])?.u[4],
                2 => scalar_op(102, &[8, a.u[1], a.u[2]])?.u[0],
                6 => {
                    host_op!(ap, 103, u = [22, a.u[1]], p = [a.p[0]])?;
                    ap.u[0]
                }
                7 => scalar_op(103, &[6, a.u[1]])?.u[0],
                8 => scalar_op(103, &[5, a.u[1]])?.u[0],
                10 => scalar_op(102, &[5, a.u[1]])?.u[0],
                14 => scalar_op(102, &[4, a.u[1]])?.u[2],
                17 => {
                    ap.u[0] = 6;
                    ap.i[0] = 1;
                    ap.p[0] = a.p[0];
                    ap.u[2] = a.u[1];
                    ap_op(104, &mut ap)?;
                    ap.u[0]
                }
                18 => {
                    host_op!(ap, 103, u = [1, a.u[1]], i = [0x800])?;
                    ap.u[6]
                } // TYPECACHE_RANGE_INFO
                _ => 0,
            };
        }
        1003 => match a.u[0] {
            0 => {
                host_op!(ap, 104, u = [2, a.u[1]])?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[ap.u[0], ap.u[1], ap.u[2]])
                    .with_d(&[ap.d[0], ap.d[1]]);
            }
            1 | 3 => {
                host_op!(ap, 104, u = [3, a.u[1]], i = [a.i[0]])?;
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
                host_op!(ap, 104, u = [4, a.u[1]], i = [a.i[0]])?;
                a.u[0] = ap.u[0];
            }
            4 | 5 => {
                let (tbl, ca) = if a.u[0] == 5 {
                    let ix = a.p[0];
                    read_fields!(
                        ix,
                        nc = FD_INDEXOPTINFO_NCOLUMNS,
                        itl = FD_INDEXOPTINFO_INDEXTLIST,
                        ik = FD_INDEXOPTINFO_INDEXKEYS,
                        ioid = FD_INDEXOPTINFO_INDEXOID
                    );
                    let ra = scalar_op(103, &[8, ioid])?;
                    let tbl = ra.u[0];
                    let ca = if a.i[0] >= 0 && a.i[0] < nc as i64 {
                        let te = u2p(list_ptr(u2p(itl), a.i[0]));
                        let mut et = SiftApArgs::default();
                        host_op!(et, 100, p = [u2p(read::tle_expr(te as u64))])?;
                        let ti = scalar_op(101, &[1, et.u[0]])?;
                        if ti.u[5] != 0 {
                            crate::plan::host::client::arr_rw(u2p(ik), 4, a.i[0] as u64, false, 1)
                                as i64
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
                    host_op!(ix, 104, u = [3, a.u[1]], i = [a.i[0]])?;
                    if ix.u[0] != 0 {
                        (ix.u[2], ix.i[3])
                    } else {
                        (0, 0)
                    }
                };
                if tbl != 0 && ca > 0 {
                    host_op!(ap, 104, u = [5, tbl], i = [ca])?;
                    *a = SiftPbLeafArgs::default()
                        .with_u(&[ap.u[0]])
                        .with_d(&[ap.d[0], ap.d[1]]);
                } else {
                    *a = SiftPbLeafArgs::default();
                }
            }
            7 => {
                host_op!(ap, 104, u = [1, a.u[1]], p = [a.p[0]])?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[ap.u[2]])
                    .with_d(&[ap.d[0]]);
            }
            _ => {
                host_op!(ap, 104, u = [5, a.u[1], a.u[2]], i = [a.i[0]])?;
                a.u[0] = u64::from(ap.u[0] != 0 && ap.u[1] != 0);
            }
        },
        1004 => match a.u[0] {
            0 => {
                host_op!(ap, 105, u = [5, a.u[1]])?;
                *a = SiftPbLeafArgs::default().with_d(&[ap.d[0], ap.d[1]]);
            }
            1 => {
                host_op!(ap, 105, u = [0], p = [a.p[0], a.p[1]], i = [a.i[0]])?;
                *a = SiftPbLeafArgs::default().with_d(&[ap.d[0]]);
            }
            2 => {
                host_op!(
                    ap,
                    106,
                    u = [18],
                    p = [a.p[0]],
                    d = [a.d[0], a.d[1], a.d[2]]
                )?;
                *a = SiftPbLeafArgs::default().with_d(&[ap.d[0]]);
            }
            3..=5 => {
                ap.p[..2].copy_from_slice(&a.p[..2]);
                let sub = match a.u[0] {
                    3 => 4,
                    4 => {
                        ap.i[0] = a.i[0];
                        1
                    }
                    _ => {
                        ap.d[0] = a.d[0];
                        3
                    }
                };
                host_op!(ap, 105, u = [sub])?;
                let count = if a.u[0] == 3 { 2 } else { 1 };
                *a = SiftPbLeafArgs::default().with_d(&ap.d[..count]);
            }
            _ => *a = SiftPbLeafArgs::default(),
        },
        1005 => match a.u[0] {
            0 => {
                host_op!(ap, 105, u = [9], p = [a.p[0], a.p[1]], i = [a.u[1] as i64])?;
                a.u[0] = ap.u[0];
            }
            1 => {
                host_op!(ap, 105, u = [8], p = [a.p[0], a.p[1]])?;
                *a = SiftPbLeafArgs::default().with_u(&[ap.u[0], ap.u[1]]);
            }
            2 | 3 => {
                let node = if a.u[0] == 2 {
                    let mut va = SiftApArgs::default();
                    pack!(va, u = [1, a.u[1]], i = [a.i[0]]);
                    make_node_op(&mut va)?
                } else {
                    a.p[1]
                };
                host_op!(ap, 105, u = [6], p = [a.p[0], node])?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[ap.u[1]])
                    .with_d(&[ap.d[0]]);
            }
            4 => {
                host_op!(ap, 105, u = [10, a.u[1]], p = [a.p[0], a.p[1]])?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[ap.u[0], ap.u[1]])
                    .with_i(&[ap.i[0], ap.i[1]])
                    .with_d(&[ap.d[0]]);
            }
            5 => {
                host_op!(ap, 105, u = [6], p = [a.p[0], a.p[1]], i = [2])?;
                a.d[0] = ap.d[1];
            }
            6 => {
                let mut va = SiftApArgs::default();
                pack!(
                    va,
                    u = [1, fd_get(a.p[1], FD_RELOPTINFO_RELID)],
                    i = [a.i[0]]
                );
                let v = make_node_op(&mut va)?;
                host_op!(ap, 105, u = [6], p = [a.p[0], v], i = [3])?;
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
                    host_op!(ap, 105, u = [7], p = [a.p[0]])?;
                }
            }
        },
        1006 => {
            if a.u[0] == 0 || a.u[0] == 2 {
                host_op!(ap, 103, u = [18, a.u[1]], i = [1])?;
                let rel = ap.p[0];
                let (ok, il, am) = if a.u[0] == 0 {
                    let mut ra = SiftApArgs::default();
                    host_op!(ra, 304, u = [1], p = [rel], i = [1])?;
                    let mut il_a = SiftApArgs::default();
                    host_op!(il_a, 103, u = [16], p = [rel])?;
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
                            host_op!(nv, 104, u = [4, a.u[1]], i = [a.i[0]])?;
                            ok = nv.u[0] != 0;
                        }
                    }
                    let il = if ok {
                        let mut il_a = SiftApArgs::default();
                        host_op!(il_a, 103, u = [16], p = [rel])?;
                        il_a.p[0]
                    } else {
                        ptr::null_mut()
                    };
                    (ok, il, u64::from(ok))
                };
                let _ = ok;
                *a = SiftPbLeafArgs::default().with_p(&[rel, il]).with_u(&[am]);
            } else {
                if a.u[0] == 3 {
                    let _ = list_op(28, a.p[1], ptr::null_mut(), 0, 0)?;
                }
                host_op!(ap, 103, u = [10], p = [a.p[0]], i = [1])?;
            }
        }
        1007 => match a.u[0] {
            0 => {
                host_op!(ap, 106, u = [6, fd_get(a.p[0], FD_CONST_CONSTVALUE)])?;
                let ln = ap.u[0] as u32;
                let dst = alloc_bytes(0, u64::from(ln.max(1)))?;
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
                host_op!(
                    ap,
                    107,
                    u = [4],
                    p = [u2p(fd_get(a.p[0], FD_CONST_CONSTVALUE))]
                )?;
                *a = SiftPbLeafArgs::default()
                    .with_u(&[ap.u[0]])
                    .with_d(&[ap.d[0]]);
            }
            3 => {
                host_op!(ap, 107, u = [0, fd_get(a.p[0], FD_CONST_CONSTVALUE)])?;
                a.u[0] = ap.i[1].max(0) as u64;
            }
            5 => {
                host_op!(ap, 106, u = [11, fd_get(a.p[0], FD_CONST_CONSTVALUE)])?;
                a.p[0] = ap.p[0];
            }
            6 => {
                let [cnl, cty] = fd_batch(a.p[0], [FD_CONST_CONSTISNULL, FD_CONST_CONSTTYPE]);
                read_fields!(
                    a.p[1],
                    onl = FD_CONST_CONSTISNULL,
                    oty = FD_CONST_CONSTTYPE,
                    ov = FD_CONST_CONSTVALUE
                );
                if cnl == 0 && onl == 0 && cty == 1186 && (oty == 1114 || oty == 1184) {
                    ap.u[0] = 12;
                    ap.p[0] = a.p[0];
                    ap_q(11, &mut ap);
                    *a = SiftPbLeafArgs::default().with_u(&[1]).with_i(&[
                        ap.u[1] as i64,
                        ap.u[2] as i64,
                        ap.u[3] as i64,
                        ov as i64,
                    ]);
                } else {
                    *a = SiftPbLeafArgs::default();
                }
            }
            _ => {
                let is7 = a.u[0] == 7;
                let ac = if is7 { a.p[1] } else { a.p[0] };
                if read::const_isnull(ac as u64) != 0 {
                    a.u[0] = 0;
                    return Ok(());
                }
                host_op!(ap, 107, u = [0, read::const_value(ac as u64)])?;
                let (ar, et) = (ap.p[0], ap.u[0]);
                if is7 {
                    let mut lt = SiftApArgs::default();
                    host_op!(lt, 100, p = [a.p[0]])?;
                    if et != lt.u[0] && !crate::plan::host::inlines::sift_int_pair(lt.u[0], et) {
                        a.u[0] = 0;
                        return Ok(());
                    }
                }
                if !matches!(et, 21 | 23 | 20 | 1082 | 1114 | 1184) {
                    a.u[0] = 0;
                    return Ok(());
                }
                let da = crate::plan::host::inlines::array_elements(ar, et)?;
                let n = da.i[0] as usize;
                let mut on = if is7 { a.u[1] as usize } else { 0 };
                let buf = if is7 {
                    ptr::null_mut()
                } else {
                    alloc_bytes(0, (n.max(1) * 8) as u64)?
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
                *a = SiftPbLeafArgs::default()
                    .with_p(&[buf])
                    .with_u(&[1, on as u64]);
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
        _ => return super::path_properties::dispatch_part(op, a),
    }
    Ok(())
}
