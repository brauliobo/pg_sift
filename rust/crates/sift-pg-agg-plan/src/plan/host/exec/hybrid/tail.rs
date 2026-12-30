use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::{inlines, snapshot};
use crate::plan::host::{invoke, pg};
use core::ffi::c_void;
use sift_abi::PgNode;
use sift_pg_base::pg::pg_try_call;

fn handle_col_view_datum(
    a: &mut crate::plan::host::operations::ApStarExec,
) -> Result<bool, SiftError> {
    let cv = unsafe { &*a.input.cast::<ColView>() };
    let r = a.flags as usize;
    let ty = a.count as u32;
    let isn = !cv.isnull.is_null() && unsafe { *cv.isnull.add(r) };
    let tg = if !cv.tag.is_null() {
        unsafe { *cv.tag.add(r) }
    } else {
        0
    };
    if isn {
        *a = crate::plan::host::operations::ApStarExec::default().with_u(&[u64::from(tg == 0), 1]);
    } else if tg != 0 {
        a.action = 0;
    } else {
        let d = match ty {
            25 | 1043 => {
                (unsafe {
                    pg_try_call(|| {
                        (cstring_to_text_with_len(
                            (*cv.s.add(r)).cast_mut().cast(),
                            (u64::from(*cv.slen.add(r))) as i32,
                        ))
                        .cast::<sift_abi::PgNode>()
                    })
                }?) as usize as u64
            }
            1700 => {
                let iv = unsafe { *cv.i.add(r) };
                unsafe {
                    pg_try_call(|| {
                        (sift_agg_scaled_numeric(
                            sift_abi::ffi::CSiftI128 {
                                lo: iv as u64,
                                hi: if iv < 0 { -1 } else { 0 },
                            },
                            a.index as i32,
                        )) as u64
                    })
                }?
            }
            700 => u64::from((unsafe { *cv.f.add(r) } as f32).to_bits()),
            701 => unsafe { *cv.f.add(r) }.to_bits(),
            2950 => {
                let b = pg::alloc(16)?;
                unsafe {
                    sift_pg_base::guard::copy_opt((*cv.s.add(r)).cast::<u8>(), b.cast::<u8>(), 16)
                };
                (b) as usize as u64
            }
            1009 | 1007 | 1016 => {
                let ln = unsafe { *cv.slen.add(r) } as usize;
                let b = pg::alloc(ln as u64)?;
                unsafe {
                    sift_pg_base::guard::copy_opt((*cv.s.add(r)).cast::<u8>(), b.cast::<u8>(), ln)
                };
                (b) as usize as u64
            }
            _ => unsafe { pg_try_call(|| group_int_datum(ty, *cv.i.add(r))) }?,
        };
        *a = crate::plan::host::operations::ApStarExec::default().with_u(&[1, 0, d]);
    }
    Ok(true)
}

