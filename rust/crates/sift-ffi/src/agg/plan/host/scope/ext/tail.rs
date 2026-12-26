#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(crate) fn handle_part(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match op {
        304 => match a.u[0] {
            3 if a.i[0] == 1 => {
                let in_u = |i: usize| -> u64 { unsafe { *a.p[2].cast::<u64>().add(i) } };
                let mut td = SiftApArgs::default();
                td.u[0] = 10;
                td.p[0] = a.p[0];
                td.i[0] = in_u(2) as i64;
                ap_q(11, &mut td);
                let mut ti = SiftApArgs::default();
                ti.u[0] = 0;
                ti.u[1] = td.u[0];
                ap_op(101, &mut ti)?;
                let (attlen, byval, align) = (ti.i[0], ti.u[0] != 0, ti.u[1] as u8);
                let n = in_u(1) as usize;
                let mut elem = 0usize;
                if byval {
                    elem = n * att_align_nom(attlen as usize, align);
                } else {
                    let m = u2p(in_u(0)).cast::<u64>();
                    for i in 0..n {
                        let d = unsafe { *m.add(i) };
                        let add = if attlen > 0 {
                            attlen as usize
                        } else if attlen == -1 {
                            varlena_len(d as usize as *const u8)
                        } else {
                            unsafe { CStr::from_ptr(d as usize as *const core::ffi::c_char) }
                                .to_bytes()
                                .len()
                                + 1
                        };
                        elem = att_align_nom(elem + add, align);
                    }
                }
                a.u[0] = elem as u64;
                Ok(true)
            }
            5 => {
                let p = a.p[0];
                let in_u = |i: usize| -> u64 { unsafe { *a.p[2].cast::<u64>().add(i) } };
                let [rt, fact, lf, ix, irel, rid, it, bk] = fd_batch(
                    p,
                    [
                        FD_SCOPEPLAN_ROOT,
                        FD_SCOPEPLAN_FACT,
                        FD_SCOPEPLAN_LEAF,
                        FD_SCOPEPLAN_INDEX,
                        FD_SCOPEPLAN_IREL,
                        FD_SCOPEPLAN_SPEC_RELID,
                        FD_SCOPEPLAN_SPEC_IS_TABLE,
                        FD_SCOPEPLAN_SPEC_BY_KEY,
                    ],
                );
                let ta = if it != 0 && lf != 0 {
                    tfn(25, sift_agg_table_attnos as *mut c_void, &[rt, lf, fact])?
                } else {
                    0
                };
                let f = mem_op(
                    1,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    struct_size(SZ_AGGPLAN),
                    0,
                    0,
                )?;
                fd_set_batch(
                    f,
                    [
                        (FD_AGGPLAN_ROOT, rt),
                        (FD_AGGPLAN_REL, fact),
                        (FD_AGGPLAN_OUT, in_u(1)),
                        (FD_AGGPLAN_RELID, rid),
                    ],
                );
                fd_set_batch(
                    f,
                    [
                        (FD_AGGPLAN_INDEX, ix),
                        (FD_AGGPLAN_TAB_ATT, ta),
                        (FD_AGGPLAN_TAB_ATT, ta),
                        (FD_AGGPLAN_TAB_ATT, ta),
                    ],
                );
                let mut ok = tfn(
                    3,
                    sift_agg_compile_fact_source as *mut c_void,
                    &[p2u(f), in_u(0), irel],
                )? != 0;
                if !ok && bk == 0 {
                    let mc = fd_get(p, FD_SCOPEPLAN_SPEC_MEMBER_COL) as i64;
                    let mut td = SiftApArgs::default();
                    td.u[0] = 10;
                    td.p[0] = u2p(irel);
                    td.i[0] = mc;
                    ap_q(11, &mut td);
                    if tfn(5, sift_agg_unnest_match_type as *mut c_void, &[td.u[0]])? != 0 {
                        unsafe {
                            ptr::write_bytes(f.cast::<u8>(), 0, struct_size(SZ_AGGPLAN) as usize)
                        };
                        fd_set_batch(
                            f,
                            [
                                (FD_AGGPLAN_ROOT, rt),
                                (FD_AGGPLAN_REL, fact),
                                (FD_AGGPLAN_OUT, in_u(1)),
                                (FD_AGGPLAN_RELID, rid),
                            ],
                        );
                        fd_set_batch(
                            f,
                            [
                                (FD_AGGPLAN_INDEX, ix),
                                (FD_AGGPLAN_TAB_ATT, ta),
                                (FD_AGGPLAN_TAB_ATT, ta),
                                (FD_AGGPLAN_TAB_ATT, ta),
                            ],
                        );
                        let bound = if ix != 0 {
                            tfn(32, sift_agg_plan_index as *mut c_void, &[p2u(f), irel])?;
                            true
                        } else {
                            tfn(9, sift_agg_plan_table as *mut c_void, &[p2u(f), rid])? != 0
                        };
                        let ops = fd_get(f, FD_AGGPLAN_OPS);
                        let jb = if ops != 0 {
                            fd_get(u2p(ops), FD_SIFTSTOREOPS_JSONB)
                        } else {
                            0
                        };
                        let ur = if jb != 0 {
                            fd_get(u2p(jb), FD_SIFTJSONBOPS_UNNEST_RUN)
                        } else {
                            0
                        };
                        if bound
                            && ur != 0
                            && tfn(
                                1,
                                sift_agg_unnest_exists_seed as *mut c_void,
                                &[p2u(f), in_u(0)],
                            )? != 0
                        {
                            let ext = fd_get(fd_addr(f, FD_AGGPLAN_SPEC), FD_SIFTAGGSPEC_EXT);
                            let ti = if ext != 0 {
                                fd_get(u2p(ext), FD_SIFTAGGEXT_TEST_INITS)
                            } else {
                                0
                            };
                            if ti == 0 {
                                let ge = tfn(21, sift_agg_group_exprs_of as *mut c_void, &[rt])?;
                                ok = tfn(
                                    3,
                                    sift_agg_unnest_exists_compile as *mut c_void,
                                    &[p2u(f), in_u(0), ge],
                                )? != 0;
                            }
                        }
                    }
                }
                let fsp = fd_addr(f, FD_AGGPLAN_SPEC);
                if !ok
                    || (ta != 0 && tfn(0, sift_agg_spec_renames as *mut c_void, &[p2u(fsp)])? == 0)
                {
                    a.u[0] = 0;
                    return Ok(true);
                }
                let ssz = struct_size(SZ_SIFTAGGSPEC) as usize;
                fd_set(p, FD_SCOPEPLAN_FACT_TLIST, fd_get(f, FD_AGGPLAN_SCAN_TLIST));
                unsafe {
                    ptr::copy_nonoverlapping(
                        fsp.cast::<u8>(),
                        fd_addr(p, FD_SCOPEPLAN_SCAN_TOP).cast::<u8>(),
                        ssz,
                    );
                    ptr::copy_nonoverlapping(
                        fsp.cast::<u8>(),
                        fd_addr(p, FD_SCOPEPLAN_SCAN_SPEC).cast::<u8>(),
                        ssz,
                    );
                }
                if ta != 0 {
                    let mut it_flag = true;
                    let ma = fd_get(u2p(fact), FD_RELOPTINFO_MAX_ATTR);
                    fd_set_batch(
                        fsp,
                        [
                            (FD_SIFTAGGSPEC_NPARTS, 1),
                            (
                                FD_SIFTAGGSPEC_PART_IS_TABLE,
                                p2u((&mut it_flag as *mut bool).cast()),
                            ),
                            (FD_SIFTAGGSPEC_PART_NCOLS, ma),
                            (FD_SIFTAGGSPEC_PART_ATTNO, ta),
                        ],
                    );
                    let src_sp = u2p(tfn(
                        26,
                        sift_agg_spec_of_source as *mut c_void,
                        &[p2u(fsp), 0],
                    )?);
                    unsafe {
                        ptr::copy_nonoverlapping(
                            src_sp.cast::<u8>(),
                            fd_addr(p, FD_SCOPEPLAN_SCAN_SPEC).cast::<u8>(),
                            ssz,
                        )
                    };
                    fd_set(fd_addr(p, FD_SCOPEPLAN_SCAN_SPEC), FD_SIFTAGGSPEC_NPARTS, 0);
                }
                a.u[0] = 1;
                Ok(true)
            }
            6 if a.i[0] == 0 => {
                let mut ar = a.p[0];
                if a.u[2] != 0 {
                    ar = ast_op(20, ar, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                    fd_set(ar, FD_AGGREF_AGGFILTER, 0);
                }
                let mut k: u32 = 0;
                a.u[0] = tfn(
                    1,
                    sift_agg_agg_kind as *mut c_void,
                    &[p2u(ar), p2u((&mut k as *mut u32).cast())],
                )?;
                a.u[1] = u64::from(k);
                Ok(true)
            }
            _ => Ok(false),
        },
        _ => return super::tail2::handle_part(op, a),
    }
}
