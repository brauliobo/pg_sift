use super::*;
use sift_pg_base::zero::FromZeros;
unsafe fn append_raw_rec(
    pool: *mut SiftScopePoolC,
    ord: u32,
    rec: &StringInfoDataC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = RawHead {
            ord,
            len: rec.len as u32,
        };
        sift_rs_f2a_scpool_append(pool, ptr::from_ref(&h).cast(), size_of::<RawHead>() as u64)?;
        sift_rs_f2a_scpool_append(pool, rec.data.cast(), rec.len as u64)
    }
}
#[inline]
fn run_start(v: &SiftBuildViewC, i: u32) -> u64 {
    if i == 0 {
        0
    } else {
        unsafe { *(*v.run_end_ptr).add((i - 1) as usize) }
    }
}
unsafe fn run_write(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let old = sift_f2a_mcxt_switch(v.acc_cx);
        let mut flush_cx = ptr::null_mut();
        let st = crate::status_of(
            err,
            sift_f2a_allocset_exact_create(
                v.acc_cx,
                c"scope run write key".as_ptr(),
                &mut flush_cx,
            ),
        );
        if !st.is_ok() {
            sift_f2a_mcxt_switch(old);
            return st;
        }
        let pool = raw_pool_at(v, *v.raw_at);
        let (nactive, nnodes) = ((*v.nactive) as usize, (*v.nnodes) as usize);
        if nactive > 1 {
            let ks = core::slice::from_raw_parts_mut(*v.keys_ptr, nactive);
            sift_host::sort::sort_unstable_by_key(&mut ks[..], |kp| (**kp).ord);
        }
        if nnodes > 1 {
            let ns = core::slice::from_raw_parts_mut(*v.nodes_ptr, nnodes);
            sift_host::sort::sort_unstable_by(&mut ns[..], &mut |x, y| {
                x.pm_ord
                    .cmp(&y.pm_ord)
                    .then_with(|| x.first_arrival.cmp(&y.first_arrival))
            });
        }
        let mut n = 0usize;
        let mut status = SiftStatus::Ok;
        let track_pc = sbld_track_pcontrib(v, sp);
        for i in 0..nactive {
            let k = *(*v.keys_ptr).add(i);
            let (k_ord, first) = ((*k).ord, n);
            while n < nnodes && (*(*v.nodes_ptr).add(n)).pm_ord == k_ord {
                n += 1;
            }
            sift_f2a_mcxt_switch(flush_cx);
            let mut extra = NodeRecC::default();
            let mut has_extra = false;
            if (*k).nrefs > 0 {
                let mut blk = StringInfoDataC::default();
                *v.evictions += 1;
                status = crate::status_of(
                    err,
                    sift_rs_f2a_sbld_encode_l1_node(b, k, &raw mut extra, &mut blk),
                );
                if status.is_ok() {
                    let ex = &mut extra;
                    ex.block_off = (*v.l1pool).len;
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_scpool_append(v.l1pool, blk.data.cast(), blk.len as u64),
                    );
                }
                if status.is_ok() {
                    status = crate::status_of(err, sift_rs_f2a_sbld_fold_l1_to_l2(b, k));
                }
                if status.is_ok() {
                    sift_sbld_release_open_l1(k);
                    (*k).first_arrival = (*k).narrivals;
                    has_extra = true;
                }
            }
            if status.is_ok() && track_pc && (*k).open_part_id != 0 {
                status = crate::status_of(err, sift_rs_f2a_sbld_pcontrib_flush_key(b, k));
            }
            if status.is_ok() {
                let has_l2m = (*k).l2_months.n > 0
                    || (*k).l2_days.n > 0
                    || (!(*k).excl.is_null()
                        && ((*(*k).excl).months.n > 0 || (*(*k).excl).days.n > 0));
                if has_l2m {
                    status = crate::status_of(err, sift_rs_f2a_sbld_drop_l2_run(b, k));
                }
            }
            if status.is_ok() {
                let mut rec = StringInfoDataC::default();
                strinfo_init(&mut rec);
                let nodes_ptr = if n > first {
                    (*v.nodes_ptr).add(first)
                } else {
                    ptr::null()
                };
                status = put_key(
                    v,
                    k,
                    nodes_ptr,
                    (n - first) as u32,
                    if has_extra {
                        (&raw const extra)
                    } else {
                        ptr::null()
                    },
                    &mut rec,
                    err,
                );
                if status.is_ok() {
                    status = crate::status_of(err, append_raw_rec(pool, k_ord, &rec));
                }
            }
            sift_f2a_mcxt_reset(flush_cx);
            if !status.is_ok() {
                break;
            }
        }
        sift_f2a_mcxt_switch(v.acc_cx);
        sift_f2a_mcxt_delete(flush_cx);
        if status.is_ok() && n != nnodes {
            status = set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope build: a run has nodes of no key",
            );
        }
        if status.is_ok() {
            if *v.nruns == *v.capruns {
                *v.capruns = (*v.capruns * 2).max(8);
                let sz = size_of::<u64>() * (*v.capruns as usize);
                *v.run_end_ptr = if (*v.run_end_ptr).is_null() {
                    palloc_in(v.run_cx, sz, false).cast::<u64>()
                } else {
                    repalloc_or_alloc((*v.run_end_ptr).cast(), sz).cast::<u64>()
                };
            }
            let nr = *v.nruns as usize;
            *(*v.run_end_ptr).add(nr) = (*pool).len;
            *v.nruns += 1;
            *v.stats_core.add(ST_RUNS) += 1;
        }
        sift_f2a_mcxt_switch(old);
        status
    }
}
pub unsafe fn sift_rs_f2a_sbld_run_cut(
    b: *mut crate::cube::abi::RustScopeBuild,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (v, sp) = {
            let v = bld_view(&mut *b);
            let sp = bld_spec(&v);
            let ig = *v.in_granule;
            *v.stats_core.add(ST_SPLIT_GRANULES) += u64::from(ig);
            *v.stats_core.add(ST_BETWEEN_GRANULES) += u64::from(!ig);
            let _ = sift_rs_f2a_sbld_room(b, sift_f2a_bld_mem_used(b));
            (v, sp)
        };
        crate::try_status!(run_write(b, &v, &sp, err));
        sift_f2a_mcxt_reset_release(v.acc_cx);
        let st = crate::status_of(err, sift_rs_f2a_sbld_run_begin(b));
        if st.is_ok() {
            sift_rs_f2a_sbld_measure(b);
        }
        st
    })
}
unsafe fn cursor_head(c: &mut RawCursors, i: usize, err: *mut SiftErrBuf) -> SiftStatus {
    if c.off[i] < c.end[i] {
        unsafe {
            crate::status_of(
                err,
                crate::f2::cube::read_pod_into(ptr::from_ref(&c.sec), c.off[i], &mut c.head[i]),
            )
        }
    } else {
        c.head[i].ord = u32::MAX;
        SiftStatus::Ok
    }
}
unsafe fn cursors_open(
    v: &SiftBuildViewC,
    first: u32,
    n: u32,
    out: &mut RawCursors,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pool = raw_pool_at(v, *v.raw_at);
        let sec = sift_scpool_section(pool);
        let nu = n as usize;
        out.sec = sec;
        out.off.clear();
        out.end.clear();
        out.head.clear();
        out.heap.clear();
        out.off.resize(nu, 0);
        out.end.resize(nu, 0);
        out.head.resize(nu, RawHead::default());
        for i in 0..nu {
            out.off[i] = run_start(v, first + (i as u32));
            out.end[i] = *(*v.run_end_ptr).add((first as usize) + i);
            crate::call_host_ptr(|err| cursor_head(out, i, err))?;
            out.heap.push(out.head[i].ord, i);
        }
        Ok(())
    }
}
unsafe fn cursor_take(
    c: &mut RawCursors,
    i: usize,
    owned: &mut *mut c_char,
    ptr_out: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    let hsz = size_of::<RawHead>() as u64;
    let len = u64::from(c.head[i].len);
    let st =
        unsafe { sift_f2a_bytes_view(ptr::from_ref(&c.sec), c.off[i] + hsz, len, owned, ptr_out) };
    if st.is_ok() {
        c.off[i] += hsz + len;
    }
    st
}
unsafe fn fold_raw_for_merge(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    r: &mut RawRd,
    nodes: &mut Vec<NodeRecC>,
    folded_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut rk: RawKey = FromZeros::new_zeroed();
        crate::call_host_ptr(|err| {
            rd_bytes(r, (&raw mut rk).cast::<u8>(), size_of::<RawKey>(), err)
        })?;
        if rk.spill_file >= 0 {
            *folded_out = false;
            return Ok(());
        }
        let mut run_nodes = crate::f2::cube::empty_section();
        fold_key_body(b, v, sp, k, r, &rk, &mut run_nodes)?;
        (*k).l2_from_l1 |= rk.l2_from_l1;
        let narr = (*k).narrivals;
        for j in 0..rk.nnodes {
            let mut node: NodeRecC = FromZeros::new_zeroed();
            sbld_node_at(&run_nodes, j, &mut node)?;
            node.first_arrival += narr;
            nodes.push(node);
        }
        (*k).narrivals += rk.narrivals;
        *folded_out = true;
        Ok(())
    }
}
unsafe fn emit_merged_key(
    v: &SiftBuildViewC,
    next: *mut SiftScopePoolC,
    k: *const KeyAccC,
    nodes: &[NodeRecC],
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut rec = StringInfoDataC::default();
        strinfo_init(&mut rec);
        let nodes_ptr = if nodes.is_empty() {
            ptr::null()
        } else {
            nodes.as_ptr()
        };
        let mut status = put_key(
            v,
            k,
            nodes_ptr,
            nodes.len() as u32,
            ptr::null(),
            &mut rec,
            err,
        );
        if status.is_ok() {
            status = crate::status_of(err, append_raw_rec(next, (*k).ord, &rec));
        }
        pfree(rec.data);
        status
    })
}
unsafe fn runs_merge_level(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    fan: u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let cur_at = *v.raw_at;
        let next = raw_pool_at(v, 1 - cur_at);
        let mut merge_cx = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_allocset_exact_create(
                v.run_cx,
                c"scope run merge key".as_ptr(),
                &mut merge_cx
            )
        ));
        let st = crate::status_of(err, raw_pool_init(v, sp, next));
        if !st.is_ok() {
            sift_f2a_mcxt_delete(merge_cx);
            return st;
        }
        let (total_runs, mut nruns) = (*v.nruns, 0u32);
        let mut c = RawCursors {
            sec: crate::f2::cube::empty_section(),
            off: Vec::new(),
            end: Vec::new(),
            head: Vec::new(),
            heap: sift_f2_cube::run_merge::RunMergeHeap::with_capacity(fan as usize),
        };
        let mut status = SiftStatus::Ok;
        let mut first = 0u32;
        while status.is_ok() && first < total_runs {
            let batch = fan.min(total_runs - first);
            status = crate::status_of(err, cursors_open(v, first, batch, &mut c));
            while status.is_ok() {
                let Some((ord, i)) = c.heap.peek_min() else {
                    break;
                };
                if !c.heap.has_tie_at_root() {
                    let h = c.head[i];
                    let rlen = (size_of::<RawHead>() as u64) + u64::from(h.len);
                    status = sift_host_check_interrupts(err);
                    if status.is_ok() {
                        status = crate::status_of(
                            err,
                            sift_rs_f2a_scpool_append_section(next, &c.sec, c.off[i], rlen),
                        );
                    }
                    if status.is_ok() {
                        c.off[i] += rlen;
                        status = cursor_head(&mut c, i, err);
                    }
                    if status.is_ok() {
                        c.heap.replace_root(c.head[i].ord, i);
                    }
                } else {
                    let old_cx = sift_f2a_mcxt_switch(merge_cx);
                    let mut k: *mut KeyAccC = ptr::null_mut();
                    let mut nodes: Vec<NodeRecC> = Vec::new();
                    while status.is_ok() {
                        let Some((top_ord, j)) = c.heap.peek_min() else {
                            break;
                        };
                        if top_ord != ord {
                            break;
                        }
                        while status.is_ok() && c.head[j].ord == ord {
                            let h = c.head[j];
                            let off = c.off[j];
                            let (mut owned, mut p) = (ptr::null_mut(), ptr::null());
                            status =
                                crate::status_of(err, cursor_take(&mut c, j, &mut owned, &mut p));
                            if status.is_ok() {
                                status = sift_host_check_interrupts(err);
                            }
                            if status.is_ok() && k.is_null() {
                                status =
                                    crate::status_of(err, sift_rs_f2a_sbld_key_new(b, ord, &mut k));
                            }
                            if status.is_ok() {
                                let mut r = RawRd {
                                    p: p.cast::<u8>(),
                                    end: p.cast::<u8>().add(h.len as usize),
                                };
                                let mut folded = false;
                                status = crate::status_of(
                                    err,
                                    fold_raw_for_merge(
                                        b,
                                        v,
                                        sp,
                                        k,
                                        &mut r,
                                        &mut nodes,
                                        &mut folded,
                                    ),
                                );
                                if status.is_ok() && !folded {
                                    if (*k).narrivals > 0 || !nodes.is_empty() {
                                        status = crate::status_of(
                                            err,
                                            emit_merged_key(v, next, k, &nodes),
                                        );
                                        sift_f2a_mcxt_reset(merge_cx);
                                        k = ptr::null_mut();
                                        nodes.clear();
                                    }
                                    if status.is_ok() {
                                        let rlen = (size_of::<RawHead>() as u64) + u64::from(h.len);
                                        status = crate::status_of(
                                            err,
                                            sift_rs_f2a_scpool_append_section(
                                                next, &c.sec, off, rlen,
                                            ),
                                        );
                                    }
                                }
                            }
                            if !owned.is_null() {
                                pfree(owned);
                            }
                            if status.is_ok() {
                                status = cursor_head(&mut c, j, err);
                            }
                        }
                        if status.is_ok() {
                            c.heap.replace_root(c.head[j].ord, j);
                        }
                    }
                    if status.is_ok() && !k.is_null() && ((*k).narrivals > 0 || !nodes.is_empty()) {
                        status = crate::status_of(err, emit_merged_key(v, next, k, &nodes));
                    }
                    sift_f2a_mcxt_switch(old_cx);
                    sift_f2a_mcxt_reset(merge_cx);
                }
            }
            if status.is_ok() {
                if !sp.partial {
                    sift_f2a_progress_build_count((first + fan).min(total_runs), total_runs);
                }
                *(*v.run_end_ptr).add(nruns as usize) = (*next).len;
                nruns += 1;
            }
            first += fan;
        }
        sift_f2a_mcxt_delete(merge_cx);
        if status.is_ok() {
            sift_scpool_close(raw_pool_at(v, cur_at));
            *v.raw_at = 1 - cur_at;
            *v.nruns = nruns;
            status = crate::status_of(err, sift_rs_f2a_scpool_seal(next));
        }
        status
    })
}
pub unsafe fn sift_rs_f2a_sbld_runs_end(
    b: *mut crate::cube::abi::RustScopeBuild,
    out: *mut StringInfoDataC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp) = {
            let v = bld_view(&mut *b);
            let sp = bld_spec(&v);
            (v, sp)
        };
        let fan = merge_fan_in(&v, &sp);
        if *v.nactive > 0 {
            crate::call_host_ptr(|err| run_write(b, &v, &sp, err))?;
        }
        sift_f2a_mcxt_reset_release(v.acc_cx);
        sift_rs_f2a_sbld_run_begin(b)?;
        let cur_pool = raw_pool_at(&v, *v.raw_at);
        sift_rs_f2a_scpool_seal(cur_pool)?;
        let skip_merge = *v.nruns <= 128 && (*cur_pool).spill.disk_len <= (*v.budget as u64);
        if !sp.partial && !skip_merge && *v.nruns > fan {
            sift_f2a_bld_progress_phase(c"spill_merge".as_ptr(), u64::from(*v.nruns));
        }
        if !skip_merge {
            loop {
                if *v.nruns <= fan {
                    break;
                }
                runs_merge_level(b, &v, &sp, fan)?;
            }
        }
        let p = raw_pool_at(&v, *v.raw_at);
        let cap_slots = sift_scpool_read_slots((*v.env_cap / 4) as u64, (*p).spill.blk).max(2);
        (*p).spill.nslots = cap_slots.min((*v.nruns).min(fan).max(1));
        sift_rs_f2a_sbld_emit(b, out, sp.output)
    }
}
pub unsafe fn sift_rs_f2a_sbld_raw_open(
    b: *const crate::cube::abi::RustScopeBuild,
    out: &mut *mut SiftSbldRawIterState,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let v = bld_view(&mut *b.cast_mut());
        let nruns = *v.nruns;
        let mut state = Box::new(SiftSbldRawIterState {
            c: RawCursors {
                sec: crate::f2::cube::empty_section(),
                off: Vec::new(),
                end: Vec::new(),
                head: Vec::new(),
                heap: sift_f2_cube::run_merge::RunMergeHeap::with_capacity(nruns as usize),
            },
        });
        cursors_open(&v, 0, nruns, &mut state.c)?;
        *out = Box::into_raw(state);
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_raw_next(
    b: *mut crate::cube::abi::RustScopeBuild,
    it: &mut SiftSbldRawIterState,
    l1_sec: *const SiftScopeSectionC,
    nodes: *mut SiftScopeSectionC,
    nnodes: &mut u32,
    out: &mut *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (v, sp, itr) = {
            let v = bld_view(&mut *b);
            let sp = bld_spec(&v);
            *nnodes = 0;
            *out = ptr::null_mut();
            (v, sp, &mut *it)
        };
        let Some((ord, _first_i)) = itr.c.heap.peek_min() else {
            return SiftStatus::Ok;
        };
        let pool = v.end_nodes;
        let cur_cx = crate::host::sift_host_current_mcxt();
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scpool_init_entries(pool, cur_cx)
        ));
        if sift_f2a_temp_file_limit() == 0 {
            (*pool).limit = *v.budget as u64;
        }
        sift_scpool_attach_budget(pool, *v.pool_budget_ptr);
        let mut k = ptr::null_mut();
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_sbld_key_new(b, ord, &mut k)
        ));
        while let Some((top_ord, i)) = itr.c.heap.peek_min() {
            if top_ord != ord {
                break;
            }
            while itr.c.head[i].ord == ord {
                let len = itr.c.head[i].len;
                let (mut owned, mut p) = (ptr::null_mut(), ptr::null());
                crate::try_status!(crate::status_of(
                    err,
                    cursor_take(&mut itr.c, i, &mut owned, &mut p)
                ));
                let mut r = RawRd {
                    p: p.cast::<u8>(),
                    end: p.cast::<u8>().add(len as usize),
                };
                let st = fold_key(b, &v, &sp, k, &mut r, l1_sec, pool, err);
                let st2 = if st.is_ok() {
                    crate::status_of(err, sift_rs_f2a_sbld_time_cut(b, k, false))
                } else {
                    st
                };
                if !owned.is_null() {
                    pfree(owned);
                }
                crate::try_status!(st2);
                crate::try_status!(cursor_head(&mut itr.c, i, err));
            }
            itr.c.heap.replace_root(itr.c.head[i].ord, i);
        }
        *nodes = sift_scpool_section(pool);
        *nnodes = ((*pool).len / (size_of::<NodeRecC>() as u64)) as u32;
        *out = k;
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_sbld_raw_close(it: *mut SiftSbldRawIterState) {
    if !it.is_null() {
        unsafe { drop(Box::from_raw(it)) };
    }
}
