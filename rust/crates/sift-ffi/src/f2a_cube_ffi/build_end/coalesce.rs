use super::*;

#[allow(clippy::too_many_arguments)]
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
    d: *mut SiftScopeL1NodeC,
    blk: *mut StringInfoDataC,
    next_j_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let raw_n = ev_n + u32::from(!final_node.is_null());
    let mut first_nd = MaybeUninit::<NodeRecC>::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        raw_node_at(
            ev_nodes,
            ev_n,
            final_node,
            start,
            first_nd.assume_init_mut(),
            err,
        )
    });
    // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
    let first_nd = unsafe { first_nd.assume_init() };

    let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
    let mut nrefs = 0u32;
    let mut j = start;
    let mut mode = SIFT_COAL_MEM_RANGE;
    let mut cmembers: *mut i64 = ptr::null_mut();
    let mut ncmembers = 0u32;
    let mut cmembers_cap = 0u32;
    let mut bloom: *mut c_char = ptr::null_mut();
    let mut bloom_len = 0u32;
    let mut bloom_members = 0u64;
    let mut mcount_sum = 0u64;

    let mut c_all = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut c_months = MaybeUninit::<SiftScopeMonthTableC>::zeroed();
    let mut c_days = MaybeUninit::<SiftScopeDayTableC>::zeroed();
    let mut c_excl: *mut KeyExclAccC = ptr::null_mut();

    // SAFETY: initializes destination descriptor and accumulators.
    let st = unsafe {
        ptr::write_bytes(d, 0, 1);
        let st = scube_init_inner(c_all.as_mut_ptr(), sbld_l1_shape(sp), err);
        sift_smonth_init(c_months.as_mut_ptr());
        sift_sday_init(c_days.as_mut_ptr());
        (*d).flags = SIFT_L1_ALL_PURE;
        (*d).member_lo = first_nd.d.member_lo;
        (*d).member_hi = first_nd.d.member_hi;
        st
    };
    crate::try_status!(st);

    let mut status = SiftStatus::Ok;
    while status.is_ok() && j < raw_n {
        let mut node = MaybeUninit::<NodeRecC>::zeroed();
        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
        status = unsafe { raw_node_at(ev_nodes, ev_n, final_node, j, node.assume_init_mut(), err) };
        if !status.is_ok() {
            break;
        }
        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
        let node = unsafe { node.assume_init() };
        let nd = &node.d;
        let member_end = nd.bloom_off + nd.bloom_len;
        let mut owned: *mut c_char = ptr::null_mut();
        let mut members: *const c_char = ptr::null();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe {
            sift_f2a_bytes_view(
                ptr::from_ref(&cur.block).cast::<c_void>(),
                0,
                u64::from(member_end),
                &mut owned,
                &mut members,
                err,
            )
        };
        if !status.is_ok() {
            break;
        }
        let cn = cur.nrefs as usize;
        refs[nrefs as usize..(nrefs as usize) + cn].copy_from_slice(&cur.refs[..cn]);
        nrefs += cur.nrefs;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            if (nd.flags & SIFT_L1_HAS_IMPURE) != 0 {
                (*d).flags = SIFT_L1_HAS_IMPURE;
            }
            (*d).member_lo = (*d).member_lo.min(nd.member_lo);
            (*d).member_hi = (*d).member_hi.max(nd.member_hi);
        }
        mcount_sum += u64::from(nd.member_count);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe {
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
                err,
            )
        };
        if !owned.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { pfree(owned.cast::<c_void>()) };
        }
        if !status.is_ok() {
            break;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe {
            decode_end_block(
                sp,
                nd,
                &cur.block,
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
        if j == start {
            shift_end_node(cur, next);
            j += 1;
            continue;
        }
        if j + 1 < raw_n {
            // SAFETY: reads next raw node.
            let nxt = match unsafe { raw_node_val(ev_nodes, ev_n, final_node, j + 1, err) } {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            };
            if can_coal_pair(&node, &nxt, nrefs) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    load_end_node_at(
                        next,
                        l1_sec,
                        ev_nodes,
                        ev_n,
                        final_node,
                        final_blk,
                        j + 1,
                        err,
                    )
                };
                if !status.is_ok() {
                    break;
                }
                if refs[(nrefs - 1) as usize].global_granule_idx < next.refs[0].global_granule_idx {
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
        // SAFETY: encodes coalesced L1 node.
        unsafe {
            if sp.l1_full_shape {
                (*d).flags |= SIFT_L1_FULL_SHAPE;
            }
            (*d).member_count = mcount_sum.min(u64::from(u32::MAX)) as u32;
            strinfo_init(&mut *blk);
            let all_rows = (*c_all.as_ptr()).row_count;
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
            status = encode_coalesced_l1(
                blk,
                d,
                refs.as_ptr(),
                nrefs,
                mode,
                cmembers,
                ncmembers,
                bloom,
                bloom_len,
                c_all.as_ptr(),
                c_months.as_ptr(),
                c_days.as_ptr(),
                (ea, em, ed),
                Some(top2_min),
                err,
            );
        }
    }

    // SAFETY: frees temporary buffers and accumulators.
    unsafe {
        if !cmembers.is_null() {
            pfree(cmembers.cast::<c_void>());
        }
        if !bloom.is_null() {
            pfree(bloom.cast::<c_void>());
        }
        sbld_excl_free(&mut c_excl);
        sift_scube_free(c_all.as_mut_ptr());
        sift_smonth_free(c_months.as_mut_ptr());
        sift_sday_free(c_days.as_mut_ptr());
    }
    *next_j_out = j;
    status
}

#[allow(clippy::too_many_arguments)]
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: sorts `c_months`.
    unsafe { sift_smonth_sort(c_months) };
    if mode == SIFT_COAL_MEM_EXACT && !cmembers.is_null() && ncmembers > 1 {
        // SAFETY: sorts and deduplicates `cmembers` in place.
        ncmembers = unsafe { crate::f2a_cube_ffi::sort_dedup_i64(cmembers, ncmembers) };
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
        Some(t2) => {
            // SAFETY: encodes coalesced L1 node with explicit `top2_min`.
            unsafe {
                sift_rs_f2a_l1_encode_full_ex(
                    blk, d, refs, nrefs, m_ptr, m_n, b_ptr, b_len, c_all, c_months, c_days, ea, em,
                    ed, t2, err,
                )
            }
        }
        None => {
            // SAFETY: encodes coalesced L1 node with default `top2_min`.
            unsafe {
                crate::f2a_cube_ffi::join_coal::sift_rs_f2a_l1_encode_full(
                    blk, d, refs, nrefs, m_ptr, m_n, b_ptr, b_len, c_all, c_months, c_days, ea, em,
                    ed, err,
                )
            }
        }
    }
}

unsafe fn raw_node_val(
    ev_nodes: *const SiftScopeSectionC,
    ev_n: u32,
    final_node: *const NodeRecC,
    idx: u32,
    err: *mut SiftErrBuf,
) -> Result<NodeRecC, SiftStatus> {
    let mut nr = MaybeUninit::<NodeRecC>::zeroed();
    // SAFETY: `raw_node_at` initializes `nr`.
    let st = unsafe { raw_node_at(ev_nodes, ev_n, final_node, idx, nr.assume_init_mut(), err) };
    if st.is_ok() {
        // SAFETY: initialized on success.
        Ok(unsafe { nr.assume_init() })
    } else {
        Err(st)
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

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn emit_key_nodes_coalesced_stream(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    st: *mut SiftEmitStreamState,
    l1_sec: &SiftScopeSectionC,
    ev_nodes: *const SiftScopeSectionC,
    ev_n: u32,
    final_node: *const NodeRecC,
    final_blk: *const StringInfoDataC,
    pool_limit: u64,
    remap: *mut SiftScopeSortC,
    out_nnodes: &mut u32,
    out_final: &mut u32,
    out_member_total: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and allocates `coal_pool`.
    unsafe { sift_f2a_bld_phase_visit(2) };
    let raw_n = ev_n + u32::from(!final_node.is_null());
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let tfl = unsafe { sift_f2a_temp_file_limit() };
    let coal_limit = if tfl == 0 {
        (PG_MAX_ALLOC_SIZE as u64 / 2) - 1
    } else {
        pool_limit
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            .max((unsafe { *v.budget } as u64) / 4)
            .min(SIFT_EMIT_STREAM_POOL_CAP)
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cur_cx = unsafe { sift_host_current_mcxt() };
    let mut coal_pool = MaybeUninit::<SiftScopePoolC>::zeroed();
    let mut have_coal = false;
    let ordered = v.end_ordered;
    // SAFETY: initializes `ordered` sort.
    unsafe {
        sift_scsort_init(
            ordered,
            cur_cx,
            *v.pool_budget_ptr,
            size_of::<CoalescedRec>() as u32,
            sift_f2a_bld_coalesced_cmp_cb(),
            false,
        );
    }

    let mut cur = EndNode::empty();
    let mut next = EndNode::empty();
    let mut nout = 0u32;
    let mut final_g = 0u32;
    let mut mtotal = 0u64;
    let mut status = SiftStatus::Ok;
    let indep = scope_independent_slices(sp.flags, sp.time_leaf);

    let mut j = 0u32;
    while status.is_ok() && j < raw_n {
        // SAFETY: reads raw node `j`.
        let nj = match unsafe { raw_node_val(ev_nodes, ev_n, final_node, j, err) } {
            Ok(v) => v,
            Err(st) => {
                status = st;
                break;
            }
        };
        let mut can_coal = false;
        if j + 1 < raw_n && !indep {
            // SAFETY: reads next raw node.
            let nj1 = match unsafe { raw_node_val(ev_nodes, ev_n, final_node, j + 1, err) } {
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
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    load_end_node_at(
                        &mut cur, l1_sec, ev_nodes, ev_n, final_node, final_blk, j, err,
                    )
                };
            }
            if status.is_ok() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    load_end_node_at(
                        &mut next,
                        l1_sec,
                        ev_nodes,
                        ev_n,
                        final_node,
                        final_blk,
                        j + 1,
                        err,
                    )
                };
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
            let mut blk = StringInfoDataC::default();
            let mut next_j = j;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe {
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
                    err,
                )
            };
            j = next_j;
            if status.is_ok() {
                if !have_coal {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        sift_rs_f2a_scpool_init_blk(
                            coal_pool.as_mut_ptr(),
                            cur_cx,
                            coal_limit,
                            SIFT_SCOPE_SPILL_BLK,
                            1,
                            err,
                        )
                    };
                    if status.is_ok() {
                        have_coal = true;
                    }
                }
                if status.is_ok() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    item.block_off = unsafe { (*coal_pool.as_ptr()).len };
                    item.block_len = blk.len as u32;
                    item.src = CoalSrcKind::Pool;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        sift_rs_f2a_scpool_append(
                            coal_pool.as_mut_ptr(),
                            blk.data.cast::<c_void>(),
                            blk.len as u64,
                            err,
                        )
                    };
                }
            }
            if !blk.data.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { pfree(blk.data.cast::<c_void>()) };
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
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe {
                sift_rs_f2a_scsort_put(ordered, ptr::from_ref(&item).cast::<c_void>(), err)
            };
            nout += 1;
        }
    }

    let mut sorted = crate::f2a_cube_ffi::empty_section();
    if status.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        status = unsafe { sift_rs_f2a_scsort_finish(ordered, &mut sorted, err) };
    }
    let coal_sec = if status.is_ok() && have_coal {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_scpool_section(coal_pool.as_ptr()) }
    } else {
        crate::f2a_cube_ffi::empty_section()
    };
    if status.is_ok() {
        let crsz = size_of::<CoalescedRec>() as u64;
        for idx in 0..nout {
            let mut cn = MaybeUninit::<CoalescedRec>::zeroed();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe {
                sift_f2a_bytes_read(
                    ptr::from_ref(&sorted).cast::<c_void>(),
                    u64::from(idx) * crsz,
                    crsz,
                    cn.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
            // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
            let cn = unsafe { cn.assume_init() };
            // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
            let mut nr = unsafe { MaybeUninit::<SiftKeyNodeRecC>::zeroed().assume_init() };
            nr.node = cn.node;
            nr.block_len = cn.block_len;
            nr.block_off = cn.block_off;
            match cn.src {
                CoalSrcKind::Pool => {
                    if !coal_sec.p.is_null() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        nr.block = unsafe { coal_sec.p.add(cn.block_off as usize) };
                    } else {
                        nr.sec = &coal_sec;
                    }
                }
                CoalSrcKind::Final => {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    nr.block = unsafe { (*final_blk).data.cast_const() };
                }
                CoalSrcKind::L1Pool => {
                    if !l1_sec.p.is_null() {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        nr.block = unsafe { l1_sec.p.add(cn.block_off as usize) };
                    } else {
                        nr.sec = l1_sec;
                    }
                }
            }
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            status = unsafe { sift_rs_f2a_emit_stream_l1_node(st, &nr, err) };
            if !status.is_ok() {
                break;
            }
            mtotal += u64::from(cn.node.member_count);
            let ar = SiftArrivalRangeC {
                first: cn.first_arrival,
                final_ord: final_g,
            };
            status =
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_rs_f2a_scsort_put(remap, ptr::from_ref(&ar).cast::<c_void>(), err) };
            if !status.is_ok() {
                break;
            }
            final_g += u32::from(cn.node.nrefs);
        }
    }

    // SAFETY: closes `ordered` and `coal_pool`.
    unsafe {
        sift_scsort_close(ordered);
        if have_coal {
            if status.is_ok() {
                sift_scpool_close(coal_pool.as_mut_ptr());
            } else {
                sift_scpool_close_unwind(coal_pool.as_mut_ptr());
            }
        }
    }
    if status.is_ok() {
        *out_nnodes = nout;
        *out_final = final_g;
        *out_member_total = mtotal;
    }
    status
}

