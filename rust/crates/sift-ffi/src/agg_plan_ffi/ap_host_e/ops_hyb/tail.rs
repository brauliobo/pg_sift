#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn handle_part(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    if a.u[0] != 4 {
        return Ok(false);
    }
    let k = a.i[0];
    let [p0, p1, p2, p3] = [p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2]), p2u(a.p[3])];
    match k {
        10 => match a.u[1] {
            0 => {
                let cv = unsafe { &*a.p[1].cast::<ColView>() };
                let r = a.u[2] as usize;
                let ty = a.u[3] as u32;
                let isn = !cv.isnull.is_null() && unsafe { *cv.isnull.add(r) };
                let tg = if !cv.tag.is_null() {
                    unsafe { *cv.tag.add(r) }
                } else {
                    0
                };
                if isn {
                    *a = SiftApArgs {
                        u: [u64::from(tg == 0), 1, 0, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                } else if tg != 0 {
                    a.u[0] = 0;
                } else {
                    let d = match ty {
                        25 | 1043 => tfn(
                            26,
                            cstring_to_text_with_len as *mut c_void,
                            &[
                                p2u(unsafe { *cv.s.add(r) }),
                                u64::from(unsafe { *cv.slen.add(r) }),
                            ],
                        )?,
                        1700 => {
                            let iv = unsafe { *cv.i.add(r) };
                            tfn(
                                392,
                                sift_agg_scaled_numeric as *mut c_void,
                                &[iv as u64, if iv < 0 { u64::MAX } else { 0 }, a.i[1] as u64],
                            )?
                        }
                        700 => u64::from((unsafe { *cv.f.add(r) } as f32).to_bits()),
                        701 => unsafe { *cv.f.add(r) }.to_bits(),
                        2950 => {
                            let b = mem_op(
                                0,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                16,
                                0,
                                0,
                            )?;
                            unsafe {
                                ptr::copy_nonoverlapping(
                                    (*cv.s.add(r)).cast::<u8>(),
                                    b.cast::<u8>(),
                                    16,
                                )
                            };
                            p2u(b)
                        }
                        1009 | 1007 | 1016 => {
                            let ln = unsafe { *cv.slen.add(r) } as usize;
                            let b = mem_op(
                                0,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ln as u64,
                                0,
                                0,
                            )?;
                            unsafe {
                                ptr::copy_nonoverlapping(
                                    (*cv.s.add(r)).cast::<u8>(),
                                    b.cast::<u8>(),
                                    ln,
                                )
                            };
                            p2u(b)
                        }
                        _ => tfn(
                            128,
                            group_int_datum as *mut c_void,
                            &[u64::from(ty), unsafe { *cv.i.add(r) } as u64],
                        )?,
                    };
                    *a = SiftApArgs {
                        u: [1, 0, d, 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                }
                Ok(true)
            }
            1 => {
                let mut p24 = [0u64; 24];
                let mut q0 = SiftApArgs::default();
                q0.u[0] = 4;
                q0.p[0] = a.p[0];
                q0.p[1] = p24.as_mut_ptr().cast();
                q0.i[0] = 0;
                ap_op_raw(408, &mut q0)?;
                let hp = hyb_shell_ptrs(a.p[0])?;
                let hs = unsafe { *hp.p[3].cast::<*mut c_void>() };
                let idx_txt = s1_cb(26);
                if a.u[2] == 1 {
                    let old = mem_op(6, a.p[2], ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    let mut d: *mut c_void = ptr::null_mut();
                    let ok = crate::agg_plan_ffi::ap_inlines::sift_rank_verify_doc(
                        u2p(p24[8]),
                        hs,
                        a.p[1],
                        true,
                        &mut d,
                        u2p(idx_txt),
                        a.p[0],
                    )? && tfn(1, sift_plan_recheck as *mut c_void, &[p3, p2u(d)])? != 0;
                    let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    tfn(31, MemoryContextReset as *mut c_void, &[p2])?;
                    a.u[0] = u64::from(ok);
                } else {
                    a.u[0] = u64::from(crate::agg_plan_ffi::ap_inlines::sift_rank_verify_doc(
                        u2p(p24[8]),
                        hs,
                        a.p[1],
                        a.u[3] != 0,
                        a.p[2].cast(),
                        u2p(idx_txt),
                        a.p[0],
                    )?);
                }
                Ok(true)
            }
            2 => {
                let hp = hyb_shell_ptrs(a.p[0])?;
                a.p[0] = if a.u[2] == 1 {
                    let mut bl: usize = 0;
                    let bind = tfn(
                        22,
                        sift_par_get_bind as *mut c_void,
                        &[hp.u[2], p2u((&mut bl as *mut usize).cast())],
                    )?;
                    let sd = tfn(21, sift_shared_dir as *mut c_void, &[bind])?;
                    u2p(tfn(25, sift_state_open_dir as *mut c_void, &[p1, p2, sd])?)
                } else if a.u[2] == 2 {
                    u2p(tfn(
                        25,
                        sift_state_open_shared as *mut c_void,
                        &[p1, p2, p3],
                    )?)
                } else {
                    u2p(tfn(22, sift_state_open as *mut c_void, &[p1, p2])?)
                };
                Ok(true)
            }
            3 => {
                let ver = s1_cb(5 + (a.u[2].min(3) as u32));
                let rk = u2p(tfn(
                    357,
                    sift_rank_begin as *mut c_void,
                    &[p1, a.i[1] as u64, ver, p0],
                )?);
                if a.u[3] != 0 {
                    tfn(31, sift_rank_ties as *mut c_void, &[p2u(rk)])?;
                }
                a.p[0] = rk;
                Ok(true)
            }
            4 => {
                let hp = hyb_shell_ptrs(a.p[0])?;
                let it = u2p(tfn(21, sift_iter_begin as *mut c_void, &[p1])?);
                if a.u[2] != 0 {
                    let (cb, ctx) = if a.u[2] == 1 {
                        (s1_cb(9), hp.u[2])
                    } else {
                        (s1_cb(10), p0)
                    };
                    tfn(33, sift_iter_ranges as *mut c_void, &[p2u(it), cb, ctx])?;
                }
                a.p[0] = it;
                Ok(true)
            }
            5 => {
                let hp = hyb_shell_ptrs(a.p[0])?;
                let chk = s1_cb(if a.u[4] != 0 { 11 } else { 12 });
                let r = u2p(tfn(
                    358,
                    sift_hybrid_begin as *mut c_void,
                    &[p1, a.u[2], hp.u[0], a.u[3], chk, p0],
                )?);
                if (a.u[5] & 1) != 0 {
                    tfn(
                        32,
                        sift_hybrid_set_batch_check as *mut c_void,
                        &[p2u(r), s1_cb(13)],
                    )?;
                }
                if (a.u[5] >> 1) != 0 {
                    tfn(
                        187,
                        sift_hybrid_set_limit as *mut c_void,
                        &[p2u(r), a.u[5] >> 1],
                    )?;
                }
                a.p[0] = r;
                Ok(true)
            }
            6 => {
                let hp = hyb_shell_ptrs(a.p[0])?;
                match a.u[2] {
                    0 => {
                        a.u[0] = tfn(
                            143,
                            sift_hybrid_b_chunk as *mut c_void,
                            &[
                                p1,
                                s1_cb(if a.u[3] != 0 { 14 } else { 15 }),
                                p0,
                                u64::from(a.u[4] != 0),
                            ],
                        )?
                    }
                    1 => {
                        a.u[0] = tfn(
                            3,
                            sift_hybrid_b_chunk_pages as *mut c_void,
                            &[p1, s1_cb(16), hp.u[4]],
                        )?
                    }
                    2 => {
                        tfn(33, sift_hybrid_b_emit as *mut c_void, &[p1, s1_cb(17), p0])?;
                        if p2 != 0 {
                            let [bt, re] = fd_batch(
                                a.p[1],
                                [
                                    FD_SIFTHYBRIDRUN_STATS_BRIDGE_TIDS,
                                    FD_SIFTHYBRIDRUN_STATS_ROWS_EMITTED,
                                ],
                            );
                            tfn(
                                359,
                                sift_rank_feedback as *mut c_void,
                                &[p2, bt, re, a.i[1] as u64],
                            )?;
                        }
                    }
                    3 => {
                        let nxt = s1_cb(if a.u[3] == 0 {
                            14
                        } else if a.u[3] == 1 {
                            15
                        } else {
                            18
                        });
                        tfn(
                            360,
                            sift_hybrid_agg_b as *mut c_void,
                            &[p1, nxt, p0, u64::from(a.u[4] != 0), s1_cb(19), p0],
                        )?;
                    }
                    _ => {
                        tfn(
                            35,
                            sift_hybrid_agg_b_pages as *mut c_void,
                            &[p1, s1_cb(20), p0, s1_cb(19), p0],
                        )?;
                    }
                }
                Ok(true)
            }
            7 => {
                let hp = hyb_shell_ptrs(a.p[0])?;
                if a.u[2] == 7 {
                    let st = u2p(hp.u[0]);
                    tfn(
                        33,
                        u2p(fd_get(st, FD_SIFTHYBRIDSTORE_SCAN_QUALS)),
                        &[
                            fd_get(st, FD_SIFTHYBRIDSTORE_ARG),
                            s1_cb(if a.u[3] != 0 { 22 } else { 23 }),
                            p0,
                        ],
                    )?;
                    return Ok(true);
                }
                let hy = u2p(fd_get(a.p[1], FD_SIFTSTOREOPS_HYBRID));
                match a.u[2] {
                    0 => {
                        let es = fd_get(a.p[0], FD_PLANSTATE_STATE);
                        let snap = fd_get(u2p(es), FD_ESTATE_ES_SNAPSHOT);
                        let f = u2p(tfn(
                            361,
                            u2p(fd_get(hy, FD_SIFTHYBRIDOPS_FOLD_BEGIN)),
                            &[
                                p2,
                                p3,
                                p2u(a.p[4]),
                                p2u(a.p[5]),
                                snap,
                                hp.u[1],
                                s1_cb(21),
                                p0,
                            ],
                        )?);
                        let mut nc: c_int = 0;
                        let cols = u2p(tfn(
                            22,
                            u2p(fd_get(hy, FD_SIFTHYBRIDOPS_FOLD_COLS)),
                            &[p2u(f), p2u((&mut nc as *mut c_int).cast())],
                        )?);
                        *a = SiftApArgs {
                            p: [
                                f,
                                cols,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                            ],
                            u: [nc as u32 as u64, 0, 0, 0, 0, 0, 0, 0],
                            ..Default::default()
                        };
                    }
                    1 => {
                        tfn(31, u2p(fd_get(hy, FD_SIFTHYBRIDOPS_FOLD_END)), &[p2])?;
                    }
                    2 => {
                        let [tid, cols, sc, n, vmt, vma] = fd_batch(
                            a.p[3],
                            [
                                FD_SIFTHYBRIDBATCH_TID,
                                FD_SIFTHYBRIDBATCH_COLS,
                                FD_SIFTHYBRIDBATCH_SCORE,
                                FD_SIFTHYBRIDBATCH_N,
                                FD_SIFTHYBRIDBATCH_VM_TRUSTED,
                                FD_SIFTHYBRIDBATCH_VM_ARG,
                            ],
                        );
                        tfn(
                            362,
                            u2p(fd_get(hy, FD_SIFTHYBRIDOPS_FOLD_BATCH_SCORED)),
                            &[p2, tid, p2u(a.p[4]), p2u(a.p[5]), cols, sc, n, vmt, vma],
                        )?;
                    }
                    3 => {
                        tfn(
                            362,
                            u2p(fd_get(hy, FD_SIFTHYBRIDOPS_FOLD_BATCH_SCORED)),
                            &[
                                p2,
                                p3,
                                p2u(a.p[4]),
                                0,
                                p2u(a.p[5]),
                                p2u(a.p[6]),
                                a.i[1] as u64,
                                0,
                                0,
                            ],
                        )?;
                    }
                    4 => a.d[0] = tfn(62, u2p(fd_get(hy, FD_SIFTHYBRIDOPS_SURVEY)), &[p2])? as f64,
                    5 => {
                        tfn(
                            33,
                            u2p(fd_get(hy, FD_SIFTHYBRIDOPS_SCAN)),
                            &[p2, p3, p2u(a.p[4])],
                        )?;
                    }
                    _ => a.u[0] = tfn(0, u2p(fd_get(hy, FD_SIFTHYBRIDOPS_TABLE_HAS_PREDS)), &[p2])?,
                }
                Ok(true)
            }
            8 if matches!(a.u[2], 0 | 1 | 2 | 3 | 4 | 5 | 6 | 7 | 8 | 9) => {
                let hp = hyb_shell_ptrs(a.p[0])?;
                let (owner, shape, eng) = (hp.p[5], hp.p[6], hp.p[7]);
                match a.u[2] {
                    3 => {
                        let hdr = typealign(256, p1 as usize) as *mut u8;
                        if a.u[3] == 0 {
                            a.p[0] = hdr.cast();
                        } else {
                            let ah = u2p(tfn(
                                21,
                                sift_agg_par_dsm_block as *mut c_void,
                                &[p2u(unsafe { hdr.add(a.u[3] as usize) }.cast())],
                            )?);
                            let [magic, coff, sh] = fd_batch(
                                ah,
                                [
                                    FD_SIFTAGGPARDSMHDR_MAGIC,
                                    FD_SIFTAGGPARDSMHDR_COORD_OFF,
                                    FD_SIFTAGGPARDSMHDR_SEG_HANDLE,
                                ],
                            );
                            debug_assert_eq!(magic, 0x5336_5041);
                            let seg = tfn(67, dsm_find_mapping as *mut c_void, &[sh])?;
                            tfn(
                                32,
                                sift_par_worker_attach_custom as *mut c_void,
                                &[p2u(ah) + coff, seg],
                            )?;
                            *a = SiftApArgs {
                                p: [
                                    hdr.cast(),
                                    ah,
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
                    }
                    2 => {
                        let hdr = typealign(256, p2 as usize) as *mut u8;
                        let off = typealign(256, a.i[1] as usize);
                        let g: [u32; 1] = [a.u[3] as u32];
                        if p3 == 0 {
                            unsafe { ptr::write_bytes(hdr, 0, a.i[1] as usize) };
                        } else {
                            let mb = fd_get(shape, FD_SIFTAGGPARSHAPE_MEM_BUDGET);
                            tfn(
                                342,
                                sift_mem_commit as *mut c_void,
                                &[
                                    p2u(crate::agg_plan_ffi::ap_host::fd_addr(
                                        owner,
                                        FD_SIFTAGGPAROWNER_GRANT,
                                    )),
                                    p3,
                                    mb,
                                ],
                            )?;
                        }
                        fd_set(owner, FD_SIFTAGGPAROWNER_LAUNCH, p1);
                        let blk_p = unsafe { hdr.add(off) }.cast::<c_void>();
                        let ah = if p3 != 0 {
                            let b = u2p(tfn(
                                21,
                                sift_agg_par_dsm_block as *mut c_void,
                                &[p2u(blk_p)],
                            )?);
                            tfn(
                                32,
                                sift_agg_par_dsm_reinit as *mut c_void,
                                &[p2u(b), p2u(g.as_ptr().cast())],
                            )?;
                            b
                        } else {
                            let seg = fd_get(a.p[1], FD_PARALLELCONTEXT_SEG);
                            u2p(tfn(
                                29,
                                sift_agg_par_dsm_init as *mut c_void,
                                &[p2u(blk_p), seg, p2u(shape), p2u(g.as_ptr().cast())],
                            )?)
                        };
                        *a = SiftApArgs {
                            p: [
                                hdr.cast(),
                                ah,
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                                ptr::null_mut(),
                            ],
                            u: [off as u64, 0, 0, 0, 0, 0, 0, 0],
                            ..Default::default()
                        };
                    }
                    9 => {
                        let mut t = tid_of_key(a.u[3]);
                        if a.u[4] == 0 {
                            let mut p24 = [0u64; 24];
                            let mut q0 = SiftApArgs::default();
                            q0.u[0] = 4;
                            q0.p[0] = a.p[0];
                            q0.p[1] = p24.as_mut_ptr().cast();
                            q0.i[0] = 0;
                            ap_op_raw(408, &mut q0)?;
                            let hs = unsafe { *hp.p[3].cast::<*mut c_void>() };
                            let ok = tfn(
                                3,
                                sift_vis_fetch as *mut c_void,
                                &[p24[8], p2u(t.as_mut_ptr().cast()), p2u(hs)],
                            )?;
                            *a = SiftApArgs {
                                u: [ok, key_of_tid(t), 0, 0, 0, 0, 0, 0],
                                ..Default::default()
                            };
                        } else if a.u[4] == 1 {
                            let mut sc = 0.0f32;
                            let ok = tfn(
                                3,
                                sift_rank_next as *mut c_void,
                                &[
                                    p1,
                                    p2u(t.as_mut_ptr().cast()),
                                    p2u((&mut sc as *mut f32).cast()),
                                ],
                            )?;
                            a.u[0] = ok;
                            a.u[1] = key_of_tid(t);
                            a.d[0] = f64::from(sc);
                        } else {
                            let mut p24 = [0u64; 24];
                            let mut q0 = SiftApArgs::default();
                            q0.u[0] = 4;
                            q0.p[0] = a.p[0];
                            q0.p[1] = p24.as_mut_ptr().cast();
                            q0.i[0] = 0;
                            ap_op_raw(408, &mut q0)?;
                            unsafe { *u2p(p24[13]).cast::<[u16; 3]>() = t };
                        }
                    }
                    0 => {
                        let [ps, na, ge] = fd_batch(
                            a.p[2],
                            [
                                FD_SIFTAGGSPEC_PAR_STRATEGY,
                                FD_SIFTAGGSPEC_NAGGS,
                                FD_SIFTAGGSPEC_GROUPS_EST,
                            ],
                        );
                        let s = if ps != 0 { ps } else { 1 };
                        let raw = tfn(60, sift_mem_raw_bytes as *mut c_void, &[1])?;
                        tfn(
                            342,
                            sift_mem_commit as *mut c_void,
                            &[
                                p2u(crate::agg_plan_ffi::ap_host::fd_addr(
                                    owner,
                                    FD_SIFTAGGPAROWNER_GRANT,
                                )),
                                p3,
                                raw,
                            ],
                        )?;
                        let nb = tfn(199, sift_vis_nblocks as *mut c_void, &[p2u(a.p[4])])?;
                        let nw = fd_get(a.p[1], FD_PARALLELCONTEXT_NWORKERS);
                        let rp = tfn(366, sift_agg_par_radix_parts as *mut c_void, &[s, nw])?;
                        let hml = tfn(127, get_hash_memory_limit as *mut c_void, &[])?;
                        *a = SiftApArgs {
                            u: [
                                (nb & 0xFFFF_FFFF) | ((nw & 0xFFFF_FFFF) << 32),
                                (na & 0xFFFF_FFFF) | (rp << 32),
                                hml,
                                s,
                                0,
                                0,
                                0,
                                0,
                            ],
                            d: [f64::from_bits(ge), 0.0, 0.0, 0.0, 0.0, 0.0],
                            ..Default::default()
                        };
                    }
                    1 => {
                        let nw = fd_get(a.p[1], FD_PARALLELCONTEXT_NWORKERS);
                        tfn(
                            363,
                            sift_agg_par_shape_fill as *mut c_void,
                            &[p2u(shape), p2, a.u[3], nw, 1, 0, 0, 0, a.d[0].to_bits(), 0],
                        )?;
                        let pb = 256 + typealign(256, a.i[1] as usize);
                        let lb = if p3 != 0 {
                            tfn(62, GetMemoryChunkSpace as *mut c_void, &[p3])?
                        } else {
                            0
                        };
                        let sb = typealign(8, a.u[4] as usize);
                        fd_set_batch(
                            shape,
                            [
                                (FD_SIFTAGGPARSHAPE_PREFIX_BYTES, pb as u64),
                                (FD_SIFTAGGPARSHAPE_LEADER_BYTES, lb),
                                (FD_SIFTAGGPARSHAPE_SHARED_BYTES, sb as u64),
                                (FD_SIFTAGGPARSHAPE_SHARED_BYTES, sb as u64),
                            ],
                        );
                        a.u[0] = tfn(183, sift_agg_par_admit as *mut c_void, &[p2u(shape), 0])?;
                    }
                    4 => {
                        if p1 != 0 {
                            tfn(31, sift_agg_par_run_end as *mut c_void, &[p1])?;
                            tfn(31, sift_agg_par_engine_end as *mut c_void, &[p2u(eng)])?;
                        }
                        let esc = p2 != 0 && fd_get(a.p[2], FD_SIFTAGGPARDSMHDR_ESCALATED) != 0;
                        let is_pw =
                            u64::from(crate::agg_plan_ffi::ap_inlines::is_parallel_worker()?);
                        *a = SiftApArgs {
                            u: [u64::from(esc), is_pw, 0, 0, 0, 0, 0, 0],
                            ..Default::default()
                        };
                    }
                    5 => {
                        let mut len: usize = 0;
                        a.p[0] = u2p(tfn(
                            22,
                            sift_index_dir_export as *mut c_void,
                            &[p1, p2u((&mut len as *mut usize).cast())],
                        )?);
                        a.u[0] = len as u64;
                    }
                    6 => {
                        a.u[0] = tfn(62, sift_agg_par_dsm_size as *mut c_void, &[p2u(shape)])?;
                        if a.u[3] != 0 {
                            tfn(
                                342,
                                sift_mem_commit as *mut c_void,
                                &[
                                    p2u(crate::agg_plan_ffi::ap_host::fd_addr(
                                        owner,
                                        FD_SIFTAGGPAROWNER_GRANT,
                                    )),
                                    0,
                                    0,
                                ],
                            )?;
                        }
                    }
                    7 => {
                        let fs = u2p(hp.u[1]);
                        let [rw, hv] = fd_batch(
                            fs,
                            [FD_SIFTAGGSCANSTATS_ROWS, FD_SIFTAGGSCANSTATS_HEAP_VET_ROWS],
                        );
                        if a.u[3] != 0 {
                            fd_set_batch(
                                fs,
                                [
                                    (FD_SIFTAGGSCANSTATS_ROWS, 0),
                                    (FD_SIFTAGGSCANSTATS_HEAP_VET_ROWS, 0),
                                    (FD_SIFTAGGSCANSTATS_HEAP_VET_ROWS, 0),
                                    (FD_SIFTAGGSCANSTATS_HEAP_VET_ROWS, 0),
                                ],
                            );
                        }
                        *a = SiftApArgs {
                            u: [rw, hv, 0, 0, 0, 0, 0, 0],
                            ..Default::default()
                        };
                    }
                    _ => {
                        let st = u2p(hp.u[0]);
                        fd_set_batch(
                            st,
                            [
                                (FD_SIFTHYBRIDSTORE_HOST, a.u[3]),
                                (FD_SIFTHYBRIDSTORE_HOT_CHAINS, u64::from(a.u[4] == 0)),
                                (FD_SIFTHYBRIDSTORE_EXACT_QUALS, u64::from(a.u[5] != 0)),
                                (FD_SIFTHYBRIDSTORE_ARG, p0),
                            ],
                        );
                        fd_set_batch(
                            st,
                            [
                                (FD_SIFTHYBRIDSTORE_SCAN_QUALS, s1_cb(24)),
                                (FD_SIFTHYBRIDSTORE_SCAN_BRIDGE, s1_cb(25)),
                                (FD_SIFTHYBRIDSTORE_SCAN_BRIDGE, s1_cb(25)),
                                (FD_SIFTHYBRIDSTORE_SCAN_BRIDGE, s1_cb(25)),
                            ],
                        );
                    }
                }
                Ok(true)
            }
            8 if a.u[2] == 10 && a.u[3] != 0 => {
                if a.u[3] == 1 {
                    let hp = hyb_shell_ptrs(a.p[0])?;
                    let vb_p = u2p(hp.u[3]).cast::<c_int>();
                    let vb = unsafe { *vb_p };
                    if vb != 0 {
                        tfn(379, ReleaseBuffer as *mut c_void, &[vb as u64])?;
                        unsafe { *vb_p = 0 };
                    }
                    return Ok(true);
                }
                if a.u[3] > 9 {
                    let hp = hyb_shell_ptrs(a.p[0])?;
                    a.p[0] = unsafe { *hp.p[3].cast::<*mut c_void>() };
                    return Ok(true);
                }
                match a.u[3] {
                    2 => {
                        let mut g0 = SiftApArgs::default();
                        ap_q(10, &mut g0);
                        let wm = (g0.i[0] / 2).max(64);
                        a.p[0] = u2p(tfn(
                            364,
                            tuplestore_begin_heap as *mut c_void,
                            &[0, 0, wm as u64],
                        )?);
                    }
                    3 => {
                        tfn(32, tuplestore_puttupleslot as *mut c_void, &[p1, p2])?;
                    }
                    4 => {
                        a.u[0] = tfn(307, tuplestore_gettupleslot as *mut c_void, &[p1, 1, 0, p2])?
                    }
                    5 => {
                        tfn(31, tuplestore_end as *mut c_void, &[p1])?;
                    }
                    6 => {
                        let sl = u2p(fd_get(a.p[0], FD_SCANSTATE_SS_SCANTUPLESLOT));
                        let td = fd_get(sl, FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR);
                        tfn(
                            365,
                            TupleDescCopyEntry as *mut c_void,
                            &[p1, a.u[4], td, a.u[4]],
                        )?;
                    }
                    7 => {
                        let es = fd_get(a.p[0], FD_PLANSTATE_STATE);
                        let snap = fd_get(u2p(es), FD_ESTATE_ES_SNAPSHOT);
                        tfn(32, PredicateLockRelation as *mut c_void, &[p1, snap])?;
                    }
                    8 => {
                        let sz = struct_size(SZ_SCANKEYDATA) as usize;
                        unsafe {
                            ptr::copy_nonoverlapping(
                                a.p[2].cast::<u8>().add(a.u[5] as usize * sz),
                                a.p[1].cast::<u8>().add(a.u[4] as usize * sz),
                                sz,
                            );
                        }
                    }
                    _ => {
                        let dc = fd_get(a.p[0], FD_EXPLAINSTATE_DEPARSE_CXT);
                        let ctx = tfn(25, set_deparse_context_plan as *mut c_void, &[dc, p1, p3])?;
                        let ex = tfn(21, make_ands_explicit as *mut c_void, &[p2])?;
                        a.p[0] = u2p(tfn(
                            226,
                            deparse_expression as *mut c_void,
                            &[ex, ctx, 0, 0],
                        )?);
                    }
                }
                let _ = dsa_allocate_extended as *const c_void;
                Ok(true)
            }
            _ => Ok(false),
        },
        _ => Ok(false),
    }
}