fn handle_rank_and_par(
    a: &mut crate::plan::host::operations::ApStarExec,
    p0: *mut u8,
    p1: *mut u8,
    p2: *mut u8,
    p3: *mut u8,
) -> Result<bool, SiftError> {
    let _ = (p0, p1, p2, p3);
    match a.value {
        1 => {
            let hp = hybrid_fields(a.state.cast());
            let hs = unsafe { *hp.heapslot.cast::<*mut PgNode>() };
            let idx_txt = s1_cb(26);
            if a.flags == 1 {
                let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(a.context.cast()) };
                let mut d = ptr::null_mut();
                let ok = inlines::sift_rank_verify_doc(
                    hp.vis.cast(),
                    hs,
                    a.input.cast(),
                    true,
                    &mut d,
                    idx_txt,
                    a.state.cast(),
                )? && crate::plan::host::invoke::bool_ptr_ptr(
                    sift_plan_recheck as *mut PgNode,
                    p3.cast(),
                    d,
                )? != 0;
                drop(_mcxt);
                unsafe {
                    pg_try_call(|| {
                        MemoryContextReset(p2.cast());
                    })
                }?;
                a.action = u64::from(ok);
            } else {
                a.action = u64::from(inlines::sift_rank_verify_doc(
                    hp.vis.cast(),
                    hs,
                    a.input.cast(),
                    a.count != 0,
                    a.context.cast(),
                    idx_txt,
                    a.state.cast(),
                )?);
            }
            Ok(true)
        }
        2 => {
            let hp = hybrid_fields(a.state.cast());
            a.state = if a.flags == 1 {
                let mut bl: usize = 0;
                let bind = crate::plan::host::invoke::ptr_ptr_ptr(
                    sift_par_get_bind as *mut PgNode,
                    hp.par.cast(),
                    (&raw mut bl).cast(),
                )?;
                let sd = unsafe {
                    pg_try_call(|| (sift_shared_dir(bind.cast())).cast::<sift_abi::PgNode>())
                }?;
                (crate::plan::host::invoke::ptr_ptr_ptr_ptr(
                    sift_state_open_dir as *mut PgNode,
                    p1.cast(),
                    p2.cast(),
                    sd.cast_mut().cast(),
                )?)
                .cast()
            } else if a.flags == 2 {
                (crate::plan::host::invoke::ptr_ptr_ptr_ptr(
                    sift_state_open_shared as *mut sift_abi::PgNode,
                    p1.cast(),
                    p2.cast(),
                    p3.cast(),
                )?)
                .cast()
            } else {
                (crate::plan::host::invoke::ptr_ptr_ptr(
                    sift_state_open as *mut PgNode,
                    p1.cast(),
                    p2.cast(),
                )?)
                .cast()
            };
            Ok(true)
        }
        3 => {
            let ver = s1_cb(5 + (a.flags.min(3) as u32));
            let rk = crate::plan::host::invoke::ptr_ptr_i64_ptr_ptr(
                sift_rank_begin as *mut sift_abi::PgNode,
                p1.cast(),
                a.index as u64,
                ver,
                p0.cast(),
            )?;
            if a.count != 0 {
                crate::plan::host::invoke::void_ptr(sift_rank_ties as *mut sift_abi::PgNode, rk)?;
            }
            a.state = rk.cast();
            Ok(true)
        }
        4 => {
            let hp = hybrid_fields(a.state.cast());
            let it = crate::plan::host::invoke::ptr_ptr(sift_iter_begin as *mut PgNode, p1.cast())?;
            if a.flags != 0 {
                let (cb, ctx) = if a.flags == 1 {
                    (s1_cb(9), hp.par)
                } else {
                    (s1_cb(10), p0.cast())
                };
                crate::plan::host::invoke::void_ptr_ptr_ptr(
                    sift_iter_ranges as *mut sift_abi::PgNode,
                    it,
                    cb,
                    ctx.cast(),
                )?;
            }
            a.state = it.cast();
            Ok(true)
        }
        5 => {
            let hp = hybrid_fields(a.state.cast());
            let chk = s1_cb(if a.size != 0 { 11 } else { 12 });
            let r = crate::plan::host::invoke::ptr_ptr_u32_ptr_size_ptr_ptr(
                sift_hybrid_begin as *mut sift_abi::PgNode,
                p1.cast(),
                a.flags,
                hp.store.cast(),
                a.count,
                chk,
                p0.cast(),
            )?;
            if (a.limit & 1) != 0 {
                crate::plan::host::invoke::void_ptr_ptr(
                    sift_hybrid_set_batch_check as *mut sift_abi::PgNode,
                    r,
                    s1_cb(13),
                )?;
            }
            if (a.limit >> 1) != 0 {
                crate::plan::host::invoke::void_ptr_i64(
                    sift_hybrid_set_limit as *mut PgNode,
                    r,
                    a.limit >> 1,
                )?;
            }
            a.state = r.cast();
            Ok(true)
        }
        _ => Ok(false),
    }
}