pub(super) unsafe fn emit_node_direct(
    st: *mut SiftEmitStreamState,
    l1_sec: &SiftScopeSectionC,
    nd: &NodeRecC,
    inline_blk: *const c_char,
    remap: *mut SiftScopeSortC,
    final_g: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
    let mut nr = unsafe { MaybeUninit::<SiftKeyNodeRecC>::zeroed().assume_init() };
    nr.node = nd.d;
    nr.block_len = nd.block_len;
    if !inline_blk.is_null() {
        nr.block = inline_blk;
    } else if !l1_sec.p.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        nr.block = unsafe { l1_sec.p.add(nd.block_off as usize) };
        nr.block_off = nd.block_off;
    } else {
        nr.sec = l1_sec;
        nr.block_off = nd.block_off;
    }
    // SAFETY: emits L1 node and records arrival remap.
    crate::try_status!(unsafe { sift_rs_f2a_emit_stream_l1_node(st, &nr, err) });
    let ar = SiftArrivalRangeC {
        first: nd.first_arrival,
        final_ord: *final_g,
    };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let s = unsafe { sift_rs_f2a_scsort_put(remap, ptr::from_ref(&ar).cast::<c_void>(), err) };
    if s.is_ok() {
        *final_g += u32::from(nd.d.nrefs);
    }
    s
}

