use super::monthmap::{DecodeNodeBlockArgs, decode_node_block, join_monthmap, join_rings};
use super::*;
use sift_pg_base::zero::FromZeros;
struct CoalesceRunArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    spec_shape: SiftScopeShapeC,
    spec_flags: u32,
    ns: &'a0 [NodeSrc],
    start: usize,
    src: &'a1 [SiftJoinSrcC],
    ref_fn: *const c_void,
    ref_arg: *mut c_void,
    cur: &'a2 mut NodeLoaded,
    next: &'a3 mut NodeLoaded,
    out: &'a4 mut SiftKeyNodeRecC,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    l2_days: *mut SiftScopeDayTableC,
    rec: &'a5 mut SiftKeyRecC,
    end_k_out: &'a6 mut usize,
    err: *mut SiftErrBuf,
}
unsafe fn coalesce_run(
    CoalesceRunArgs {
        spec_shape,
        spec_flags,
        ns,
        start,
        src,
        ref_fn,
        ref_arg,
        cur,
        next,
        out,
        all,
        months,
        l2_days,
        rec,
        end_k_out,
        err,
    }: CoalesceRunArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let (mut nrefs, mut mode) = (0u32, SIFT_COAL_MEM_RANGE);
        let mut cmembers: *mut i64 = ptr::null_mut();
        let (mut ncmembers, mut cmembers_cap) = (0u32, 0u32);
        let mut cbloom: *mut c_char = ptr::null_mut();
        let (mut cbloom_len, mut cbloom_members, mut sum_members) = (0u32, 0u64, 0u64);
        let l1_meas = (spec_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
        let l1_sh = if l1_meas {
            meas_only_shape(spec_shape)
        } else {
            spec_shape
        };
        ptr::write_bytes(out, 0, 1);
        let mut c_all = SiftScopeCubeAccC::default();
        crate::try_status!(scube_init_inner(&raw mut c_all, l1_sh, err));
        let mut c_months = SiftScopeMonthTableC::default();
        let mut c_days = SiftScopeDayTableC::default();
        sift_smonth_init(&raw mut c_months);
        sift_sday_init(&raw mut c_days);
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
            status = sift_rs_f2a_join_coal_fold_members(
                nd,
                cur.blk,
                cur.blk_len,
                k == start,
                &mut mode,
                &mut cmembers,
                SiftRsF2aJoinCoalFoldMembersArgs::new(
                    &mut ncmembers,
                    &mut cmembers_cap,
                    &mut cbloom,
                    &mut cbloom_len,
                    &mut cbloom_members,
                    err,
                ),
            );
            if !status.is_ok() {
                break;
            }
            status = decode_node_block(DecodeNodeBlockArgs {
                spec_shape,
                spec_flags,
                meta: ns[k].meta,
                nd,
                blk: cur.blk,
                blk_len: cur.blk_len,
                all: if l1_meas { ptr::null_mut() } else { all },
                months: if l1_meas { ptr::null_mut() } else { months },
                days: if l1_meas { ptr::null_mut() } else { l2_days },
                excl: if l1_meas {
                    ptr::null_mut()
                } else {
                    &mut rec.excl
                },
                c_shape: l1_sh,
                c_all: &raw mut c_all,
                c_months: &raw mut c_months,
                c_days: &raw mut c_days,
                c_excl: &mut c_excl,
                err,
            });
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
                let meta_ok =
                    sift_join_coalescible_state(mode, nrefs, cbloom_len, amem, &ns[k + 1].nd);
                let bloom_chk = !meta_ok
                    && sift_join_bloom_pair_candidate(mode, nrefs, cbloom_len, &ns[k + 1].nd);
                if meta_ok || bloom_chk {
                    status = load_node(
                        next,
                        &ns[k + 1],
                        &src[ns[k + 1].origin as usize],
                        true,
                        ref_fn,
                        ref_arg,
                        err,
                    );
                    if !status.is_ok() {
                        break;
                    }
                    let mut fits = refs[(nrefs - 1) as usize].global_granule_idx
                        < next.refs[0].global_granule_idx;
                    if fits && !meta_ok {
                        let mut bfits = false;
                        status = sift_rs_f2a_join_bloom_union_fits(
                            cbloom,
                            cbloom_len,
                            &ns[k + 1].nd,
                            next.blk,
                            next.blk_len,
                            &mut bfits,
                            err,
                        );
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
            let mut blk = crate::f2::cube::stringinfo_new(1024);
            let excl = if !c_excl.is_null() {
                {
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
            status = crate::f2::cube::build_end::coalesce::encode_coalesced_l1(
                crate::f2::cube::build_end::coalesce::EncodeCoalescedL1Args {
                    blk: &mut blk,
                    d: &mut out.node,
                    refs: refs.as_ptr(),
                    nrefs,
                    mode,
                    cmembers,
                    ncmembers,
                    bloom: cbloom,
                    bloom_len: cbloom_len,
                    c_all: &raw const c_all,
                    c_months: &raw const c_months,
                    c_days: &raw const c_days,
                    excl,
                    top2_min: None,
                    err,
                },
            );
            if status.is_ok() {
                out.block = blk.data;
                out.block_len = blk.len as u32;
            } else {
                pfree(blk.data);
            }
        }
        {
            pfree(cmembers);
            pfree(cbloom);
            key_excl_free(&mut c_excl);
            sift_scube_free(&raw mut c_all);
            sift_smonth_free(&raw mut c_months);
            sift_sday_free(&raw mut c_days);
        }
        *end_k_out = k;
        status
    }
}
pub(crate) struct SiftRsF2aJoinKeyStreamArgs<'a0, 'a1> {
    pub(crate) st: *mut SiftEmitStreamState,
    pub(crate) spec: &'a0 crate::cube::abi::SiftScopeBuildSpecC,
    pub(crate) key: i64,
    pub(crate) src_ptr: *const SiftJoinSrcC,
    pub(crate) nsrc: u32,
    pub(crate) depth: *const u32,
    pub(crate) nrings: u32,
    pub(crate) wide: bool,
    pub(crate) coalesce_nodes: bool,
    pub(crate) allow_part_local: bool,
    pub(crate) ref_fn: *const c_void,
    pub(crate) ref_arg: *mut c_void,
    pub(crate) emitted_out: &'a1 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2a_join_key_stream(
    SiftRsF2aJoinKeyStreamArgs {
        st,
        spec,
        key,
        src_ptr,
        nsrc,
        depth,
        nrings,
        wide,
        coalesce_nodes,
        allow_part_local,
        ref_fn,
        ref_arg,
        emitted_out,
        err,
    }: SiftRsF2aJoinKeyStreamArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        sift_f2a_phase_visit_join(0);
        *emitted_out = false;
        let mut spec_shape: SiftScopeShapeC = FromZeros::new_zeroed();
        let (mut spec_flags, mut spec_time_leaf, mut spec_meta_epoch) = (0u32, -1i16, 0u64);
        let mut spec_legacy_f2 = false;
        sift_f2a_spec_join_full_info(
            spec,
            &raw mut spec_shape,
            &mut spec_flags,
            &mut spec_time_leaf,
            &mut spec_meta_epoch,
            &mut spec_legacy_f2,
        );
        let l1_meas = (spec_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
        let src = if nsrc == 0 {
            &[][..]
        } else {
            core::slice::from_raw_parts(src_ptr, nsrc as usize)
        };
        let mut cap = 1usize;
        for s in src {
            if !s.root.is_null() {
                cap += (*s.root).l1_count as usize;
            }
        }
        let mut ns: Vec<NodeSrc> = Vec::with_capacity(cap);
        for (si, s) in src.iter().enumerate() {
            if s.root.is_null() {
                continue;
            }
            let rr = &*s.root;
            for i in 0..rr.l1_count {
                let is_dirty = !s.dirty_node.is_null() && { *s.dirty_node.add(i as usize) };
                if is_dirty {
                    continue;
                }
                let mut stored = SiftScopeL1NodeC::default();
                crate::try_status!(sift_f2a_scope_node_at(
                    s.meta,
                    rr.l1_first + i,
                    &mut stored,
                    err
                ));
                let nd = if !s.patched_nodes.is_null() {
                    let pn = &*s.patched_nodes.add(i as usize);
                    if !pn.block.is_null() { pn.node } else { stored }
                } else {
                    stored
                };
                let mut pid = 0u64;
                crate::try_status!(sift_rs_f2a_scope_node_part_id(
                    s.meta, &stored, &mut pid, err
                ));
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
        sift_host::sort::sort_unstable_by(&mut ns[..], &mut |a, b| {
            a.nd.member_lo
                .cmp(&b.nd.member_lo)
                .then_with(|| a.origin.cmp(&b.origin))
                .then_with(|| a.idx.cmp(&b.idx))
        });
        let src0_part_aligned = !src[0].meta.is_null()
            && ((*src[0].meta).hdr.flags & SIFT_SMETA_PART_ALIGNED) != 0;
        let part_local = sift_f2_cube::part_local::compute_part_local(
            allow_part_local,
            l1_meas,
            spec_legacy_f2,
            src0_part_aligned,
            ns.iter().map(|n| n.part_id),
        );
        let clean_part_local_meta = if part_local
            && (spec_flags & SIFT_SMETA_DUAL_EXCL) == 0
            && src
                .iter()
                .all(|s| s.root.is_null() || (s.dirty_node.is_null() && s.kept_cube.is_null()))
        {
            sift_f2_cube::part_local::fold_part_local_roots(
                src.iter().filter(|s| !s.root.is_null()).map(|s| {
                    let rr = &*s.root;
                    sift_f2_cube::part_local::PartLocalRootInput {
                        row_count: rr.row_count,
                        time_min: rr.time_min,
                        time_max: rr.time_max,
                        nmonths: rr.nmonths,
                        null_time_known: (rr.flags & SIFT_L2_NULL_TIME_KNOWN) != 0,
                        has_null_time: (rr.flags & SIFT_L2_HAS_NULL_TIME) != 0,
                        has_monthmap: (rr.flags & SIFT_L2_HAS_MONTHMAP) != 0,
                    }
                }),
                spec_time_leaf >= 0,
            )
        } else {
            None
        };
        let mut all = SiftScopeCubeAccC::default();
        let all_inited = clean_part_local_meta.is_none();
        if all_inited {
            crate::try_status!(scube_init_inner(&raw mut all, spec_shape, err));
        }
        let mut months: SiftScopeMonthTableC = FromZeros::new_zeroed();
        sift_smonth_init(&raw mut months);
        let mut rec: SiftKeyRecC = FromZeros::new_zeroed();
        let rec = &mut rec;
        if spec_time_leaf >= 0 && !part_local {
            rec.l2_days =
                palloc(size_of::<SiftScopeDayTableC>(), true).cast::<SiftScopeDayTableC>();
            sift_sday_init(rec.l2_days);
        }
        let mut status = SiftStatus::Ok;
        if l1_meas && clean_part_local_meta.is_none() {
            status = sift_rs_f2a_join_merge_l2_sources(SiftRsF2aJoinMergeL2SourcesArgs {
                spec,
                src: src_ptr,
                nsrc,
                all: &raw mut all,
                months: &raw mut months,
                days: rec.l2_days,
                excl: &mut rec.excl,
                err,
            });
        }
        let mut cur = NodeLoaded::new();
        let mut next = NodeLoaded::new();
        let (mut out_nnodes, mut members) = (0u32, 0u64);
        if status.is_ok() {
            status = sift_rs_f2a_emit_stream_key_begin(&mut *st, err);
        }
        let mut i = 0usize;
        let indep = independent_slices(spec_flags, spec_time_leaf);
        while status.is_ok() && i < ns.len() {
            status = sift_host_check_interrupts(err);
            if !status.is_ok() {
                break;
            }
            let s = &src[ns[i].origin as usize];
            let patched = !s.patched_nodes.is_null() && {
                !(*s.patched_nodes.add(ns[i].idx as usize)).block.is_null()
            };
            if next.valid {
                core::mem::swap(&mut cur, &mut next);
                next.valid = false;
            } else {
                status = load_node(&mut cur, &ns[i], s, false, ref_fn, ref_arg, err);
                if !status.is_ok() {
                    break;
                }
            }
            let mut can_coal = coalesce_nodes
                && !indep
                && i + 1 < ns.len()
                && ns[i].part_id == ns[i + 1].part_id
                && sift_join_coalescible_pair(&ns[i].nd, &ns[i + 1].nd);
            let bloom_start = !can_coal
                && coalesce_nodes
                && !indep
                && i + 1 < ns.len()
                && ns[i].part_id == ns[i + 1].part_id
                && (ns[i].nd.flags & SIFT_L1_FULL_SHAPE) == 0
                && (ns[i].nd.flags & SIFT_L1_HAS_BLOOM) != 0
                && sift_join_bloom_pair_candidate(
                    SIFT_COAL_MEM_BLOOM,
                    u32::from(ns[i].nd.nrefs),
                    ns[i].nd.bloom_len,
                    &ns[i + 1].nd,
                );
            if can_coal || bloom_start {
                status = ensure_refs(&mut cur, &ns[i], s, ref_fn, ref_arg, err);
                if !status.is_ok() {
                    break;
                }
                status = load_node(
                    &mut next,
                    &ns[i + 1],
                    &src[ns[i + 1].origin as usize],
                    true,
                    ref_fn,
                    ref_arg,
                    err,
                );
                if !status.is_ok() {
                    break;
                }
                let ord_ok = cur.refs[(cur.nrefs - 1) as usize].global_granule_idx
                    < next.refs[0].global_granule_idx;
                if ord_ok && !can_coal {
                    let mut bfit = false;
                    status = sift_rs_f2a_join_bloom_nodes_fit(SiftRsF2aJoinBloomNodesFitArgs {
                        ar: &ns[i].nd,
                        ablk: cur.blk,
                        ablk_len: cur.blk_len,
                        b: &ns[i + 1].nd,
                        bblk: next.blk,
                        bblk_len: next.blk_len,
                        ok_out: &mut bfit,
                        err,
                    });
                    if !status.is_ok() {
                        break;
                    }
                    can_coal = bfit;
                } else {
                    can_coal = ord_ok;
                }
            }
            let mut nr: SiftKeyNodeRecC = FromZeros::new_zeroed();
            let nr = &mut nr;
            if can_coal {
                let mut next_i = i;
                status = coalesce_run(CoalesceRunArgs {
                    spec_shape,
                    spec_flags,
                    ns: &ns,
                    start: i,
                    src,
                    ref_fn,
                    ref_arg,
                    cur: &mut cur,
                    next: &mut next,
                    out: nr,
                    all: &raw mut all,
                    months: &raw mut months,
                    l2_days: rec.l2_days,
                    rec,
                    end_k_out: &mut next_i,
                    err,
                });
                i = next_i;
            } else {
                nr.node = ns[i].nd;
                nr.block_len = cur.blk_len;
                if patched {
                    nr.block = cur.blk;
                } else {
                    status =
                        sift_rs_f2a_scope_l1_base(ns[i].meta, &ns[i].nd, &mut nr.block_off, err);
                    nr.from = ns[i].meta.cast::<c_void>();
                }
                if status.is_ok() && src_needs_ref_rewrite(s, &ns[i].nd, ref_fn) {
                    status = ensure_refs(&mut cur, &ns[i], s, ref_fn, ref_arg, err);
                    if status.is_ok() {
                        status = rewrite_node_refs_buf(nr, cur.blk, cur.blk_len, &cur.refs, err);
                    }
                }
                if status.is_ok() && !l1_meas {
                    status = decode_node_block(DecodeNodeBlockArgs {
                        spec_shape,
                        spec_flags,
                        meta: ns[i].meta,
                        nd: &ns[i].nd,
                        blk: cur.blk,
                        blk_len: cur.blk_len,
                        all: &raw mut all,
                        months: &raw mut months,
                        days: rec.l2_days,
                        excl: &mut rec.excl,
                        c_shape: spec_shape,
                        c_all: ptr::null_mut(),
                        c_months: ptr::null_mut(),
                        c_days: ptr::null_mut(),
                        c_excl: ptr::null_mut(),
                        err,
                    });
                }
                i += 1;
            }
            if status.is_ok() {
                status = sift_rs_f2a_emit_stream_l1_node(st, nr, err);
            }
            if !nr.block.is_null() && (!patched || nr.block != cur.blk) {
                pfree(nr.block.cast_mut());
            }
            out_nnodes += 1;
            members += u64::from(nr.node.member_count);
        }
        if status.is_ok() && !rec.excl.is_null() {
            status = sift_rs_f2a_syear_from_months(
                &mut (*rec.excl).years,
                spec_shape,
                &(*rec.excl).months,
                err,
            );
        }
        if status.is_ok() {
            let (all_r, mo_r) = ((&all), &months);
            rec.root.scope_key = key;
            rec.root.member_count = members.min(u64::from(u32::MAX)) as u32;
            rec.root.key_epoch = spec_meta_epoch;
            if let Some(meta) = clean_part_local_meta {
                rec.root.row_count = meta.row_count;
                rec.root.time_min = if meta.has_time { meta.time_min } else { 0 };
                rec.root.time_max = if meta.has_time { meta.time_max } else { 0 };
                if spec_time_leaf >= 0 {
                    rec.root.flags |= SIFT_L2_NULL_TIME_KNOWN
                        | if meta.has_null_time {
                            SIFT_L2_HAS_NULL_TIME
                        } else {
                            0
                        };
                }
            } else {
                rec.root.row_count = all_r.row_count;
                rec.root.time_min = if all_r.has_time { all_r.time_min } else { 0 };
                rec.root.time_max = if all_r.has_time { all_r.time_max } else { 0 };
                if spec_time_leaf >= 0 {
                    let covers = sift_scope_months_cover(&*mo_r, all_r.row_count);
                    rec.root.flags |=
                        SIFT_L2_NULL_TIME_KNOWN | if covers { 0 } else { SIFT_L2_HAS_NULL_TIME };
                }
            }
            if out_nnodes == 1 {
                rec.root.flags |= SIFT_L2_SINGLE_L1;
            }
            if part_local {
                rec.root.flags |= SIFT_L2_PART_LOCAL;
                if !rec.l2_days.is_null() {
                    sift_sday_free(rec.l2_days);
                    pfree(rec.l2_days);
                    rec.l2_days = ptr::null_mut();
                }
            } else {
                let top2_min = ext_top2_key_min(all_r.row_count);
                let data = palloc(1024, false).cast::<c_char>();
                let mut l2 = StringInfoDataC {
                    data,
                    len: 0,
                    maxlen: 1024,
                    cursor: 0,
                };
                let opt = sift_emit_stream_opt(st);
                status = sift_rs_f2a_l2_block_ex(
                    &mut l2,
                    &mut rec.root,
                    &raw const all,
                    &raw const months,
                    opt,
                    top2_min,
                    err,
                );
                if status.is_ok() {
                    rec.l2block = l2.data;
                    rec.l2block_len = l2.len as u32;
                    rec.root.all_cube_off = 0;
                    if mo_r.n > 0 {
                        rec.root.flags |= SIFT_L2_HAS_MONTHS;
                    }
                } else {
                    pfree(l2.data);
                }
            }
            if status.is_ok() {
                status = join_rings(src, nrings, depth, wide, rec, err);
            }
            if status.is_ok() {
                status = join_monthmap(src, &ns, mo_r.n, rec, err);
            }
            if status.is_ok() && !part_local && mo_r.n > 1 {
                rec.l2_years =
                    palloc(size_of::<SiftScopeYearTableC>(), true).cast::<SiftScopeYearTableC>();
                status =
                    sift_rs_f2a_syear_from_months(rec.l2_years, spec_shape, &raw const months, err);
            }
            if status.is_ok() {
                status = sift_rs_f2a_emit_stream_key_finish(st, rec, err);
            }
        }
        sift_key_rec_free(rec, false);
        if all_inited {
            sift_scube_free(&raw mut all);
        }
        sift_smonth_free(&raw mut months);
        if status.is_ok() {
            *emitted_out = true;
        }
        status
    }
}