fn handle_chunk_scan(
    a: &mut crate::plan::host::operations::ApStarExec,
    p0: *mut u8,
    p1: *mut u8,
    p2: *mut u8,
    p3: *mut u8,
) -> Result<bool, SiftError> {
    let _ = (p0, p1, p2, p3);
    let hp = hybrid_fields(a.state.cast());
    match a.flags {
        0 => {
            a.action = crate::plan::host::invoke::bool_ptr_ptr_ptr_bool(
                sift_hybrid_b_chunk as *mut sift_abi::PgNode,
                p1.cast(),
                s1_cb(if a.count != 0 { 14 } else { 15 }),
                p0.cast(),
                a.size,
            )?
        }
        1 => {
            a.action = crate::plan::host::invoke::bool_ptr_ptr_ptr(
                sift_hybrid_b_chunk_pages as *mut sift_abi::PgNode,
                p1.cast(),
                s1_cb(16),
                hp.matches.cast(),
            )?
        }
        2 => {
            crate::plan::host::invoke::void_ptr_ptr_ptr(
                sift_hybrid_b_emit as *mut sift_abi::PgNode,
                p1.cast(),
                s1_cb(17),
                p0.cast(),
            )?;
            if !p2.is_null() {
                let base = a.input;
                let bt = fd_get(base.cast_const().cast(), FD_SIFTHYBRIDRUN_STATS_BRIDGE_TIDS);
                let re = fd_get(
                    base.cast_const().cast(),
                    FD_SIFTHYBRIDRUN_STATS_ROWS_EMITTED,
                );
                crate::plan::host::invoke::void_ptr_u64_u64_i64(
                    sift_rank_feedback as *mut sift_abi::PgNode,
                    p2.cast(),
                    bt,
                    re,
                    a.index as u64,
                )?;
            }
        }
        3 => {
            let nxt = s1_cb(if a.count == 0 {
                14
            } else if a.count == 1 {
                15
            } else {
                18
            });
            hybrid_b_loop(
                p1.cast(),
                0,
                nxt,
                p0.cast(),
                a.size != 0,
                s1_cb(19),
                p0.cast(),
            )?;
        }
        _ => {
            hybrid_b_loop(
                p1.cast(),
                1,
                s1_cb(20),
                p0.cast(),
                false,
                s1_cb(19),
                p0.cast(),
            )?;
        }
    }
    Ok(true)
}

fn handle_store_quals(
    a: &mut crate::plan::host::operations::ApStarExec,
    p0: *mut u8,
    p1: *mut u8,
    p2: *mut u8,
    p3: *mut u8,
) -> Result<bool, SiftError> {
    let _ = (p0, p1, p2, p3);
    let hp = hybrid_fields(a.state.cast());
    if a.flags == 7 {
        let st = hp.store;
        invoke::void_ptr_ptr_ptr(
            field_pointer(st.cast_const().cast(), FD_SIFTHYBRIDSTORE_SCAN_QUALS),
            fd_ptr(st.cast_const().cast(), FD_SIFTHYBRIDSTORE_ARG),
            s1_cb(if a.count != 0 { 22 } else { 23 }),
            p0.cast(),
        )?;
        return Ok(true);
    }
    let hy = field_pointer(a.input, FD_SIFTSTOREOPS_HYBRID);
    match a.flags {
        0 => {
            let es = fd_ptr(a.state.cast_const().cast(), FD_PLANSTATE_STATE);
            let snap = fd_ptr(es, FD_ESTATE_ES_SNAPSHOT);
            let f = invoke::ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr_ptr(
                field_pointer(hy.cast_const().cast(), FD_SIFTHYBRIDOPS_FOLD_BEGIN),
                p2.cast(),
                p3.cast(),
                a.slot.cast(),
                a.plan.cast(),
                snap,
                hp.fstats.cast(),
                s1_cb(21),
                p0.cast(),
            )?;
            let mut nc: c_int = 0;
            let cols = invoke::ptr_ptr_ptr(
                field_pointer(hy.cast_const().cast(), FD_SIFTHYBRIDOPS_FOLD_COLS),
                f,
                (&raw mut nc).cast(),
            )?;
            *a = crate::plan::host::operations::ApStarExec::default()
                .ptrs((f, cols))
                .with_u(&[nc as u32 as u64]);
        }
        1 => {
            invoke::void_ptr(
                field_pointer(hy.cast_const().cast(), FD_SIFTHYBRIDOPS_FOLD_END),
                p2.cast(),
            )?;
        }
        2 => {
            let base = a.output;
            let tid = fd_ptr(base.cast_const().cast(), FD_SIFTHYBRIDBATCH_TID);
            let cols = fd_ptr(base.cast_const().cast(), FD_SIFTHYBRIDBATCH_COLS);
            let sc = fd_ptr(base.cast_const().cast(), FD_SIFTHYBRIDBATCH_SCORE);
            let n = fd_get(base.cast_const().cast(), FD_SIFTHYBRIDBATCH_N);
            let vmt = fd_ptr(base.cast_const().cast(), FD_SIFTHYBRIDBATCH_VM_TRUSTED);
            let vma = fd_ptr(base.cast_const().cast(), FD_SIFTHYBRIDBATCH_VM_ARG);
            invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr(
                field_pointer(hy.cast_const().cast(), FD_SIFTHYBRIDOPS_FOLD_BATCH_SCORED),
                p2.cast(),
                tid,
                a.slot.cast(),
                a.plan.cast(),
                cols,
                sc,
                n,
                vmt,
                vma,
            )?;
        }
        3 => {
            invoke::void_ptr_ptr_ptr_ptr_ptr_ptr_int_ptr_ptr(
                field_pointer(hy.cast_const().cast(), FD_SIFTHYBRIDOPS_FOLD_BATCH_SCORED),
                p2.cast(),
                p3.cast(),
                a.slot.cast(),
                core::ptr::null_mut(),
                a.plan.cast(),
                a.keys.cast(),
                a.index as u64,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
            )?;
        }
        4 => {
            a.rows = invoke::u64_ptr(
                field_pointer(hy.cast_const().cast(), FD_SIFTHYBRIDOPS_SURVEY),
                p2.cast(),
            )? as f64
        }
        5 => {
            invoke::void_ptr_ptr_ptr(
                field_pointer(hy.cast_const().cast(), FD_SIFTHYBRIDOPS_SCAN),
                p2.cast(),
                p3.cast(),
                a.slot.cast(),
            )?;
        }
        _ => {
            a.action = invoke::bool_ptr(
                field_pointer(hy.cast_const().cast(), FD_SIFTHYBRIDOPS_TABLE_HAS_PREDS),
                p2.cast(),
            )?
        }
    }
    Ok(true)
}