unsafe fn settle_tables(
    c: *mut SiftScopeCubeAccC,
    m: *mut SiftScopeMonthTableC,
    d: *mut SiftScopeDayTableC,
    sh: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: sorts or clears cube/month/day tables.
    unsafe {
        if (*c).row_count > 0 {
            sift_scube_sort(c);
        } else {
            sift_scube_free(c);
            crate::try_status!(scube_init_inner(c, sh, err));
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
}

pub(super) unsafe fn settle_key(
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sh = sp.shape;
    let l1_sh = sbld_l1_shape(sp);
    // SAFETY: `k` is valid.
    let kr = unsafe { &mut *k };
    if kr.nrefs > 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            settle_tables(
                &mut kr.l1_all,
                &mut kr.l1_months,
                &mut kr.l1_days,
                l1_sh,
                err,
            )
        });
        if !kr.l1_excl.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let e = unsafe { &mut *kr.l1_excl };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe {
                settle_tables(&mut e.all, &mut e.months, &mut e.days, l1_sh, err)
            });
        }
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        settle_tables(&mut kr.l2_all, &mut kr.l2_months, &mut kr.l2_days, sh, err)
    });
    if !kr.excl.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let e = unsafe { &mut *kr.excl };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        return unsafe { settle_tables(&mut e.all, &mut e.months, &mut e.days, sh, err) };
    }
    SiftStatus::Ok
}

