use super::monthmap::{decode_node_block, join_monthmap, join_rings};
use super::*;

#[allow(clippy::too_many_arguments)]
unsafe fn coalesce_run(
    spec_shape: SiftScopeShapeC,
    spec_flags: u32,
    ns: &[NodeSrc],
    start: usize,
    src: &[SiftJoinSrcC],
    ref_fn: *const c_void,
    ref_arg: *mut c_void,
    cur: &mut NodeLoaded,
    next: &mut NodeLoaded,
    out: &mut SiftKeyNodeRecC,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    l2_days: *mut SiftScopeDayTableC,
    rec: &mut SiftKeyRecC,
    end_k_out: &mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
    let mut nrefs = 0u32;
    let mut mode = SIFT_COAL_MEM_RANGE;
    let mut cmembers: *mut i64 = ptr::null_mut();
    let mut ncmembers = 0u32;
    let mut cmembers_cap = 0u32;
    let mut cbloom: *mut c_char = ptr::null_mut();
    let mut cbloom_len = 0u32;
    let mut cbloom_members = 0u64;
    let mut sum_members = 0u64;
    let l1_meas = (spec_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
    let l1_sh = if l1_meas {
        meas_only_shape(spec_shape)
    } else {
        spec_shape
    };

    // SAFETY: zeroes `out`.
    unsafe { ptr::write_bytes(out, 0, 1) };
    let mut c_all = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    // SAFETY: initializes `c_all`.
    crate::try_status!(unsafe { scube_init_inner(c_all.as_mut_ptr(), l1_sh, err) });
    let mut c_months = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    let mut c_days = MaybeUninit::<SiftScopeDayTableC>::zeroed();
    // SAFETY: initializes `c_months` and `c_days`.
    unsafe {
        sift_smonth_init(c_months.as_mut_ptr());
        sift_sday_init(c_days.as_mut_ptr());
    }
    let mut c_excl: *mut SiftKeyExclC = ptr::null_mut();

    out.node.flags = SIFT_L1_ALL_PURE;
    out.node.member_lo = ns[start].nd.member_lo;
    out.node.member_hi = ns[start].nd.member_hi;

    let mut k = start;
    let mut status = SiftStatus::Ok;
    while k < ns.len() {
        let nd = &ns[k].nd;
        let nr_c = cur.nrefs as usize;
        refs[(nrefs as usize)..(nrefs as usize) + nr_c].copy_from_slice(&cur.refs[..nr_c]);
        nrefs += cur.nrefs;
        if (nd.flags & SIFT_L1_HAS_IMPURE) != 0 {
            out.node.flags = SIFT_L1_HAS_IMPURE;
        }
        if nd.member_lo < out.node.member_lo {
            out.node.member_lo = nd.member_lo;
        }
        if nd.member_hi > out.node.member_hi {
            out.node.member_hi = nd.member_hi;
        }
        sum_members += u64::from(nd.member_count);
        // SAFETY: folds member set / bloom.
        status = unsafe {
            sift_rs_f2a_join_coal_fold_members(
                nd,
                cur.blk,
                cur.blk_len,
                k == start,
                &mut mode,
                &mut cmembers,
                &mut ncmembers,
                &mut cmembers_cap,
                &mut cbloom,
                &mut cbloom_len,
                &mut cbloom_members,
                err,
            )
        };
        if !status.is_ok() {
            break;
        }
        // SAFETY: decodes node block into both L2 and coalesced L1 accumulators.
        status = unsafe {
            decode_node_block(
                spec_shape,
                spec_flags,
                ns[k].meta,
                nd,
                cur.blk,
                cur.blk_len,
                if l1_meas { ptr::null_mut() } else { all },
                if l1_meas { ptr::null_mut() } else { months },
                if l1_meas { ptr::null_mut() } else { l2_days },
                if l1_meas {
                    ptr::null_mut()
                } else {
                    &mut rec.excl
                },
                l1_sh,
                c_all.as_mut_ptr(),
                c_months.as_mut_ptr(),
                c_days.as_mut_ptr(),
                &mut c_excl,
                err,
            )
        };
        if !status.is_ok() {
            break;
        }
        if k == start {
            core::mem::swap(cur, next);
            next.valid = false;
            k += 1;
            continue;
        }
        if k + 1 < ns.len() && ns[k].part_id == ns[k + 1].part_id {
            let amem = if mode == SIFT_COAL_MEM_EXACT {
                u64::from(ncmembers)
            } else {
                cbloom_members
            };
            // SAFETY: checks coalescibility against next node.
            let meta_ok = unsafe {
                sift_join_coalescible_state(mode, nrefs, cbloom_len, amem, &ns[k + 1].nd)
            };
            // SAFETY: checks bloom candidate.
            let bloom_chk = !meta_ok
                && unsafe {
                    sift_join_bloom_pair_candidate(mode, nrefs, cbloom_len, &ns[k + 1].nd)
                };
            if meta_ok || bloom_chk {
                // SAFETY: loads next node with refs.
                status = unsafe {
                    load_node(
                        next,
                        &ns[k + 1],
                        &src[ns[k + 1].origin as usize],
                        true,
                        ref_fn,
                        ref_arg,
                        err,
                    )
                };
                if !status.is_ok() {
                    break;
                }
                let mut fits =
                    refs[(nrefs - 1) as usize].global_granule_idx < next.refs[0].global_granule_idx;
                if fits && !meta_ok {
                    let mut bfits = false;
                    // SAFETY: checks bloom union density.
                    status = unsafe {
                        sift_rs_f2a_join_bloom_union_fits(
                            cbloom,
                            cbloom_len,
                            &ns[k + 1].nd,
                            next.blk,
                            next.blk_len,
                            &mut bfits,
                            err,
                        )
                    };
                    if !status.is_ok() {
                        break;
                    }
                    fits = bfits;
                }
                if fits {
                    core::mem::swap(cur, next);
                    next.valid = false;
                    k += 1;
                    continue;
                }
            }
        }
        k += 1;
        break;
    }

    if status.is_ok() {
        out.node.member_count = sum_members.min(u64::from(u32::MAX)) as u32;
        // SAFETY: allocates StringInfo for coalesced L1 block.
        let mut blk = unsafe { crate::f2a_cube_ffi::stringinfo_new(1024) };
        let excl = if !c_excl.is_null() {
            // SAFETY: `c_excl` is non-null.
            unsafe {
                let ex = &*c_excl;
                (
                    if ex.all.row_count > 0 {
                        ptr::from_ref(&ex.all)
                    } else {
                        ptr::null()
                    },
                    ptr::from_ref(&ex.months),
                    ptr::from_ref(&ex.days),
                )
            }
        } else {
            (ptr::null(), ptr::null(), ptr::null())
        };
        // SAFETY: encodes coalesced L1 node.
        status = unsafe {
            crate::f2a_cube_ffi::build_end::coalesce::encode_coalesced_l1(
                &mut blk,
                &mut out.node,
                refs.as_ptr(),
                nrefs,
                mode,
                cmembers,
                ncmembers,
                cbloom,
                cbloom_len,
                c_all.as_ptr(),
                c_months.as_ptr(),
                c_days.as_ptr(),
                excl,
                None,
                err,
            )
        };
        if status.is_ok() {
            out.block = blk.data;
            out.block_len = blk.len as u32;
        } else {
            // SAFETY: frees buffer on failure.
            unsafe { pfree(blk.data.cast::<c_void>()) };
        }
    }

    // SAFETY: frees temporary buffers & accumulators.
    unsafe {
        pfree(cmembers.cast::<c_void>());
        pfree(cbloom.cast::<c_void>());
        key_excl_free(&mut c_excl);
        sift_scube_free(c_all.as_mut_ptr());
        sift_smonth_free(c_months.as_mut_ptr());
        sift_sday_free(c_days.as_mut_ptr());
    }
    *end_k_out = k;
    status
}

/// FFI entrypoint for `sift_join_key_stream`.
///
/// # Safety
/// `st`, `spec`, `src` (for `nsrc`), and `emitted_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_join_key_stream(
    st: *mut SiftEmitStreamState,
    spec: *const c_void,
    key: i64,
    src_ptr: *const SiftJoinSrcC,
    nsrc: u32,
    depth: *const u32,
    nrings: u32,
    wide: bool,
    coalesce_nodes: bool,
    ref_fn: *const c_void,
    ref_arg: *mut c_void,
    emitted_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, initializes `*emitted_out`, reads spec fields.
    unsafe {
        sift_f2a_phase_visit_join(0);
        *emitted_out = false;
    }
    let mut spec_shape = MaybeUninit::<SiftScopeShapeC>::zeroed();
    let mut spec_flags = 0u32;
    let mut spec_time_leaf = -1i16;
    let mut spec_meta_epoch = 0u64;
    let mut spec_legacy_f2 = false;
    // SAFETY: reads needed fields from `spec`.
    unsafe {
        sift_f2a_spec_join_full_info(
            spec,
            spec_shape.as_mut_ptr(),
            &mut spec_flags,
            &mut spec_time_leaf,
            &mut spec_meta_epoch,
            &mut spec_legacy_f2,
        );
    }
    // SAFETY: `spec_shape` was populated.
    let spec_shape = unsafe { spec_shape.assume_init() };
    let l1_meas = (spec_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
    let src = if nsrc == 0 {
        &[][..]
    } else {
        // SAFETY: `src_ptr` has `nsrc` entries.
        unsafe { core::slice::from_raw_parts(src_ptr, nsrc as usize) }
    };

    let mut cap = 1usize;
    for s in src {
        if !s.root.is_null() {
            // SAFETY: `s.root` is non-null.
            cap += unsafe { (*s.root).l1_count as usize };
        }
    }
    let mut ns: Vec<NodeSrc> = Vec::with_capacity(cap);
    for (si, s) in src.iter().enumerate() {
        if s.root.is_null() {
            continue;
        }
        // SAFETY: `s.root` is non-null.
        let rr = unsafe { &*s.root };
        for i in 0..rr.l1_count {
            let is_dirty = !s.dirty_node.is_null() && {
                // SAFETY: `i < rr.l1_count`.
                unsafe { *s.dirty_node.add(i as usize) }
            };
            if is_dirty {
                continue;
            }
            let mut stored = SiftScopeL1NodeC::default();
            // SAFETY: reads L1 node descriptor.
            crate::try_status!(unsafe {
                sift_f2a_scope_node_at(s.meta.cast::<c_void>(), rr.l1_first + i, &mut stored, err)
            });
            let nd = if !s.patched_nodes.is_null() {
                // SAFETY: `i < rr.l1_count`.
                let pn = unsafe { &*s.patched_nodes.add(i as usize) };
                if !pn.block.is_null() { pn.node } else { stored }
            } else {
                stored
            };
            let mut pid = 0u64;
            // SAFETY: resolves owning partition id for `stored`.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_node_part_id(s.meta, &stored, &mut pid, err)
            });
            ns.push(NodeSrc {
                meta: s.meta,
                nd,
                origin: si as u32,
                idx: i,
                part_id: pid,
            });
        }
    }
    if ns.is_empty() {
        return SiftStatus::Ok;
    }
    ns.sort_unstable_by(|a, b| {
        a.nd.member_lo
            .cmp(&b.nd.member_lo)
            .then_with(|| a.origin.cmp(&b.origin))
            .then_with(|| a.idx.cmp(&b.idx))
    });

    let mut all = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    // SAFETY: initializes `all`.
    crate::try_status!(unsafe { scube_init_inner(all.as_mut_ptr(), spec_shape, err) });
    let mut months = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    // SAFETY: initializes `months`.
    unsafe { sift_smonth_init(months.as_mut_ptr()) };
    let mut rec = MaybeUninit::<SiftKeyRecC>::zeroed();
    // SAFETY: zero-initialized POD.
    let rec = unsafe { rec.assume_init_mut() };
    if spec_time_leaf >= 0 {
        // SAFETY: allocates and initializes `rec.l2_days`.
        unsafe {
            rec.l2_days =
                palloc(size_of::<SiftScopeDayTableC>(), true).cast::<SiftScopeDayTableC>();
            sift_sday_init(rec.l2_days);
        }
    }

    let mut status = SiftStatus::Ok;
    if l1_meas {
        // SAFETY: merges L2 sources directly when L1 is meas-only.
        status = unsafe {
            sift_rs_f2a_join_merge_l2_sources(
                spec,
                src_ptr,
                nsrc,
                all.as_mut_ptr(),
                months.as_mut_ptr(),
                rec.l2_days,
                &mut rec.excl,
                err,
            )
        };
    }

    let mut cur = NodeLoaded::new();
    let mut next = NodeLoaded::new();
    let mut out_nnodes = 0u32;
    let mut members = 0u64;

    if status.is_ok() {
        // SAFETY: begins streaming key.
        status = unsafe { sift_rs_f2a_emit_stream_key_begin(st, err) };
    }
    let mut i = 0usize;
    let indep = independent_slices(spec_flags, spec_time_leaf);
    while status.is_ok() && i < ns.len() {
        // SAFETY: checks interrupts.
        status = unsafe { sift_host_check_interrupts(err) };
        if !status.is_ok() {
            break;
        }
        let s = &src[ns[i].origin as usize];
        let patched = !s.patched_nodes.is_null() && {
            // SAFETY: `ns[i].idx < l1_count`.
            unsafe { !(*s.patched_nodes.add(ns[i].idx as usize)).block.is_null() }
        };
        if next.valid {
            core::mem::swap(&mut cur, &mut next);
            next.valid = false;
        } else {
            // SAFETY: loads node `i`.
            status = unsafe { load_node(&mut cur, &ns[i], s, false, ref_fn, ref_arg, err) };
            if !status.is_ok() {
                break;
            }
        }
        let mut can_coal = coalesce_nodes
            && !indep
            && i + 1 < ns.len()
            && ns[i].part_id == ns[i + 1].part_id
            // SAFETY: pure pair coalescibility check.
            && unsafe { sift_join_coalescible_pair(&ns[i].nd, &ns[i + 1].nd) };
        let bloom_start = !can_coal
            && coalesce_nodes
            && !indep
            && i + 1 < ns.len()
            && ns[i].part_id == ns[i + 1].part_id
            && (ns[i].nd.flags & SIFT_L1_FULL_SHAPE) == 0
            && (ns[i].nd.flags & SIFT_L1_HAS_BLOOM) != 0
            // SAFETY: pure bloom candidate check.
            && unsafe {
                sift_join_bloom_pair_candidate(
                    SIFT_COAL_MEM_BLOOM,
                    u32::from(ns[i].nd.nrefs),
                    ns[i].nd.bloom_len,
                    &ns[i + 1].nd,
                )
            };
        if can_coal || bloom_start {
            // SAFETY: decodes refs of `cur` and loads `next`.
            status = unsafe { ensure_refs(&mut cur, &ns[i], s, ref_fn, ref_arg, err) };
            if !status.is_ok() {
                break;
            }
            // SAFETY: loads `next`.
            status = unsafe {
                load_node(
                    &mut next,
                    &ns[i + 1],
                    &src[ns[i + 1].origin as usize],
                    true,
                    ref_fn,
                    ref_arg,
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
            let ord_ok = cur.refs[(cur.nrefs - 1) as usize].global_granule_idx
                < next.refs[0].global_granule_idx;
            if ord_ok && !can_coal {
                let mut bfit = false;
                // SAFETY: checks bloom union density.
                status = unsafe {
                    sift_rs_f2a_join_bloom_nodes_fit(
                        &ns[i].nd,
                        cur.blk,
                        cur.blk_len,
                        &ns[i + 1].nd,
                        next.blk,
                        next.blk_len,
                        &mut bfit,
                        err,
                    )
                };
                if !status.is_ok() {
                    break;
                }
                can_coal = bfit;
            } else {
                can_coal = ord_ok;
            }
        }

        let mut nr = MaybeUninit::<SiftKeyNodeRecC>::zeroed();
        // SAFETY: zero-initialized POD.
        let nr = unsafe { nr.assume_init_mut() };
        if can_coal {
            let mut next_i = i;
            // SAFETY: coalesces run of nodes starting at `i`.
            status = unsafe {
                coalesce_run(
                    spec_shape,
                    spec_flags,
                    &ns,
                    i,
                    src,
                    ref_fn,
                    ref_arg,
                    &mut cur,
                    &mut next,
                    nr,
                    all.as_mut_ptr(),
                    months.as_mut_ptr(),
                    rec.l2_days,
                    rec,
                    &mut next_i,
                    err,
                )
            };
            i = next_i;
        } else {
            nr.node = ns[i].nd;
            nr.block_len = cur.blk_len;
            if patched {
                nr.block = cur.blk;
            } else {
                // SAFETY: computes 64-bit L1 base offset.
                status = unsafe {
                    sift_rs_f2a_scope_l1_base(ns[i].meta, &ns[i].nd, &mut nr.block_off, err)
                };
                nr.from = ns[i].meta.cast::<c_void>();
            }
            if status.is_ok() && src_needs_ref_rewrite(s, &ns[i].nd, ref_fn) {
                // SAFETY: decodes refs and rewrites node block.
                status = unsafe { ensure_refs(&mut cur, &ns[i], s, ref_fn, ref_arg, err) };
                if status.is_ok() {
                    // SAFETY: rewrites node refs.
                    status =
                        unsafe { rewrite_node_refs_buf(nr, cur.blk, cur.blk_len, &cur.refs, err) };
                }
            }
            if status.is_ok() && !l1_meas {
                // SAFETY: decodes node block into L2 accumulators.
                status = unsafe {
                    decode_node_block(
                        spec_shape,
                        spec_flags,
                        ns[i].meta,
                        &ns[i].nd,
                        cur.blk,
                        cur.blk_len,
                        all.as_mut_ptr(),
                        months.as_mut_ptr(),
                        rec.l2_days,
                        &mut rec.excl,
                        spec_shape,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        err,
                    )
                };
            }
            i += 1;
        }
        if status.is_ok() {
            // SAFETY: emits L1 node to stream.
            status = unsafe { sift_rs_f2a_emit_stream_l1_node(st, nr, err) };
        }
        if !nr.block.is_null() && (!patched || nr.block != cur.blk) {
            // SAFETY: frees temporary rewritten/coalesced block.
            unsafe { pfree(nr.block.cast_mut().cast::<c_void>()) };
        }
        out_nnodes += 1;
        members += u64::from(nr.node.member_count);
    }

    if status.is_ok() && !rec.excl.is_null() {
        // SAFETY: rolls up excl months to years.
        status = unsafe {
            sift_rs_f2a_syear_from_months(
                &mut (*rec.excl).years,
                spec_shape,
                &(*rec.excl).months,
                err,
            )
        };
    }

    if status.is_ok() {
        // SAFETY: `all` and `months` were initialized.
        let (all_r, mo_r) = unsafe { (all.assume_init_ref(), months.assume_init_ref()) };
        rec.root.scope_key = key;
        rec.root.row_count = all_r.row_count;
        rec.root.member_count = members.min(u64::from(u32::MAX)) as u32;
        rec.root.time_min = if all_r.has_time { all_r.time_min } else { 0 };
        rec.root.time_max = if all_r.has_time { all_r.time_max } else { 0 };
        rec.root.key_epoch = spec_meta_epoch;
        if spec_time_leaf >= 0 {
            // SAFETY: checks if months cover all rows.
            let covers = unsafe { sift_scope_months_cover(mo_r, all_r.row_count) };
            rec.root.flags |=
                SIFT_L2_NULL_TIME_KNOWN | if covers { 0 } else { SIFT_L2_HAS_NULL_TIME };
        }
        if out_nnodes == 1 {
            rec.root.flags |= SIFT_L2_SINGLE_L1;
        }

        let mut part_local = false;
        if l1_meas
            && !spec_legacy_f2
            && ns.len() > 1
            && !src[0].meta.is_null()
            // SAFETY: checks `SIFT_SMETA_PART_ALIGNED` flag on `src[0].meta`.
            && (unsafe { (*src[0].meta).hdr.flags } & SIFT_SMETA_PART_ALIGNED) != 0
        {
            let mut first_pid = 0u64;
            for node_s in &ns {
                if node_s.part_id == 0 {
                    continue;
                }
                if first_pid == 0 {
                    first_pid = node_s.part_id;
                } else if node_s.part_id != first_pid {
                    part_local = true;
                    break;
                }
            }
        }

        if part_local {
            rec.root.flags |= SIFT_L2_PART_LOCAL;
            if !rec.l2_days.is_null() {
                // SAFETY: frees `rec.l2_days`.
                unsafe {
                    sift_sday_free(rec.l2_days);
                    pfree(rec.l2_days.cast::<c_void>());
                }
                rec.l2_days = ptr::null_mut();
            }
        } else {
            let top2_min = ext_top2_key_min(all_r.row_count);
            // SAFETY: allocates StringInfo buffer for L2 block.
            let data = unsafe { palloc(1024, false) }.cast::<c_char>();
            let mut l2 = StringInfoDataC {
                data,
                len: 0,
                maxlen: 1024,
                cursor: 0,
            };
            // SAFETY: gets opt writers from stream.
            let opt = unsafe { sift_emit_stream_opt(st) };
            // SAFETY: encodes L2 block.
            status = unsafe {
                sift_rs_f2a_l2_block_ex(
                    &mut l2,
                    &mut rec.root,
                    all.as_ptr(),
                    months.as_ptr(),
                    opt,
                    top2_min,
                    err,
                )
            };
            if status.is_ok() {
                rec.l2block = l2.data;
                rec.l2block_len = l2.len as u32;
                rec.root.all_cube_off = 0;
                if mo_r.n > 0 {
                    rec.root.flags |= SIFT_L2_HAS_MONTHS;
                }
            } else {
                // SAFETY: frees buffer on failure.
                unsafe { pfree(l2.data.cast::<c_void>()) };
            }
        }
        if status.is_ok() {
            // SAFETY: joins rings.
            status = unsafe { join_rings(src, nrings, depth, wide, rec, err) };
        }
        if status.is_ok() {
            // SAFETY: joins monthmap.
            status = unsafe { join_monthmap(src, &ns, mo_r.n, rec, err) };
        }
        if status.is_ok() && !part_local && mo_r.n > 1 {
            // SAFETY: allocates and populates `rec.l2_years`.
            unsafe {
                rec.l2_years =
                    palloc(size_of::<SiftScopeYearTableC>(), true).cast::<SiftScopeYearTableC>();
            }
            // SAFETY: builds year table from months.
            status = unsafe {
                sift_rs_f2a_syear_from_months(rec.l2_years, spec_shape, months.as_ptr(), err)
            };
        }
        if status.is_ok() {
            // SAFETY: finishes streaming key.
            status = unsafe { sift_rs_f2a_emit_stream_key_finish(st, rec, err) };
        }
    }

    // SAFETY: frees `rec`, `all`, `months`.
    unsafe {
        sift_key_rec_free(rec, false);
        sift_scube_free(all.as_mut_ptr());
        sift_smonth_free(months.as_mut_ptr());
    }
    if status.is_ok() {
        // SAFETY: `emitted_out` is valid.
        unsafe { *emitted_out = true };
    }
    status
}