fn handle_state_flags_low(
    a: &mut crate::plan::host::operations::ApStarExec,
    p0: *mut u8,
    p1: *mut u8,
    p2: *mut u8,
    p3: *mut u8,
) -> Result<bool, SiftError> {
    let _ = (p0, p1, p2, p3);
    let hp = hybrid_fields(a.state.cast());
    let (owner, shape, eng) = (hp.owner, hp.shape, hp.eng);
    match a.flags {
        3 => {
            let hdr = typealign(256, (p1 as usize as u64) as usize) as *mut u8;
            if a.count == 0 {
                a.state = hdr.cast();
            } else {
                let ah = sift_agg_par_dsm_block(unsafe { hdr.add(a.count as usize) }.cast());
                let magic = fd_get(ah.cast_const().cast(), FD_SIFTAGGPARDSMHDR_MAGIC);
                let coff = fd_get(ah.cast_const().cast(), FD_SIFTAGGPARDSMHDR_COORD_OFF);
                let sh = fd_get(ah.cast_const().cast(), FD_SIFTAGGPARDSMHDR_SEG_HANDLE);
                debug_assert_eq!(magic, 0x5336_5041);
                let seg = unsafe {
                    pg_try_call(|| (dsm_find_mapping((sh) as u32)).cast::<sift_abi::PgNode>())
                }?;
                crate::plan::host::invoke::void_ptr_ptr(
                    sift_par_worker_attach_custom as *mut PgNode,
                    (p2u(ah) + coff) as usize as *mut PgNode,
                    seg,
                )?;
                *a = crate::plan::host::operations::ApStarExec::default().ptrs((hdr, ah));
            }
        }
        2 => {
            let hdr = typealign(256, (p2 as usize as u64) as usize) as *mut u8;
            let off = typealign(256, a.index as usize);
            let g: [u32; 1] = [a.count as u32];
            if p3.is_null() {
                unsafe { sift_pg_base::guard::opt_slice_mut(hdr, a.index.max(0) as usize).fill(0) };
            } else {
                let mb = fd_get(shape.cast_const().cast(), FD_SIFTAGGPARSHAPE_MEM_BUDGET);
                unsafe {
                    pg_try_call(|| {
                        sift_mem_commit(
                            (crate::plan::host::client::fd_addr(
                                owner.cast(),
                                FD_SIFTAGGPAROWNER_GRANT,
                            ))
                            .cast(),
                            p3.cast(),
                            (mb) as usize,
                        );
                    })
                }?;
            }
            fd_set_ptr(owner.cast(), FD_SIFTAGGPAROWNER_LAUNCH, p1);
            let blk_p = unsafe { hdr.add(off) }.cast::<c_void>();
            let ah = if !p3.is_null() {
                let b = sift_agg_par_dsm_block(blk_p);
                unsafe {
                    pg_try_call(|| {
                        sift_agg_par_dsm_reinit(b.cast(), g.as_ptr().cast_mut().cast());
                    })
                }?;
                b
            } else {
                let seg = fd_ptr(a.input.cast_const().cast(), FD_PARALLELCONTEXT_SEG);
                (unsafe {
                    pg_try_call(|| {
                        (sift_agg_par_dsm_init(
                            blk_p.cast(),
                            seg.cast(),
                            shape.cast(),
                            g.as_ptr().cast_mut().cast(),
                        ))
                        .cast::<sift_abi::PgNode>()
                    })
                }?)
                .cast()
            };
            *a = crate::plan::host::operations::ApStarExec::default()
                .ptrs((hdr, ah))
                .with_u(&[off as u64]);
        }
        9 => {
            let mut t = tid_of_key(a.count);
            if a.size == 0 {
                let hs = unsafe { *hp.heapslot.cast::<*mut PgNode>() };
                let ok = unsafe {
                    pg_try_call(|| {
                        u64::from(sift_vis_fetch(
                            hp.vis.cast(),
                            t.as_mut_ptr().cast(),
                            hs.cast(),
                        ))
                    })
                }?;
                *a = crate::plan::host::operations::ApStarExec::default()
                    .with_u(&[ok, key_of_tid(t)]);
            } else if a.size == 1 {
                let mut sc = 0.0f32;
                let ok = crate::plan::host::invoke::bool_ptr_ptr_ptr(
                    sift_rank_next as *mut PgNode,
                    p1.cast(),
                    t.as_mut_ptr().cast(),
                    (&raw mut sc).cast(),
                )?;
                a.action = ok;
                a.value = key_of_tid(t);
                a.rows = f64::from(sc);
            } else {
                unsafe { *hp.out_tid.cast::<[u16; 3]>() = t };
            }
        }
        0 => {
            let base = a.context;
            let ps = fd_get(base.cast_const().cast(), FD_SIFTAGGSPEC_PAR_STRATEGY);
            let na = fd_get(base.cast_const().cast(), FD_SIFTAGGSPEC_NAGGS);
            let ge = fd_get(base.cast_const().cast(), FD_SIFTAGGSPEC_GROUPS_EST);
            let s = if ps != 0 { ps } else { 1 };
            let raw = unsafe { pg_try_call(|| (sift_mem_raw_bytes((1) as i32)) as u64) }?;
            unsafe {
                pg_try_call(|| {
                    sift_mem_commit(
                        (crate::plan::host::client::fd_addr(
                            owner.cast(),
                            FD_SIFTAGGPAROWNER_GRANT,
                        ))
                        .cast(),
                        p3.cast(),
                        (raw) as usize,
                    );
                })
            }?;
            let nb = unsafe { pg_try_call(|| (sift_vis_nblocks(a.slot.cast())) as u64) }?;
            let nw = fd_get(a.input.cast_const().cast(), FD_PARALLELCONTEXT_NWORKERS);
            let rp = crate::plan::host::invoke::u32_u32_int(
                sift_agg_par_radix_parts as *mut PgNode,
                s,
                nw,
            )?;
            let hml = unsafe { pg_try_call(|| (get_hash_memory_limit()) as u64) }?;
            *a = crate::plan::host::operations::ApStarExec::default()
                .with_u(&[
                    (nb & 0xFFFF_FFFF) | ((nw & 0xFFFF_FFFF) << 32),
                    (na & 0xFFFF_FFFF) | (rp << 32),
                    hml,
                    s,
                ])
                .with_d(&[f64::from_bits(ge)]);
        }
        1 => {
            let nw = fd_get(a.input.cast_const().cast(), FD_PARALLELCONTEXT_NWORKERS);
            crate::plan::host::invoke::void_ptr_ptr_u32_int_int_size_int_int_f64_u64(
                sift_agg_par_shape_fill as *mut PgNode,
                shape.cast(),
                p2.cast(),
                a.count,
                nw,
                1,
                0,
                0,
                0,
                a.rows.to_bits(),
                0,
            )?;
            let pb = 256 + typealign(256, a.index as usize);
            let lb = if !p3.is_null() {
                unsafe { pg_try_call(|| (GetMemoryChunkSpace(p3.cast())) as u64) }?
            } else {
                0
            };
            let sb = typealign(8, a.size as usize);
            fd_set(shape.cast(), FD_SIFTAGGPARSHAPE_PREFIX_BYTES, pb as u64);
            fd_set(shape.cast(), FD_SIFTAGGPARSHAPE_LEADER_BYTES, lb);
            fd_set(shape.cast(), FD_SIFTAGGPARSHAPE_SHARED_BYTES, sb as u64);
            a.action = crate::plan::host::invoke::ptr_ptr_u64(
                sift_agg_par_admit as *mut PgNode,
                shape.cast(),
                0,
            )? as usize as u64;
        }
        4 => {
            if !p1.is_null() {
                crate::plan::host::invoke::void_ptr(
                    sift_agg_par_run_end as *mut PgNode,
                    p1.cast(),
                )?;
                crate::plan::host::invoke::void_ptr(
                    sift_agg_par_engine_end as *mut PgNode,
                    eng.cast(),
                )?;
            }
            let esc = !p2.is_null()
                && fd_get(a.context.cast_const().cast(), FD_SIFTAGGPARDSMHDR_ESCALATED) != 0;
            let is_pw = u64::from(inlines::is_parallel_worker()?);
            *a = crate::plan::host::operations::ApStarExec::default()
                .with_u(&[u64::from(esc), is_pw]);
        }
        5 => {
            let mut len: usize = 0;
            a.state = (crate::plan::host::invoke::ptr_ptr_ptr(
                sift_index_dir_export as *mut sift_abi::PgNode,
                p1.cast(),
                (&raw mut len).cast(),
            )?)
            .cast();
            a.action = len as u64;
        }
        6 => {
            a.action = crate::plan::host::invoke::u64_ptr(
                sift_agg_par_dsm_size as *mut PgNode,
                shape.cast(),
            )?;
            if a.count != 0 {
                unsafe {
                    pg_try_call(|| {
                        sift_mem_commit(
                            (crate::plan::host::client::fd_addr(
                                owner.cast(),
                                FD_SIFTAGGPAROWNER_GRANT,
                            ))
                            .cast(),
                            core::ptr::null_mut(),
                            (0) as usize,
                        );
                    })
                }?;
            }
        }
        7 => {
            let fs = hp.fstats;
            let rw = fd_get(fs.cast_const().cast(), FD_SIFTAGGSCANSTATS_ROWS);
            let hv = fd_get(fs.cast_const().cast(), FD_SIFTAGGSCANSTATS_HEAP_VET_ROWS);
            if a.count != 0 {
                fd_set(fs.cast(), FD_SIFTAGGSCANSTATS_ROWS, 0);
                fd_set(fs.cast(), FD_SIFTAGGSCANSTATS_HEAP_VET_ROWS, 0);
            }
            *a = crate::plan::host::operations::ApStarExec::default().with_u(&[rw, hv]);
        }
        _ => {
            let st = hp.store;
            fd_set(st.cast(), FD_SIFTHYBRIDSTORE_HOST, a.count);
            fd_set(
                st.cast(),
                FD_SIFTHYBRIDSTORE_HOT_CHAINS,
                u64::from(a.size == 0),
            );
            fd_set(
                st.cast(),
                FD_SIFTHYBRIDSTORE_EXACT_QUALS,
                u64::from(a.limit != 0),
            );
            fd_set_ptr(st.cast(), FD_SIFTHYBRIDSTORE_ARG, p0);
            fd_set_ptr(st.cast(), FD_SIFTHYBRIDSTORE_SCAN_QUALS, s1_cb(24));
            fd_set_ptr(st.cast(), FD_SIFTHYBRIDSTORE_SCAN_BRIDGE, s1_cb(25));
        }
    }
    Ok(true)
}

