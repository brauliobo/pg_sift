use super::*;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
unsafe fn coalesce_end_run(
    sp: &SiftBuildSpecSnapC,
    l1_sec: &SiftScopeSectionC,
    ev_nodes: *const SiftScopeSectionC,
    ev_n: u32,
    final_node: *const NodeRecC,
    final_blk: *const StringInfoDataC,
    start: u32,
    cur: &mut EndNode,
    next: &mut EndNode,
    d: &mut SiftScopeL1NodeC,
    blk: &mut StringInfoDataC,
    next_j_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let raw_n = ev_n + u32::from(!final_node.is_null());
        let mut first_nd: NodeRecC = FromZeros::new_zeroed();
        crate::try_status!(crate::status_of(
            err,
            raw_node_at(ev_nodes, ev_n, final_node, start, &mut first_nd)
        ));
        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let (mut nrefs, mut j, mut mode) = (0u32, start, SIFT_COAL_MEM_RANGE);
        let mut cmembers: *mut i64 = ptr::null_mut();
        let (mut ncmembers, mut cmembers_cap) = (0u32, 0u32);
        let mut bloom: *mut c_char = ptr::null_mut();
        let (mut bloom_len, mut bloom_members, mut mcount_sum) = (0u32, 0u64, 0u64);
        let mut c_all = SiftScopeCubeAccC::default();
        let mut c_months = SiftScopeMonthTableC::default();
        let mut c_days = SiftScopeDayTableC::default();
        let mut c_excl: *mut KeyExclAccC = ptr::null_mut();
        let st = {
            ptr::write_bytes(d, 0, 1);
            let st = crate::status_of(err, scube_init_inner(&raw mut c_all, sbld_l1_shape(sp)));
            sift_smonth_init(&raw mut c_months);
            sift_sday_init(&raw mut c_days);
            (*d).flags = SIFT_L1_ALL_PURE;
            (*d).member_lo = first_nd.d.member_lo;
            (*d).member_hi = first_nd.d.member_hi;
            st
        };
        crate::try_status!(st);
        let mut status = SiftStatus::Ok;
        while status.is_ok() && j < raw_n {
            let mut node: NodeRecC = FromZeros::new_zeroed();
            status = crate::status_of(err, raw_node_at(ev_nodes, ev_n, final_node, j, &mut node));
            if !status.is_ok() {
                break;
            }
            let nd = &node.d;
            let member_end = nd.bloom_off + nd.bloom_len;
            let (mut owned, mut members) = (ptr::null_mut(), ptr::null());
            status = crate::status_of(
                err,
                sift_f2a_bytes_view(
                    ptr::from_ref(&cur.block),
                    0,
                    u64::from(member_end),
                    &mut owned,
                    &mut members,
                ),
            );
            if !status.is_ok() {
                break;
            }
            let cn = cur.nrefs as usize;
            refs[nrefs as usize..(nrefs as usize) + cn].copy_from_slice(&cur.refs[..cn]);
            nrefs += cur.nrefs;
            if (nd.flags & SIFT_L1_HAS_IMPURE) != 0 {
                (*d).flags = SIFT_L1_HAS_IMPURE;
            }
            (*d).member_lo = (*d).member_lo.min(nd.member_lo);
            (*d).member_hi = (*d).member_hi.max(nd.member_hi);
            mcount_sum += u64::from(nd.member_count);
            status = crate::status_of(
                err,
                sift_rs_f2a_join_coal_fold_members(
                    nd,
                    members,
                    member_end,
                    j == start,
                    &mut mode,
                    &mut cmembers,
                    &mut ncmembers,
                    &mut cmembers_cap,
                    &mut bloom,
                    &mut bloom_len,
                    &mut bloom_members,
                ),
            );
            if !owned.is_null() {
                pfree(owned);
            }
            if !status.is_ok() {
                break;
            }
            status = crate::status_of(
                err,
                decode_end_block(
                    sp,
                    nd,
                    &cur.block,
                    &raw mut c_all,
                    &raw mut c_months,
                    &raw mut c_days,
                    &mut c_excl,
                ),
            );
            if !status.is_ok() {
                break;
            }
            if j == start {
                shift_end_node(cur, next);
                j += 1;
                continue;
            }
            if j + 1 < raw_n {
                let nxt = match raw_node_val(ev_nodes, ev_n, final_node, j + 1, err) {
                    Ok(v) => v,
                    Err(st) => {
                        status = st;
                        break;
                    }
                };
                if can_coal_pair(&node, &nxt, nrefs) {
                    status = crate::status_of(
                        err,
                        load_end_node_at(
                            next,
                            l1_sec,
                            ev_nodes,
                            ev_n,
                            final_node,
                            final_blk,
                            j + 1,
                        ),
                    );
                    if !status.is_ok() {
                        break;
                    }
                    if refs[(nrefs - 1) as usize].global_granule_idx
                        < next.refs[0].global_granule_idx
                    {
                        shift_end_node(cur, next);
                        j += 1;
                        continue;
                    }
                }
            }
            j += 1;
            break;
        }
        if status.is_ok() {
            {
                if sp.l1_full_shape {
                    (*d).flags |= SIFT_L1_FULL_SHAPE;
                }
                (*d).member_count = mcount_sum.min(u64::from(u32::MAX)) as u32;
                strinfo_init(&mut *blk);
                let all_rows = c_all.row_count;
                let top2_min = if sp.no_opt_streams {
                    2
                } else {
                    ext_top2_key_min(all_rows)
                };
                let (ea, em, ed) = if !c_excl.is_null() {
                    (
                        if (*c_excl).all.row_count > 0 {
                            ptr::from_ref(&(*c_excl).all)
                        } else {
                            ptr::null()
                        },
                        ptr::from_ref(&(*c_excl).months),
                        ptr::from_ref(&(*c_excl).days),
                    )
                } else {
                    (ptr::null(), ptr::null(), ptr::null())
                };
                status = crate::status_of(
                    err,
                    encode_coalesced_l1(
                        blk,
                        d,
                        refs.as_ptr(),
                        nrefs,
                        mode,
                        cmembers,
                        ncmembers,
                        bloom,
                        bloom_len,
                        &raw const c_all,
                        &raw const c_months,
                        &raw const c_days,
                        (ea, em, ed),
                        Some(top2_min),
                    ),
                );
            }
        }
        {
            if !cmembers.is_null() {
                pfree(cmembers);
            }
            if !bloom.is_null() {
                pfree(bloom);
            }
            sbld_excl_free(&mut c_excl);
            sift_scube_free(&raw mut c_all);
            sift_smonth_free(&raw mut c_months);
            sift_sday_free(&raw mut c_days);
        }
        *next_j_out = j;
        status
    })
}
pub(crate) unsafe fn encode_coalesced_l1(
    blk: *mut StringInfoDataC,
    d: *mut SiftScopeL1NodeC,
    refs: *const SiftScopeGranRefC,
    nrefs: u32,
    mode: u32,
    cmembers: *mut i64,
    mut ncmembers: u32,
    bloom: *const c_char,
    bloom_len: u32,
    c_all: *const SiftScopeCubeAccC,
    c_months: *const SiftScopeMonthTableC,
    c_days: *const SiftScopeDayTableC,
    excl: (
        *const SiftScopeCubeAccC,
        *const SiftScopeMonthTableC,
        *const SiftScopeDayTableC,
    ),
    top2_min: Option<u32>,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        sift_smonth_sort(c_months);
        if mode == SIFT_COAL_MEM_EXACT && !cmembers.is_null() && ncmembers > 1 {
            ncmembers = crate::f2::cube::sort_dedup_i64(
                opt_slice_mut(cmembers, ncmembers as usize),
                ncmembers,
            );
        }
        let (ea, em, ed) = excl;
        let (m_ptr, m_n) = if mode == SIFT_COAL_MEM_EXACT {
            (cmembers.cast_const(), ncmembers)
        } else {
            (ptr::null(), 0)
        };
        let (b_ptr, b_len) = if mode == SIFT_COAL_MEM_BLOOM {
            (bloom, bloom_len)
        } else {
            (ptr::null(), 0)
        };
        match top2_min {
            Some(t2) => crate::status_of(
                err,
                sift_rs_f2a_l1_encode_full_ex(
                    blk, d, refs, nrefs, m_ptr, m_n, b_ptr, b_len, c_all, c_months, c_days, ea, em,
                    ed, t2,
                ),
            ),
            None => crate::status_of(
                err,
                crate::f2::cube::join_coal::sift_rs_f2a_l1_encode_full(
                    blk, d, refs, nrefs, m_ptr, m_n, b_ptr, b_len, c_all, c_months, c_days, ea, em,
                    ed,
                ),
            ),
        }
    })
}
unsafe fn raw_node_val(
    ev_nodes: *const SiftScopeSectionC,
    ev_n: u32,
    final_node: *const NodeRecC,
    idx: u32,
    err: *mut SiftErrBuf,
) -> Result<NodeRecC, SiftStatus> {
    unsafe {
        let mut nr = NodeRecC::default();
        let st = crate::status_of(err, raw_node_at(ev_nodes, ev_n, final_node, idx, &mut nr));
        if st.is_ok() { Ok(nr) } else { Err(st) }
    }
}
fn shift_end_node(cur: &mut EndNode, next: &mut EndNode) {
    core::mem::swap(cur, next);
    next.valid = false;
}
fn can_coal_pair(a: &NodeRecC, b: &NodeRecC, nrefs: u32) -> bool {
    a.part_id == b.part_id
        && a.part_gen == b.part_gen
        && (nrefs as usize) + usize::from(b.d.nrefs) <= SIFT_SCOPE_L1_CAP
}
pub(super) unsafe fn emit_key_nodes_coalesced_stream(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    st: *mut SiftEmitStreamState,
    l1_sec: &SiftScopeSectionC,
    ev_nodes: &SiftScopeSectionC,
    ev_n: u32,
    final_node: *const NodeRecC,
    final_blk: *const StringInfoDataC,
    pool_limit: u64,
    remap: *mut SiftScopeSortC,
    out_nnodes: &mut u32,
    out_final: &mut u32,
    out_member_total: &mut u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        sift_f2a_bld_phase_visit(2);
        let raw_n = ev_n + u32::from(!final_node.is_null());
        let tfl = sift_f2a_temp_file_limit();
        let coal_limit = if tfl == 0 {
            (PG_MAX_ALLOC_SIZE as u64 / 2) - 1
        } else {
            pool_limit
                .max(((*v.budget) as u64) / 4)
                .min(SIFT_EMIT_STREAM_POOL_CAP)
        };
        let cur_cx = sift_host_current_mcxt();
        let mut coal_pool: SiftScopePoolC = FromZeros::new_zeroed();
        let (mut have_coal, ordered) = (false, v.end_ordered);
        sift_scsort_init(
            ordered,
            cur_cx,
            *v.pool_budget_ptr,
            size_of::<CoalescedRec>() as u32,
            sift_f2a_bld_coalesced_cmp_cb(),
            false,
        );
        let mut cur = EndNode::empty();
        let mut next = EndNode::empty();
        let (mut nout, mut final_g, mut mtotal) = (0u32, 0u32, 0u64);
        let mut status = SiftStatus::Ok;
        let indep = scope_independent_slices(sp.flags, sp.time_leaf);
        let mut j = 0u32;
        while status.is_ok() && j < raw_n {
            let nj = match raw_node_val(ev_nodes, ev_n, final_node, j, err) {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            };
            let mut can_coal = false;
            if j + 1 < raw_n && !indep {
                let nj1 = match raw_node_val(ev_nodes, ev_n, final_node, j + 1, err) {
                    Ok(v) => v,
                    Err(st) => {
                        status = st;
                        break;
                    }
                };
                can_coal = can_coal_pair(&nj, &nj1, u32::from(nj.d.nrefs));
            }
            if can_coal {
                if next.valid {
                    core::mem::swap(&mut cur, &mut next);
                    next.valid = false;
                } else {
                    status = crate::status_of(
                        err,
                        load_end_node_at(
                            &mut cur, l1_sec, ev_nodes, ev_n, final_node, final_blk, j,
                        ),
                    );
                }
                if status.is_ok() {
                    status = crate::status_of(
                        err,
                        load_end_node_at(
                            &mut next,
                            l1_sec,
                            ev_nodes,
                            ev_n,
                            final_node,
                            final_blk,
                            j + 1,
                        ),
                    );
                }
                if !status.is_ok() {
                    break;
                }
                can_coal = cur.refs[(cur.nrefs - 1) as usize].global_granule_idx
                    < next.refs[0].global_granule_idx;
            } else if next.valid {
                next.valid = false;
            }
            let mut item = CoalescedRec {
                node: SiftScopeL1NodeC::default(),
                block_off: 0,
                block_len: 0,
                first_arrival: nj.first_arrival,
                src: CoalSrcKind::L1Pool,
                pad0: 0,
            };
            if can_coal {
                let (mut blk, mut next_j) = (StringInfoDataC::default(), j);
                status = crate::status_of(
                    err,
                    coalesce_end_run(
                        sp,
                        l1_sec,
                        ev_nodes,
                        ev_n,
                        final_node,
                        final_blk,
                        j,
                        &mut cur,
                        &mut next,
                        &mut item.node,
                        &mut blk,
                        &mut next_j,
                    ),
                );
                j = next_j;
                if status.is_ok() {
                    if !have_coal {
                        status = crate::status_of(
                            err,
                            sift_rs_f2a_scpool_init_blk(
                                &raw mut coal_pool,
                                cur_cx,
                                coal_limit,
                                SIFT_SCOPE_SPILL_BLK,
                                1,
                            ),
                        );
                        if status.is_ok() {
                            have_coal = true;
                        }
                    }
                    if status.is_ok() {
                        item.block_off = (*&raw const coal_pool).len;
                        item.block_len = blk.len as u32;
                        item.src = CoalSrcKind::Pool;
                        status = crate::status_of(
                            err,
                            sift_rs_f2a_scpool_append(
                                &raw mut coal_pool,
                                blk.data.cast::<c_void>().cast_const().cast(),
                                blk.len as u64,
                            ),
                        );
                    }
                }
                if !blk.data.is_null() {
                    pfree(blk.data);
                }
            } else {
                item.node = nj.d;
                item.block_off = if j == ev_n { 0 } else { nj.block_off };
                item.block_len = nj.block_len;
                item.src = if j == ev_n {
                    CoalSrcKind::Final
                } else {
                    CoalSrcKind::L1Pool
                };
                j += 1;
            }
            if status.is_ok() {
                status = crate::status_of(
                    err,
                    sift_rs_f2a_scsort_put(ordered, ptr::from_ref(&item).cast::<c_void>()),
                );
                nout += 1;
            }
        }
        let mut sorted = crate::f2::cube::empty_section();
        if status.is_ok() {
            status = crate::status_of(err, sift_rs_f2a_scsort_finish(ordered, &mut sorted));
        }
        let coal_sec = if status.is_ok() && have_coal {
            sift_scpool_section(&raw const coal_pool)
        } else {
            crate::f2::cube::empty_section()
        };
        if status.is_ok() {
            let crsz = size_of::<CoalescedRec>() as u64;
            for idx in 0..nout {
                let mut cn: CoalescedRec = FromZeros::new_zeroed();
                status = crate::status_of(
                    err,
                    sift_f2a_bytes_read(
                        ptr::from_ref(&sorted),
                        u64::from(idx) * crsz,
                        crsz,
                        ((&raw mut cn).cast::<c_void>()).cast(),
                    ),
                );
                if !status.is_ok() {
                    break;
                }
                let mut nr = SiftKeyNodeRecC::default();
                nr.node = cn.node;
                nr.block_len = cn.block_len;
                nr.block_off = cn.block_off;
                match cn.src {
                    CoalSrcKind::Pool => {
                        if !coal_sec.p.is_null() {
                            nr.block = coal_sec.p.add(cn.block_off as usize);
                        } else {
                            nr.sec = &coal_sec;
                        }
                    }
                    CoalSrcKind::Final => {
                        nr.block = (*final_blk).data.cast_const();
                    }
                    CoalSrcKind::L1Pool => {
                        if !l1_sec.p.is_null() {
                            nr.block = l1_sec.p.add(cn.block_off as usize);
                        } else {
                            nr.sec = l1_sec;
                        }
                    }
                }
                status = crate::status_of(err, sift_rs_f2a_emit_stream_l1_node(st, &nr));
                if !status.is_ok() {
                    break;
                }
                mtotal += u64::from(cn.node.member_count);
                let ar = SiftArrivalRangeC {
                    first: cn.first_arrival,
                    final_ord: final_g,
                };
                status = crate::status_of(
                    err,
                    sift_rs_f2a_scsort_put(remap, ptr::from_ref(&ar).cast::<c_void>()),
                );
                if !status.is_ok() {
                    break;
                }
                final_g += u32::from(cn.node.nrefs);
            }
        }
        sift_scsort_close(ordered);
        if have_coal {
            if status.is_ok() {
                sift_scpool_close(&raw mut coal_pool);
            } else {
                sift_scpool_close_unwind(&mut *&raw mut coal_pool);
            }
        }
        if status.is_ok() {
            *out_nnodes = nout;
            *out_final = final_g;
            *out_member_total = mtotal;
        }
        status
    })
}
pub(super) unsafe fn emit_node_direct(
    st: *mut SiftEmitStreamState,
    l1_sec: &SiftScopeSectionC,
    nd: &NodeRecC,
    inline_blk: *const c_char,
    remap: *mut SiftScopeSortC,
    final_g: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut nr = SiftKeyNodeRecC::default();
        nr.node = nd.d;
        nr.block_len = nd.block_len;
        if !inline_blk.is_null() {
            nr.block = inline_blk;
        } else if !l1_sec.p.is_null() {
            nr.block = l1_sec.p.add(nd.block_off as usize);
            nr.block_off = nd.block_off;
        } else {
            nr.sec = l1_sec;
            nr.block_off = nd.block_off;
        }
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_emit_stream_l1_node(st, &nr)
        ));
        let ar = SiftArrivalRangeC {
            first: nd.first_arrival,
            final_ord: *final_g,
        };
        let s = crate::status_of(
            err,
            sift_rs_f2a_scsort_put(remap, ptr::from_ref(&ar).cast::<c_void>()),
        );
        if s.is_ok() {
            *final_g += u32::from(nd.d.nrefs);
        }
        s
    })
}
unsafe fn settle_tables(
    c: &mut SiftScopeCubeAccC,
    m: &mut SiftScopeMonthTableC,
    d: &mut SiftScopeDayTableC,
    sh: SiftScopeShapeC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        unsafe {
            if (*c).row_count > 0 {
                sift_scube_sort(c);
            } else {
                sift_scube_free(c);
                crate::try_status!(crate::status_of(err, scube_init_inner(c, sh)));
            }
            if (*m).n > 0 {
                sift_smonth_sort(m);
            } else if !(*m).e.is_null() || !(*m).ht.is_null() {
                sift_smonth_free(m);
            }
            if (*d).n > 0 {
                sift_sday_sort(d);
            } else if !(*d).e.is_null() || !(*d).meas.is_null() || !(*d).ht.is_null() {
                sift_sday_free(d);
            }
        }
        SiftStatus::Ok
    })
}
pub(super) unsafe fn settle_key(
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let sh = sp.shape;
        let l1_sh = sbld_l1_shape(sp);
        let kr = &mut *k;
        if kr.nrefs > 0 {
            crate::try_status!(crate::status_of(
                err,
                settle_tables(&mut kr.l1_all, &mut kr.l1_months, &mut kr.l1_days, l1_sh)
            ));
            if !kr.l1_excl.is_null() {
                let e = &mut *kr.l1_excl;
                crate::try_status!(crate::status_of(
                    err,
                    settle_tables(&mut e.all, &mut e.months, &mut e.days, l1_sh)
                ));
            }
        }
        crate::try_status!(crate::status_of(
            err,
            settle_tables(&mut kr.l2_all, &mut kr.l2_months, &mut kr.l2_days, sh)
        ));
        if !kr.excl.is_null() {
            let e = &mut *kr.excl;
            return crate::status_of(
                err,
                settle_tables(&mut e.all, &mut e.months, &mut e.days, sh),
            );
        }
        SiftStatus::Ok
    })
}
pub(super) unsafe fn release_key_acc(k: *mut KeyAccC) {
    unsafe {
        sift_sbld_release_open_l1(k);
        sift_scube_free(&mut (*k).l2_all);
        sift_smonth_free(&mut (*k).l2_months);
        sift_sday_free(&mut (*k).l2_days);
        sbld_excl_free(&mut (*k).excl);
        sift_mmap_free(&mut (*k).mmap);
        if !(*k).ring.is_null() {
            pfree((*k).ring);
        }
        pfree(k);
    }
}
pub unsafe fn sift_rs_f2a_sbld_stream_room(b: *mut crate::cube::abi::RustScopeBuild) -> u64 {
    unsafe {
        let used = sift_f2a_bld_mem_used(b);
        let room = sift_rs_f2a_sbld_room(b, used);
        ((room - used.min(room)) / SIFT_EMIT_STREAM_NPOOLS).max(BLCKSZ) as u64
    }
}
pub(super) unsafe fn update_stream_room(
    b: *mut crate::cube::abi::RustScopeBuild,
    sp: &SiftBuildSpecSnapC,
    st: &mut SiftEmitStreamState,
) {
    unsafe {
        let total = sift_f2a_bld_mem_used(b) as u64;
        let room = sift_rs_f2a_sbld_room(b, total as usize) as u64;
        let st_used = sift_emit_stream_mem_used(&*st);
        let non_st = total.saturating_sub(st_used);
        let mut cap = room.saturating_sub(non_st).min(room / 2);
        if sift_f2a_temp_file_limit() != 0
            && sp.pool_limit > 0
            && sp.pool_limit < cap / (SIFT_EMIT_STREAM_NPOOLS as u64)
        {
            cap = sp.pool_limit * (SIFT_EMIT_STREAM_NPOOLS as u64);
        }
        sift_emit_stream_share_room(&mut *st, cap);
    }
}
pub(super) unsafe fn end_next_key(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    raw: *mut SiftSbldRawIterState,
    l1_sec: &SiftScopeSectionC,
    ki: u32,
    n: &mut u32,
    nodes: &mut SiftScopeSectionC,
    nnodes: &mut u32,
    k_out: &mut *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !raw.is_null() {
            return sift_rs_f2a_sbld_raw_next(b, &mut *raw, l1_sec, nodes, nnodes, k_out);
        }
        let nactive = *v.nactive;
        if ki == nactive {
            *k_out = ptr::null_mut();
            return Ok(());
        }
        let k = *(*v.keys_ptr).add(ki as usize);
        let (k_ord, first, total_nodes) = ((*k).ord, *n, *v.nnodes);
        while *n < total_nodes && (*(*v.nodes_ptr).add(*n as usize)).pm_ord == k_ord {
            *n += 1;
        }
        *nnodes = *n - first;
        *nodes = SiftScopeSectionC {
            p: if *nnodes > 0 {
                (*v.nodes_ptr).add(first as usize).cast::<c_char>()
            } else {
                ptr::null()
            },
            len: u64::from(*nnodes) * (size_of::<NodeRecC>() as u64),
            off: 0,
            read: ptr::null(),
            arg: ptr::null_mut(),
        };
        *k_out = k;
        Ok(())
    }
}