pub(super) unsafe fn release_key_acc(k: *mut KeyAccC) {
    // SAFETY: frees all allocations owned by `k`.
    unsafe {
        sift_sbld_release_open_l1(k);
        sift_scube_free(&mut (*k).l2_all);
        sift_smonth_free(&mut (*k).l2_months);
        sift_sday_free(&mut (*k).l2_days);
        sbld_excl_free(&mut (*k).excl);
        sift_mmap_free(&mut (*k).mmap);
        if !(*k).ring.is_null() {
            pfree((*k).ring.cast::<c_void>());
        }
        pfree(k.cast::<c_void>());
    }
}

/// FFI entrypoint for `sift_sbld_stream_room`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_stream_room(b: *mut c_void) -> u64 {
    // SAFETY: computes per-pool stream budget.
    let used = unsafe { sift_f2a_bld_mem_used(b) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let room = unsafe { sift_rs_f2a_sbld_room(b, used) };
    ((room - used.min(room)) / SIFT_EMIT_STREAM_NPOOLS).max(BLCKSZ) as u64
}

pub(super) unsafe fn update_stream_room(
    b: *mut c_void,
    sp: &SiftBuildSpecSnapC,
    st: *mut SiftEmitStreamState,
) {
    // SAFETY: computes available stream pool cap and shares across stream pools.
    unsafe {
        let total = sift_f2a_bld_mem_used(b) as u64;
        let room = sift_rs_f2a_sbld_room(b, total as usize) as u64;
        let st_used = sift_emit_stream_mem_used(st);
        let non_st = total.saturating_sub(st_used);
        let mut cap = room.saturating_sub(non_st).min(room / 2);
        if sift_f2a_temp_file_limit() != 0
            && sp.pool_limit > 0
            && sp.pool_limit < cap / (SIFT_EMIT_STREAM_NPOOLS as u64)
        {
            cap = sp.pool_limit * (SIFT_EMIT_STREAM_NPOOLS as u64);
        }
        sift_emit_stream_share_room(st, cap);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn end_next_key(
    b: *mut c_void,
    v: &SiftBuildViewC,
    raw: *mut SiftSbldRawIterState,
    l1_sec: *const SiftScopeSectionC,
    ki: u32,
    n: &mut u32,
    nodes: &mut SiftScopeSectionC,
    nnodes: &mut u32,
    k_out: &mut *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !raw.is_null() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        return unsafe { sift_rs_f2a_sbld_raw_next(b, raw, l1_sec, nodes, nnodes, k_out, err) };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nactive = unsafe { *v.nactive };
    if ki == nactive {
        *k_out = ptr::null_mut();
        return SiftStatus::Ok;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let k = unsafe { *(*v.keys_ptr).add(ki as usize) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let k_ord = unsafe { (*k).ord };
    let first = *n;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let total_nodes = unsafe { *v.nnodes };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    while *n < total_nodes && unsafe { (*(*v.nodes_ptr).add(*n as usize)).pm_ord } == k_ord {
        *n += 1;
    }
    *nnodes = *n - first;
    *nodes = SiftScopeSectionC {
        p: if *nnodes > 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { (*v.nodes_ptr).add(first as usize).cast::<c_char>() }
        } else {
            ptr::null()
        },
        len: u64::from(*nnodes) * (size_of::<NodeRecC>() as u64),
        off: 0,
        read: ptr::null(),
        arg: ptr::null_mut(),
    };
    *k_out = k;
    SiftStatus::Ok
}