fn handle_state_flags_high(
    a: &mut crate::plan::host::operations::ApStarExec,
    p0: *mut u8,
    p1: *mut u8,
    p2: *mut u8,
    p3: *mut u8,
) -> Result<bool, SiftError> {
    let _ = (p0, p1, p2, p3);
    if a.count == 1 {
        let hp = hybrid_fields(a.state.cast());
        let vb_p = hp.vmbuf.cast::<c_int>();
        let vb = unsafe { *vb_p };
        if vb != 0 {
            unsafe {
                pg_try_call(|| {
                    ReleaseBuffer((vb as u64) as i32);
                })
            }?;
            unsafe { *vb_p = 0 };
        }
        return Ok(true);
    }
    if a.count > 9 {
        let hp = hybrid_fields(a.state.cast());
        a.state = unsafe { (*hp.heapslot.cast::<*mut PgNode>()).cast() };
        return Ok(true);
    }
    match a.count {
        2 => {
            let settings = snapshot::planner_settings();
            let wm = (settings.work_mem / 2).max(64);
            a.state = (unsafe {
                pg_try_call(|| {
                    (tuplestore_begin_heap(false, false, (wm as u64) as i32))
                        .cast::<sift_abi::PgNode>()
                })
            }?)
            .cast();
        }
        3 => {
            unsafe {
                pg_try_call(|| {
                    tuplestore_puttupleslot(p1.cast(), p2.cast());
                })
            }?;
        }
        4 => {
            a.action = unsafe {
                pg_try_call(|| {
                    u64::from(tuplestore_gettupleslot(p1.cast(), true, false, p2.cast()))
                })
            }?
        }
        5 => {
            unsafe {
                pg_try_call(|| {
                    tuplestore_end(p1.cast());
                })
            }?;
        }
        6 => {
            let sl = field_pointer(a.state, FD_SCANSTATE_SS_SCANTUPLESLOT);
            let td = fd_ptr(
                sl.cast_const().cast(),
                FD_TUPLETABLESLOT_TTS_TUPLEDESCRIPTOR,
            );
            unsafe {
                pg_try_call(|| {
                    TupleDescCopyEntry(p1.cast(), (a.size) as i16, td.cast(), (a.size) as i16);
                })
            }?;
        }
        7 => {
            let es = fd_ptr(a.state.cast_const().cast(), FD_PLANSTATE_STATE);
            let snap = fd_ptr(es, FD_ESTATE_ES_SNAPSHOT);
            unsafe {
                pg_try_call(|| {
                    PredicateLockRelation(p1.cast(), snap.cast());
                })
            }?;
        }
        8 => {
            let sz = struct_size(SZ_SCANKEYDATA) as usize;
            unsafe {
                sift_pg_base::guard::copy_opt(
                    a.context.cast::<u8>().add(a.limit as usize * sz),
                    a.input.cast::<u8>().add(a.size as usize * sz),
                    sz,
                );
            }
        }
        _ => {
            let dc = fd_ptr(a.state.cast_const().cast(), FD_EXPLAINSTATE_DEPARSE_CXT);
            let ctx = unsafe {
                pg_try_call(|| {
                    (set_deparse_context_plan(dc.cast(), p1.cast(), p3.cast()))
                        .cast::<sift_abi::PgNode>()
                })
            }?;
            let ex = unsafe {
                pg_try_call(|| (make_ands_explicit(p2.cast())).cast::<sift_abi::PgNode>())
            }?;
            a.state = (unsafe {
                pg_try_call(|| {
                    (deparse_expression(ex.cast(), ctx.cast(), false, false))
                        .cast::<sift_abi::PgNode>()
                })
            }?)
            .cast();
        }
    }
    let _ = dsa_allocate_extended as *const PgNode;
    Ok(true)
}

pub fn handle_part(a: &mut crate::plan::host::operations::ApStarExec) -> Result<bool, SiftError> {
    if a.action != 4 || a.kind != 10 {
        return Ok(false);
    }
    let [p0, p1, p2, p3] = [a.state, a.input, a.context.cast(), a.output];
    match a.value {
        0 => handle_col_view_datum(a),
        1..=5 => handle_rank_and_par(a, p0, p1, p2, p3),
        6 => handle_chunk_scan(a, p0, p1, p2, p3),
        7 => handle_store_quals(a, p0, p1, p2, p3),
        8 if matches!(a.flags, 0..=9) => handle_state_flags_low(a, p0, p1, p2, p3),
        8 if a.flags == 10 && a.count != 0 => handle_state_flags_high(a, p0, p1, p2, p3),
        _ => Ok(false),
    }
}
