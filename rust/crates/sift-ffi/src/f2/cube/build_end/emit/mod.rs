pub(crate) mod exports;
pub use self::exports::sift_rs_f2a_sbld_emit;

use super::*;

#[allow(clippy::too_many_arguments)]
unsafe fn build_end_emit(
    b: *mut c_void,
    out: *mut StringInfoDataC,
    output: *mut SiftScopeWriteC,
    stp: &mut *mut SiftEmitStreamState,
    em_pool: *mut SiftScopePoolC,
    em_pool_inited: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visits and reads view + spec.
    let (v, sp) = unsafe {
        sift_f2a_bld_phase_visit(3);
        sift_f2a_bld_phase_visit(4);
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp)
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let wide = unsafe { *v.total_granules } > SIFT_TOPK_COMPACT_GRANS;
    let has_time = sp.time_leaf >= 0;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let old_cx = unsafe { sift_f2a_mcxt_switch(v.run_cx) };

    // SAFETY: frees eviction heaps and home runs before emit.
    unsafe {
        sift_mheap_free(v.open);
        sift_mheap_free(v.open_small);
        sift_mheap_free(v.l2m_heap);
        if !(*v.open_size_ptr).is_null() {
            pfree((*v.open_size_ptr).cast::<c_void>());
            *v.open_size_ptr = ptr::null_mut();
        }
        if !(*v.l2m_size_ptr).is_null() {
            pfree((*v.l2m_size_ptr).cast::<c_void>());
            *v.l2m_size_ptr = ptr::null_mut();
        }
        if !(*v.homes).runs.is_null() {
            pfree((*v.homes).runs.cast::<c_void>());
            (*v.homes).runs = ptr::null_mut();
        }
    }

    let mut em = MaybeUninit::<SiftEmitC>::zeroed();
    let mut base_bins = MaybeUninit::<SiftScopeBaseBinsC>::zeroed();
    // SAFETY: populates `SiftEmitC` descriptor.
    let em = unsafe {
        let p = em.assume_init_mut();
        p.hdr.scope_ord = sp.scope_ord;
        p.map_meas = sp.map_meas;
        let mut bin_meas = sp.shape.bin_meas;
        if !sp.list_meas.is_null() {
            let lm = &*sp
                .list_meas
                .cast::<crate::flip3_f2_storage::cube_meas_ffi::CListMeasures>();
            if lm.n > 0 {
                bin_meas = mm_and(bin_meas, mm_low_bits(u32::from(lm.entry[0].avg_slot)));
            }
        }
        sift_f2a_bld_base_bins_of(
            bin_meas,
            sp.bin_cut_ptr,
            sp.map_meas,
            base_bins.as_mut_ptr(),
        );
        let bb = base_bins.assume_init_ref();
        p.base_bins = if mm_any(bb.bin_meas) {
            base_bins.as_ptr().cast::<c_void>()
        } else {
            ptr::null()
        };
        p.list_meas = sp.list_meas;
        p.absorbed = sp.absorbed;
        p.list_cube = *v.list_cube;
        p.hdr.njournals = if (sp.flags & SIFT_SMETA_TWO_HOP) != 0 {
            3
        } else {
            1
        };
        p.hdr.flags = sp.flags
            | if (*v.list_cube).len > 0 {
                SIFT_SMETA_LIST_CUBE
            } else {
                0
            };
        p.hdr.member_leaf = sp.member_leaf;
        p.hdr.time_leaf = sp.time_leaf;
        p.hdr.topk = u16::from(sp.topk);
        sift_emit_parts(p, sp.source, *v.parts_ptr, *v.nparts);
        p.hdr.total_granules = u64::from(*v.total_granules);
        p.hdr.schema_hash = sp.schema_hash;
        p.hdr.meta_epoch = sp.meta_epoch;
        ptr::copy_nonoverlapping(
            sp.stamps.as_ptr().cast::<u8>(),
            p.hdr.stamps.as_mut_ptr().cast::<u8>(),
            size_of::<[u64; 9]>(),
        );
        if (sp.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 {
            p.hdr.reserved[1] = sp.null_filter_leaf as i64 as u64;
        }
        if (sp.flags & SIFT_SMETA_DSETS) != 0 && sp.shape.ndsets >= 2 && sp.dset_filter_meas >= 0 {
            p.hdr.dset_filter_meas_p1 = (sp.dset_filter_meas + 1) as u16;
        }
        let nrings = *v.nrings;
        if nrings > 1 {
            let mut d = [0u8; 8];
            d[0] = nrings as u8;
            d[1] = ((1u32 << nrings) - 1) as u8;
            let mut ex = [-1i16; 3];
            let n = nrings as usize - 1;
            ex[..n].copy_from_slice(&sp.extra_leaf[..n]);
            ptr::copy_nonoverlapping(ex.as_ptr().cast::<u8>(), d.as_mut_ptr().add(2), 6);
            p.hdr.reserved[0] = u64::from_ne_bytes(d);
        }
        p.l0 = if !output.is_null() && (*output).len != 0 {
            SiftScopeSectionC {
                p: ptr::null(),
                len: (*output).len,
                off: 0,
                read: ptr::null(),
                arg: ptr::null_mut(),
            }
        } else {
            sift_scpool_section(v.l0pool)
        };
        p.l0_entries_sec = sift_scpool_section(v.entries_pool);
        p.l0_entries_untimed = !has_time;
        p.legacy_f2 = sp.legacy_f2;
        p.opt_stream_v2 = sp.opt_stream_v2;
        p.no_opt_streams = sp.no_opt_streams;
        p.ndims_meta = sp.shape.ndims;
        p.nrollups_meta = sp.shape.nrollups;
        p.l0_nentries =
            (p.l0_entries_sec.len / (scope_l0_entry_bytes(p.l0_entries_untimed) as u64)) as u32;
        sift_f2a_bld_testing_log_fanout(b, p.l0_nentries);
        p
    };

    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let tfl = unsafe { sift_f2a_temp_file_limit() };
    let pool_limit = if tfl == 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        (unsafe { *v.budget } as u64).max(BLCKSZ as u64)
    } else if sp.pool_limit > 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_f2a_sbld_stream_room(b) }.min(sp.pool_limit)
    } else {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_f2a_sbld_stream_room(b) }
    };

    // SAFETY: begins emit stream in `out_cx`.
    unsafe { sift_f2a_mcxt_switch(v.out_cx) };
    let mut st: *mut SiftEmitStreamState = ptr::null_mut();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let status_begin = unsafe {
        sift_rs_f2a_emit_stream_begin(out, output, em, pool_limit, v.run_cx, &mut st, err)
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_mcxt_switch(v.run_cx) };
    if !status_begin.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_mcxt_switch(old_cx) };
        return status_begin;
    }
    *stp = st;
    // SAFETY: binds budget/peak and closes L0 pools.
    unsafe {
        sift_emit_stream_set_budget(st, *v.pool_budget_ptr);
        if !sp.end_peak_bytes.is_null() {
            sift_emit_stream_set_peak(st, v.mcxt, sp.end_peak_bytes);
        }
        sift_scpool_close(v.l0pool);
        sift_scpool_close(v.entries_pool);
    }
    let zero_sec = crate::f2::cube::empty_section();
    em.l0 = zero_sec;
    em.l0_entries_sec = zero_sec;

    // Entity-month summary
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let em_acc = unsafe { *v.em_ptr };
    if !em_acc.is_null() {
        let em_lim = pool_limit.max(if sp.pool_limit > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            sp.pool_limit.min((unsafe { *v.budget } as u64) / 4)
        } else {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            (unsafe { *v.budget } as u64) / 4
        });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let st_em = unsafe {
            sift_rs_f2a_scpool_init_blk(em_pool, v.run_cx, em_lim, BLCKSZ as u32, 1, err)
        };
        if !st_em.is_ok() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_f2a_mcxt_switch(old_cx) };
            return st_em;
        }
        *em_pool_inited = true;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_scpool_attach_budget(em_pool, *v.pool_budget_ptr) };
        let mut em_wr = crate::f2::cube::pool_append_writer(em_pool);
        let mut em_ok = false;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let st_fin = unsafe {
            sift_rs_f2a_em_finish(
                em_acc,
                ptr::from_mut(&mut em_wr).cast::<c_void>(),
                &mut em_ok,
                err,
            )
        };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *v.em_ptr = ptr::null_mut() };
        if !st_fin.is_ok() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_f2a_mcxt_switch(old_cx) };
            return st_fin;
        }
        if em_ok {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            let st_seal = unsafe { sift_rs_f2a_scpool_seal(em_pool, err) };
            if !st_seal.is_ok() {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_f2a_mcxt_switch(old_cx) };
                return st_seal;
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            em.entity_month = unsafe { sift_scpool_section(em_pool) };
            if em.entity_month.len > 0 {
                em.hdr.flags |= SIFT_SMETA_EM_DAY_MASKS;
            }
        } else {
            em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
        }
    } else {
        em.hdr.flags &= !(SIFT_SMETA_ENTITY_MONTH | SIFT_SMETA_EM_DAY_MASKS);
    }

    let mut out_pcw = MaybeUninit::<SiftPartContribWriterC>::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let l1_lim = unsafe { (*v.l1pool).limit };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let st_pc = unsafe {
        sift_rs_f2a_sbld_pcontrib_prepare(b, out_pcw.as_mut_ptr(), l1_lim.min(pool_limit), err)
    };
    if !st_pc.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_mcxt_switch(old_cx) };
        return st_pc;
    }

    // Sort active keys and flushed L1 nodes
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nactive = unsafe { *v.nactive } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nnodes = unsafe { *v.nnodes } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let evictions = unsafe { *v.evictions };
    if nactive > 1 {
        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
        let ks = unsafe { core::slice::from_raw_parts_mut(*v.keys_ptr, nactive) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        ks.sort_unstable_by_key(|kp| unsafe { (**kp).ord });
    }
    if nnodes > 1 {
        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
        let ns = unsafe { core::slice::from_raw_parts_mut(*v.nodes_ptr, nnodes) };
        if evictions > 0 {
            ns.sort_unstable_by(|x, y| {
                x.pm_ord
                    .cmp(&y.pm_ord)
                    .then_with(|| x.first_arrival.cmp(&y.first_arrival))
            });
        } else {
            ns.sort_unstable_by(node_ord);
        }
    }

    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st_s1 = unsafe { sift_rs_f2a_scpool_seal(v.l1pool, err) };
    if !st_s1.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_mcxt_switch(old_cx) };
        return st_s1;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *v.spills_open } {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st_sp = unsafe { sift_rs_f2a_scpool_seal(v.spills, err) };
        if !st_sp.is_ok() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_f2a_mcxt_switch(old_cx) };
            return st_sp;
        }
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let l1_sec = unsafe { sift_scpool_section(v.l1pool) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { update_stream_room(b, &sp, st) };

    let mut key_cx = ptr::null_mut();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let st_kcx = unsafe {
        sift_f2a_allocset_exact_create(v.run_cx, c"scope build end key".as_ptr(), &mut key_cx, err)
    };
    if !st_kcx.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_mcxt_switch(old_cx) };
        return st_kcx;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_bld_register_key_cb(b, key_cx) };

    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nruns = unsafe { *v.nruns };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pm_nkeys = unsafe { (*v.pm).nkeys };
    if !sp.partial {
        let total = if nruns > 0 { pm_nkeys } else { nactive as u32 };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_bld_progress_phase(c"summaries".as_ptr(), u64::from(total)) };
    }
    let mut raw: *mut SiftSbldRawIterState = ptr::null_mut();
    if nruns > 0 {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let st_ro = unsafe { sift_rs_f2a_sbld_raw_open(b, &mut raw, err) };
        if !st_ro.is_ok() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_f2a_mcxt_delete_release(key_cx);
                sift_f2a_mcxt_switch(old_cx);
            }
            return st_ro;
        }
    }

    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cmp_u32_cb = unsafe { sift_f2a_bld_cmp_u32_cb() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nrings = unsafe { *v.nrings };
    let mut n = 0u32;
    let mut status = SiftStatus::Ok;

    for ki in 0..=pm_nkeys {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        status = unsafe { sift_host_check_interrupts(err) };
        if !status.is_ok() {
            break;
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let prev_cx = unsafe { sift_f2a_mcxt_switch(key_cx) };
        let mut k: *mut KeyAccC = ptr::null_mut();
        let mut ev_nodes = zero_sec;
        let mut ev_n = 0u32;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe {
            end_next_key(
                b,
                &v,
                raw,
                &l1_sec,
                ki,
                &mut n,
                &mut ev_nodes,
                &mut ev_n,
                &mut k,
                err,
            )
        };
        if !status.is_ok() || k.is_null() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_f2a_mcxt_switch(prev_cx) };
            break;
        }

        let mut rec = MaybeUninit::<SiftKeyRecC>::zeroed();
        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
        let rec = unsafe { rec.assume_init_mut() };
        let mut l2_years = MaybeUninit::<SiftScopeYearTableC>::zeroed();
        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
        let l2_years = unsafe { l2_years.assume_init_mut() };
        let mut excl_rec = MaybeUninit::<SiftKeyExclC>::zeroed();
        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
        let excl_rec = unsafe { excl_rec.assume_init_mut() };
        let mut final_node = MaybeUninit::<NodeRecC>::zeroed();
        let mut final_blk = StringInfoDataC::default();
        let mut has_final = false;
        let mut final_g = 0u32;
        let remap = v.end_remap;
        let mut mm = StringInfoDataC::default();
        let mut l2 = StringInfoDataC::default();
        let mut slot = StringInfoDataC::default();

        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe { settle_key(&sp, k, err) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if status.is_ok() && unsafe { (*k).l2_from_l1 } {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            status = unsafe { sift_rs_f2a_sbld_l2_from_nodes(b, k, &l1_sec, &ev_nodes, ev_n, err) };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if status.is_ok() && unsafe { (*k).spill_file >= 0 } {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            status = unsafe { sift_rs_f2a_sbld_unspill(b, k, &l1_sec, &ev_nodes, ev_n, err) };
        }
        if status.is_ok() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_scsort_init(
                    remap,
                    key_cx,
                    *v.pool_budget_ptr,
                    size_of::<SiftArrivalRangeC>() as u32,
                    cmp_u32_cb,
                    false,
                );
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if unsafe { (*k).nrefs > 0 } {
                has_final = true;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    sift_rs_f2a_sbld_encode_l1_node(
                        b,
                        k,
                        final_node.as_mut_ptr(),
                        &mut final_blk,
                        err,
                    )
                };
                if status.is_ok() {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    status = unsafe { sift_rs_f2a_sbld_fold_l1_to_l2(b, k, err) };
                }
                if status.is_ok() {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_sbld_release_open_l1(k) };
                }
            }
        }
        let mut pc_folded = false;
        if status.is_ok() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe {
                sift_rs_f2a_sbld_pcontrib_fold_key(
                    b,
                    k,
                    out_pcw.as_mut_ptr(),
                    ki,
                    &mut pc_folded,
                    err,
                )
            };
        }
        let part_local =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            pc_folded && !sp.partial && !sp.legacy_f2 && unsafe { (*v.end_time_order).n == 0 };
        if status.is_ok() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            status = unsafe { sift_rs_f2a_sbld_time_cut(b, k, true, err) };
        }
        let raw_n = ev_n + u32::from(has_final);
        if status.is_ok() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            status = unsafe { sift_rs_f2a_emit_stream_key_begin(st, err) };
        }
        if status.is_ok() {
            if evictions > 0 && raw_n > 1 {
                let mut mtotal = 0u64;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    emit_key_nodes_coalesced_stream(
                        &v,
                        &sp,
                        st,
                        &l1_sec,
                        &ev_nodes,
                        ev_n,
                        if has_final {
                            final_node.as_ptr()
                        } else {
                            ptr::null()
                        },
                        if has_final { &final_blk } else { ptr::null() },
                        pool_limit,
                        remap,
                        &mut rec.nnodes,
                        &mut final_g,
                        &mut mtotal,
                        err,
                    )
                };
                rec.root.member_count = mtotal.min(u64::from(u32::MAX)) as u32;
            } else {
                let mut pending = has_final;
                for j in 0..ev_n {
                    let mut node = MaybeUninit::<NodeRecC>::zeroed();
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        raw_node_at(&ev_nodes, ev_n, ptr::null(), j, node.assume_init_mut(), err)
                    };
                    if !status.is_ok() {
                        break;
                    }
                    // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
                    let node = unsafe { node.assume_init() };
                    if pending
                        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
                        && node_ord(&node, unsafe { final_node.assume_init_ref() })
                            != Ordering::Less
                    {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        status = unsafe {
                            emit_node_direct(
                                st,
                                &l1_sec,
                                final_node.assume_init_ref(),
                                final_blk.data.cast_const(),
                                remap,
                                &mut final_g,
                                err,
                            )
                        };
                        pending = false;
                        if !status.is_ok() {
                            break;
                        }
                    }
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        emit_node_direct(st, &l1_sec, &node, ptr::null(), remap, &mut final_g, err)
                    };
                    if !status.is_ok() {
                        break;
                    }
                }
                if status.is_ok() && pending {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        emit_node_direct(
                            st,
                            &l1_sec,
                            final_node.assume_init_ref(),
                            final_blk.data.cast_const(),
                            remap,
                            &mut final_g,
                            err,
                        )
                    };
                }
                rec.nnodes = raw_n;
                rec.root.member_count =
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { (*k).member_total }.min(u64::from(u32::MAX)) as u32;
            }
        }
        if has_final && !final_blk.data.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { pfree(final_blk.data.cast::<c_void>()) };
            final_blk.data = ptr::null_mut();
        }
        if status.is_ok() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let kr = unsafe { &mut *k };
            rec.root.scope_key = kr.scope_key;
            rec.root.key_epoch = sp.meta_epoch;
            if has_time {
                rec.root.flags |= SIFT_L2_NULL_TIME_KNOWN
                    | if kr.has_null_time {
                        SIFT_L2_HAS_NULL_TIME
                    } else {
                        0
                    };
            }
            rec.root.row_count = kr.l2_all.row_count;
            rec.root.time_min = if kr.l2_all.has_time {
                kr.l2_all.time_min
            } else {
                0
            };
            rec.root.time_max = if kr.l2_all.has_time {
                kr.l2_all.time_max
            } else {
                0
            };
            if rec.nnodes == 1 {
                rec.root.flags |= SIFT_L2_SINGLE_L1;
            }
            if part_local {
                rec.root.flags |= SIFT_L2_PART_LOCAL;
            } else {
                if kr.l2_months.n > 0 {
                    rec.root.flags |= SIFT_L2_HAS_MONTHS;
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if unsafe { (*v.end_time_order).n == 0 } {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    let top2_min = if unsafe { sift_emit_stream_is_shard(st) } || sp.no_opt_streams
                    {
                        2
                    } else {
                        ext_top2_key_min(kr.l2_all.row_count)
                    };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { strinfo_init(&mut l2) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        sift_rs_f2a_l2_block_ex(
                            &mut l2,
                            &mut rec.root,
                            &kr.l2_all,
                            &kr.l2_months,
                            sift_emit_stream_opt(st),
                            top2_min,
                            err,
                        )
                    };
                    rec.l2block = l2.data.cast_const();
                    rec.l2block_len = l2.len as u32;
                }
                if status.is_ok() && has_time {
                    if kr.l2_months.n > 1 {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        status = unsafe {
                            sift_rs_f2a_syear_from_months(l2_years, sp.shape, &kr.l2_months, err)
                        };
                    }
                    rec.l2_years = l2_years;
                    rec.l2_days = &mut kr.l2_days;
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if status.is_ok() && !kr.excl.is_null() && unsafe { (*kr.excl).all.row_count > 0 } {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                let er = unsafe { &*kr.excl };
                excl_rec.all = er.all;
                excl_rec.months = er.months;
                excl_rec.days = er.days;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    sift_rs_f2a_syear_from_months(&mut excl_rec.years, sp.shape, &er.months, err)
                };
                rec.excl = excl_rec;
            }
            if status.is_ok() {
                let mut any = false;
                for q in 0..(nrings as usize) {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let rq = unsafe { &*kr.ring.add(q) };
                    any |= rq.n > 0 || rq.invalid;
                }
                if any {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { strinfo_init(&mut slot) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        sift_rs_f2a_rings_write(
                            kr.ring,
                            nrings,
                            0,
                            wide,
                            ptr::from_mut(&mut slot).cast::<c_void>(),
                            &mut rec.root,
                            err,
                        )
                    };
                    if status.is_ok() && !rec.excl.is_null() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        unsafe {
                            sift_rings_excl_masks(
                                kr.ring,
                                nrings,
                                (*rec.excl).ring_excl_mask.as_mut_ptr(),
                            );
                        }
                    }
                    rec.topk = slot.data;
                    rec.topk_wide = wide;
                }
                for q in 0..(nrings as usize) {
                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                    unsafe { sift_topk_release(kr.ring.add(q)) };
                }
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if status.is_ok() && unsafe { (*v.end_time_order).n > 0 } {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                status = unsafe { sift_rs_f2a_sbld_time_emit(b, st.cast::<c_void>(), k, rec, err) };
            }
            if status.is_ok() && mmap_stored(&kr.mmap, final_g, u32::from(rec.root.nmonths)) {
                let mut ranges = zero_sec;
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                status = unsafe { sift_rs_f2a_scsort_finish(remap, &mut ranges, err) };
                if status.is_ok() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    unsafe { strinfo_init(&mut mm) };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        sift_rs_f2a_mmap_write(
                            &mut kr.mmap,
                            kr.narrivals,
                            &ranges,
                            ptr::from_mut(&mut mm).cast::<c_void>(),
                            err,
                        )
                    };
                }
                rec.monthmap = mm.data.cast_const();
                rec.root.monthmap_len = mm.len as u32;
                rec.root.flags |= SIFT_L2_HAS_MONTHMAP;
            }
            if status.is_ok()
                && !sp.end_peak_bytes.is_null()
                && ((ki & 15) == 0 || (ki as usize) + 1 == nactive)
            {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                let cur_bytes = unsafe { sift_f2a_mcxt_mem_allocated(v.mcxt, true) } as u64;
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    if cur_bytes > *sp.end_peak_bytes {
                        *sp.end_peak_bytes = cur_bytes;
                    }
                }
            }
            if status.is_ok() && (ki & 15) == 0 {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { update_stream_room(b, &sp, st) };
            }
            if status.is_ok() {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                status = unsafe { sift_rs_f2a_emit_stream_key_finish(st, rec, err) };
            }
            if status.is_ok() && !sp.partial {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_f2a_bld_progress_unit() };
            }
        }

        // Per-key cleanup
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_scsort_close(remap);
            if !raw.is_null() {
                sift_scpool_close(v.end_nodes);
            }
            if !l2.data.is_null() {
                pfree(l2.data.cast::<c_void>());
            } else {
                sift_scpool_close(v.end_time_block);
                sift_f2a_bld_zero_time_runs(b);
            }
            if has_time {
                sift_syear_free(l2_years);
            }
            if !rec.excl.is_null() {
                sift_syear_free(&mut (*rec.excl).years);
            }
            if !slot.data.is_null() {
                pfree(slot.data.cast::<c_void>());
            }
            if !mm.data.is_null() {
                pfree(mm.data.cast::<c_void>());
            }
            release_key_acc(k);
            sift_f2a_mcxt_switch(prev_cx);
            sift_f2a_mcxt_reset(key_cx);
            sift_f2a_bld_register_key_cb(b, key_cx);
        }
        if !status.is_ok() {
            break;
        }
    }

    if !raw.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_rs_f2a_sbld_raw_close(raw);
            let rp = if *v.raw_at == 0 { v.raw0 } else { v.raw1 };
            sift_scpool_close(rp);
        }
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_mcxt_delete_release(key_cx) };
    if !status.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_mcxt_switch(old_cx) };
        return status;
    }

    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        sift_scpool_close(v.l1pool);
        if *v.spills_open {
            sift_scpool_close(v.spills);
            *v.spills_open = false;
        }
        if !(*v.nodes_ptr).is_null() {
            pfree((*v.nodes_ptr).cast::<c_void>());
            *v.nodes_ptr = ptr::null_mut();
        }
        pfree((*v.keys_ptr).cast::<c_void>());
        *v.keys_ptr = ptr::null_mut();
    }

    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let homes_parts = unsafe { (*v.homes).parts.as_mut_ptr().cast::<SiftScopeSortC>() };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { (*homes_parts).n > 0 } {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        status = unsafe { sift_rs_f2a_scsort_finish(homes_parts, &mut em.route_parts, err) };
        if !status.is_ok() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_f2a_mcxt_switch(old_cx) };
            return status;
        }
    }
    em.dim_desc = sp.dim_desc;
    em.rollup_def = sp.rollup_def;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    em.pairs = if unsafe { (*v.mask_ptr).is_null() } && !sp.partial {
        v.pm
    } else {
        ptr::null()
    };
    em.dict_src = v.dict.cast_const();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *v.has_part_ids } && (sp.source.is_null() || !sp.source_has_write_owners) {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        em.part_owners = unsafe { *v.part_ids_ptr };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        em.part_phys_first = unsafe { *v.part_phys_first_ptr };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { (*out_pcw.as_ptr()).inited } {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe {
            sift_rs_f2a_pcw_finish(
                out_pcw.as_mut_ptr(),
                sp.shape,
                has_time,
                (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0,
                true,
                &mut em.part_contrib,
                err,
            )
        };
        if !status.is_ok() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_f2a_mcxt_switch(old_cx) };
            return status;
        }
    }

    let mut mp_pool = MaybeUninit::<SiftScopePoolC>::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mp_active = unsafe { (*v.mpost).active };
    if mp_active {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        status = unsafe { sift_rs_f2a_scpool_init(mp_pool.as_mut_ptr(), v.run_cx, l1_lim, err) };
        if status.is_ok() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_scpool_attach_budget(mp_pool.as_mut_ptr(), *v.pool_budget_ptr) };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let pids = if unsafe { *v.has_part_ids } {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *v.part_ids_ptr }
            } else {
                ptr::null()
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe {
                sift_rs_f2a_mpost_finish_source(
                    v.mpost,
                    sp.source,
                    *v.parts_ptr,
                    pids,
                    *v.nparts,
                    mp_pool.as_mut_ptr().cast::<c_void>(),
                    &mut em.member_postings,
                    err,
                )
            };
        }
        if !status.is_ok() {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_f2a_mcxt_switch(old_cx) };
            return status;
        }
    }

    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_f2a_mcxt_switch(v.out_cx) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    status = unsafe { sift_rs_f2a_emit_stream_finish(st, em, err) };
    let mut eb_c = SiftErrBuf::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        if mp_active {
            sift_scpool_close(mp_pool.as_mut_ptr());
        }
        let _ = sift_rs_f2a_pcw_close(out_pcw.as_mut_ptr(), &mut eb_c);
        let _ = sift_rs_f2a_pcw_close(v.pcw, &mut eb_c);
        sift_scsort_close(homes_parts);
        let _ = sift_rs_f2a_mpost_close(v.mpost, &mut eb_c);
        if status.is_ok() {
            *stp = ptr::null_mut();
        }
        sift_f2a_mcxt_switch(old_cx);
    }
    status
}
