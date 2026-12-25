use super::*;

unsafe fn append_raw_rec(
    pool: *mut SiftScopePoolC,
    ord: u32,
    rec: &StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let h = RawHead {
        ord,
        len: rec.len as u32,
    };
    // SAFETY: appends `RawHead` and record bytes to `pool`.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_append(
            pool,
            ptr::from_ref(&h).cast::<c_void>(),
            size_of::<RawHead>() as u64,
            err,
        )
    });
    // SAFETY: appends serialized record bytes.
    unsafe { sift_rs_f2a_scpool_append(pool, rec.data.cast::<c_void>(), rec.len as u64, err) }
}

#[inline]
unsafe fn run_start(v: &SiftBuildViewC, i: u32) -> u64 {
    if i == 0 {
        0
    } else {
        // SAFETY: `i - 1 < nruns`.
        unsafe { *(*v.run_end_ptr).add((i - 1) as usize) }
    }
}

unsafe fn run_write(
    b: *mut c_void,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: switches into `acc_cx` and creates `flush_cx`.
    let old = unsafe { sift_f2a_mcxt_switch(v.acc_cx) };
    let mut flush_cx = ptr::null_mut();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let st = unsafe {
        sift_f2a_allocset_exact_create(
            v.acc_cx,
            c"scope run write key".as_ptr(),
            &mut flush_cx,
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_mcxt_switch(old) };
        return st;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pool = unsafe { raw_pool_at(v, *v.raw_at) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nactive = unsafe { *v.nactive } as usize;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nnodes = unsafe { *v.nnodes } as usize;
    if nactive > 1 {
        // SAFETY: sorts active keys by ordinal.
        let ks = unsafe { core::slice::from_raw_parts_mut(*v.keys_ptr, nactive) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        ks.sort_unstable_by_key(|kp| unsafe { (**kp).ord });
    }
    if nnodes > 1 {
        // SAFETY: sorts flushed nodes by `(pm_ord, first_arrival)`.
        let ns = unsafe { core::slice::from_raw_parts_mut(*v.nodes_ptr, nnodes) };
        ns.sort_unstable_by(|x, y| {
            x.pm_ord
                .cmp(&y.pm_ord)
                .then_with(|| x.first_arrival.cmp(&y.first_arrival))
        });
    }

    let mut n = 0usize;
    let mut status = SiftStatus::Ok;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let track_pc = unsafe { sbld_track_pcontrib(v, sp) };
    for i in 0..nactive {
        // SAFETY: `i < nactive`.
        let k = unsafe { *(*v.keys_ptr).add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let k_ord = unsafe { (*k).ord };
        let first = n;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        while n < nnodes && unsafe { (*(*v.nodes_ptr).add(n)).pm_ord } == k_ord {
            n += 1;
        }
        // SAFETY: switches into `flush_cx`.
        unsafe { sift_f2a_mcxt_switch(flush_cx) };
        let mut extra = MaybeUninit::<NodeRecC>::zeroed();
        let mut has_extra = false;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if unsafe { (*k).nrefs > 0 } {
            let mut blk = StringInfoDataC::default();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *v.evictions += 1 };
            status =
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_rs_f2a_sbld_encode_l1_node(b, k, extra.as_mut_ptr(), &mut blk, err) };
            if status.is_ok() {
                // SAFETY: initialized by `encode_l1_node`.
                let ex = unsafe { extra.assume_init_mut() };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                ex.block_off = unsafe { (*v.l1pool).len };
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                status = unsafe {
                    sift_rs_f2a_scpool_append(
                        v.l1pool,
                        blk.data.cast::<c_void>(),
                        blk.len as u64,
                        err,
                    )
                };
            }
            if status.is_ok() {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                status = unsafe { sift_rs_f2a_sbld_fold_l1_to_l2(b, k, err) };
            }
            if status.is_ok() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_sbld_release_open_l1(k);
                    (*k).first_arrival = (*k).narrivals;
                }
                has_extra = true;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if status.is_ok() && track_pc && unsafe { (*k).open_part_id != 0 } {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            status = unsafe { sift_rs_f2a_sbld_pcontrib_flush_key(b, k, err) };
        }
        if status.is_ok() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let has_l2m = unsafe {
                (*k).l2_months.n > 0
                    || (*k).l2_days.n > 0
                    || (!(*k).excl.is_null()
                        && ((*(*k).excl).months.n > 0 || (*(*k).excl).days.n > 0))
            };
            if has_l2m {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                status = unsafe { sift_rs_f2a_sbld_drop_l2_run(b, k, err) };
            }
        }
        if status.is_ok() {
            let mut rec = StringInfoDataC::default();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { strinfo_init(&mut rec) };
            let nodes_ptr = if n > first {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { (*v.nodes_ptr).add(first) }
            } else {
                ptr::null()
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            status = unsafe {
                put_key(
                    v,
                    k,
                    nodes_ptr,
                    (n - first) as u32,
                    if has_extra {
                        extra.as_ptr()
                    } else {
                        ptr::null()
                    },
                    &mut rec,
                    err,
                )
            };
            if status.is_ok() {
                // SAFETY: appends `RawHead` and `rec` payload to `pool`.
                status = unsafe { append_raw_rec(pool, k_ord, &rec, err) };
            }
        }
        // SAFETY: resets `flush_cx`.
        unsafe { sift_f2a_mcxt_reset(flush_cx) };
        if !status.is_ok() {
            break;
        }
    }

    // SAFETY: deletes `flush_cx`.
    unsafe {
        sift_f2a_mcxt_switch(v.acc_cx);
        sift_f2a_mcxt_delete(flush_cx);
    }
    if status.is_ok() && n != nnodes {
        status = set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope build: a run has nodes of no key",
        );
    }
    if status.is_ok() {
        // SAFETY: records `run_end` and bumps `stats.runs`.
        unsafe {
            if *v.nruns == *v.capruns {
                *v.capruns = (*v.capruns * 2).max(8);
                let sz = size_of::<u64>() * (*v.capruns as usize);
                *v.run_end_ptr = if (*v.run_end_ptr).is_null() {
                    palloc_in(v.run_cx, sz, false).cast::<u64>()
                } else {
                    repalloc_or_alloc((*v.run_end_ptr).cast::<c_void>(), sz).cast::<u64>()
                };
            }
            let nr = *v.nruns as usize;
            *(*v.run_end_ptr).add(nr) = (*pool).len;
            *v.nruns += 1;
            *v.stats_core.add(ST_RUNS) += 1;
        }
    }
    // SAFETY: restores memory context.
    unsafe { sift_f2a_mcxt_switch(old) };
    status
}

/// FFI entrypoint for `sift_sbld_run_cut`.
///
/// # Safety
/// `b` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_run_cut(
    b: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: updates cut stats and writes run.
    let (v, sp) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        let ig = *v.in_granule;
        *v.stats_core.add(ST_SPLIT_GRANULES) += u64::from(ig);
        *v.stats_core.add(ST_BETWEEN_GRANULES) += u64::from(!ig);
        let _ = sift_rs_f2a_sbld_room(b, sift_f2a_bld_mem_used(b));
        (v, sp)
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { run_write(b, &v, &sp, err) });
    // SAFETY: resets `acc_cx`, starts next run, and re-measures.
    unsafe { sift_f2a_mcxt_reset_release(v.acc_cx) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st = unsafe { sift_rs_f2a_sbld_run_begin(b, err) };
    if st.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_f2a_sbld_measure(b) };
    }
    st
}

unsafe fn cursor_head(c: &mut RawCursors, i: usize, err: *mut SiftErrBuf) -> SiftStatus {
    if c.off[i] < c.end[i] {
        // SAFETY: reads `RawHead` at `c.off[i]`.
        unsafe {
            crate::f2a_cube_ffi::read_pod_into(
                ptr::from_ref(&c.sec).cast::<c_void>(),
                c.off[i],
                &mut c.head[i],
                err,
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let pool = unsafe { raw_pool_at(v, *v.raw_at) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let sec = unsafe { sift_scpool_section(pool) };
    let nu = n as usize;
    out.sec = sec;
    out.off.clear();
    out.end.clear();
    out.head.clear();
    out.off.resize(nu, 0);
    out.end.resize(nu, 0);
    out.head.resize(nu, RawHead::default());
    for i in 0..nu {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        out.off[i] = unsafe { run_start(v, first + (i as u32)) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        out.end[i] = unsafe { *(*v.run_end_ptr).add((first as usize) + i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe { cursor_head(out, i, err) });
    }
    SiftStatus::Ok
}

fn cursors_min(c: &RawCursors) -> Option<usize> {
    let mut at = None;
    let mut ord = u32::MAX;
    for (i, h) in c.head.iter().enumerate() {
        if h.ord < ord {
            ord = h.ord;
            at = Some(i);
        }
    }
    at
}

unsafe fn cursor_take(
    c: &mut RawCursors,
    i: usize,
    owned: &mut *mut c_char,
    ptr_out: &mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let hsz = size_of::<RawHead>() as u64;
    let len = u64::from(c.head[i].len);
    // SAFETY: views record body bytes.
    let st = unsafe {
        sift_f2a_bytes_view(
            ptr::from_ref(&c.sec).cast::<c_void>(),
            c.off[i] + hsz,
            len,
            owned,
            ptr_out,
            err,
        )
    };
    if st.is_ok() {
        c.off[i] += hsz + len;
    }
    st
}

unsafe fn fold_raw_for_merge(
    b: *mut c_void,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    r: &mut RawRd,
    nodes: &mut Vec<NodeRecC>,
    folded_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rk = MaybeUninit::<RawKey>::zeroed();
    // SAFETY: reads `RawKey`.
    crate::try_status!(unsafe {
        rd_bytes(r, rk.as_mut_ptr().cast::<u8>(), size_of::<RawKey>(), err)
    });
    // SAFETY: initialized above.
    let rk = unsafe { rk.assume_init() };
    if rk.spill_file >= 0 {
        *folded_out = false;
        return SiftStatus::Ok;
    }
    let mut run_nodes = crate::f2a_cube_ffi::empty_section();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { fold_key_body(b, v, sp, k, r, &rk, &mut run_nodes, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { (*k).l2_from_l1 |= rk.l2_from_l1 };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let narr = unsafe { (*k).narrivals };
    for j in 0..rk.nnodes {
        let mut node = MaybeUninit::<NodeRecC>::zeroed();
        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
        crate::try_status!(unsafe { sbld_node_at(&run_nodes, j, node.assume_init_mut(), err) });
        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
        let mut node = unsafe { node.assume_init() };
        node.first_arrival += narr;
        nodes.push(node);
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { (*k).narrivals += rk.narrivals };
    *folded_out = true;
    SiftStatus::Ok
}

unsafe fn emit_merged_key(
    v: &SiftBuildViewC,
    next: *mut SiftScopePoolC,
    k: *const KeyAccC,
    nodes: &[NodeRecC],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut rec = StringInfoDataC::default();
    // SAFETY: initializes `rec`.
    unsafe { strinfo_init(&mut rec) };
    let nodes_ptr = if nodes.is_empty() {
        ptr::null()
    } else {
        nodes.as_ptr()
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mut status = unsafe {
        put_key(
            v,
            k,
            nodes_ptr,
            nodes.len() as u32,
            ptr::null(),
            &mut rec,
            err,
        )
    };
    if status.is_ok() {
        // SAFETY: appends `RawHead` and `rec` payload to `next`.
        status = unsafe { append_raw_rec(next, (*k).ord, &rec, err) };
    }
    // SAFETY: frees `rec.data`.
    unsafe { pfree(rec.data.cast::<c_void>()) };
    status
}

unsafe fn runs_merge_level(
    b: *mut c_void,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    fan: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cur_at = unsafe { *v.raw_at };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let next = unsafe { raw_pool_at(v, 1 - cur_at) };
    let mut merge_cx = ptr::null_mut();
    // SAFETY: creates `merge_cx` and initializes `next` pool.
    crate::try_status!(unsafe {
        sift_f2a_allocset_exact_create(
            v.run_cx,
            c"scope run merge key".as_ptr(),
            &mut merge_cx,
            err,
        )
    });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let st = unsafe { raw_pool_init(v, sp, next, err) };
    if !st.is_ok() {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_mcxt_delete(merge_cx) };
        return st;
    }

    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let total_runs = unsafe { *v.nruns };
    let mut nruns = 0u32;
    let mut c = RawCursors {
        sec: crate::f2a_cube_ffi::empty_section(),
        off: Vec::new(),
        end: Vec::new(),
        head: Vec::new(),
    };
    let mut status = SiftStatus::Ok;
    let mut first = 0u32;
    while status.is_ok() && first < total_runs {
        let batch = fan.min(total_runs - first);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        status = unsafe { cursors_open(v, first, batch, &mut c, err) };
        while status.is_ok() {
            let Some(i) = cursors_min(&c) else { break };
            let ord = c.head[i].ord;
            let cnt = c.head[i..].iter().filter(|h| h.ord == ord).count();
            if cnt == 1 {
                let h = c.head[i];
                let rlen = (size_of::<RawHead>() as u64) + u64::from(h.len);
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                status = unsafe { sift_host_check_interrupts(err) };
                if status.is_ok() {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        sift_rs_f2a_scpool_append_section(next, &c.sec, c.off[i], rlen, err)
                    };
                }
                if status.is_ok() {
                    c.off[i] += rlen;
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe { cursor_head(&mut c, i, err) };
                }
            } else {
                // SAFETY: switches into `merge_cx` to fold duplicate ordinal runs.
                let old_cx = unsafe { sift_f2a_mcxt_switch(merge_cx) };
                let mut k: *mut KeyAccC = ptr::null_mut();
                let mut nodes: Vec<NodeRecC> = Vec::new();
                for j in i..c.head.len() {
                    while status.is_ok() && c.head[j].ord == ord {
                        let h = c.head[j];
                        let off = c.off[j];
                        let mut owned: *mut c_char = ptr::null_mut();
                        let mut p: *const c_char = ptr::null();
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        status = unsafe { cursor_take(&mut c, j, &mut owned, &mut p, err) };
                        if status.is_ok() {
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            status = unsafe { sift_host_check_interrupts(err) };
                        }
                        if status.is_ok() && k.is_null() {
                            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                            status = unsafe { sift_rs_f2a_sbld_key_new(b, ord, &mut k, err) };
                        }
                        if status.is_ok() {
                            let mut r = RawRd {
                                p: p.cast::<u8>(),
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                end: unsafe { p.cast::<u8>().add(h.len as usize) },
                            };
                            let mut folded = false;
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            status = unsafe {
                                fold_raw_for_merge(
                                    b,
                                    v,
                                    sp,
                                    k,
                                    &mut r,
                                    &mut nodes,
                                    &mut folded,
                                    err,
                                )
                            };
                            if status.is_ok() && !folded {
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                if unsafe { (*k).narrivals > 0 } || !nodes.is_empty() {
                                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                    status = unsafe { emit_merged_key(v, next, k, &nodes, err) };
                                    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                                    unsafe { sift_f2a_mcxt_reset(merge_cx) };
                                    k = ptr::null_mut();
                                    nodes.clear();
                                }
                                if status.is_ok() {
                                    let rlen = (size_of::<RawHead>() as u64) + u64::from(h.len);
                                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                    status = unsafe {
                                        sift_rs_f2a_scpool_append_section(
                                            next, &c.sec, off, rlen, err,
                                        )
                                    };
                                }
                            }
                        }
                        if !owned.is_null() {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { pfree(owned.cast::<c_void>()) };
                        }
                        if status.is_ok() {
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            status = unsafe { cursor_head(&mut c, j, err) };
                        }
                    }
                }
                if status.is_ok()
                    && !k.is_null()
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    && (unsafe { (*k).narrivals > 0 } || !nodes.is_empty())
                {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe { emit_merged_key(v, next, k, &nodes, err) };
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_f2a_mcxt_switch(old_cx);
                    sift_f2a_mcxt_reset(merge_cx);
                }
            }
        }
        if status.is_ok() {
            if !sp.partial {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_f2a_progress_build_count((first + fan).min(total_runs), total_runs) };
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *(*v.run_end_ptr).add(nruns as usize) = (*next).len;
            }
            nruns += 1;
        }
        first += fan;
    }

    // SAFETY: deletes `merge_cx`, swaps raw pool, and seals `next`.
    unsafe { sift_f2a_mcxt_delete(merge_cx) };
    if status.is_ok() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_scpool_close(raw_pool_at(v, cur_at));
            *v.raw_at = 1 - cur_at;
            *v.nruns = nruns;
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        status = unsafe { sift_rs_f2a_scpool_seal(next, err) };
    }
    status
}

/// FFI entrypoint for `sift_sbld_runs_end`.
///
/// # Safety
/// `b` must be valid; `out` may be null.
pub unsafe extern "C" fn sift_rs_f2a_sbld_runs_end(
    b: *mut c_void,
    out: *mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view and spec.
    let (v, sp) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        (v, sp)
    };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let fan = unsafe { merge_fan_in(&v, &sp) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if unsafe { *v.nactive > 0 } {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe { run_write(b, &v, &sp, err) });
    }
    // SAFETY: resets `acc_cx`, starts clean run state, and seals current raw pool.
    unsafe { sift_f2a_mcxt_reset_release(v.acc_cx) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    crate::try_status!(unsafe { sift_rs_f2a_sbld_run_begin(b, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let cur_pool = unsafe { raw_pool_at(&v, *v.raw_at) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    crate::try_status!(unsafe { sift_rs_f2a_scpool_seal(cur_pool, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let skip_merge = unsafe { *v.nruns <= 128 && (*cur_pool).spill.disk_len <= (*v.budget as u64) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    if !sp.partial && !skip_merge && unsafe { *v.nruns > fan } {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_f2a_bld_progress_phase(c"spill_merge".as_ptr(), u64::from(*v.nruns)) };
    }
    if !skip_merge {
        loop {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if unsafe { *v.nruns <= fan } {
                break;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe { runs_merge_level(b, &v, &sp, fan, err) });
        }
    }
    // SAFETY: adjusts read slots for final raw iterator pass.
    unsafe {
        let p = raw_pool_at(&v, *v.raw_at);
        let cap_slots = sift_scpool_read_slots((*v.env_cap / 4) as u64, (*p).spill.blk).max(2);
        (*p).spill.nslots = cap_slots.min((*v.nruns).min(fan).max(1));
    }
    // SAFETY: emits final object.
    unsafe { sift_rs_f2a_sbld_emit(b, out, sp.output, err) }
}

/// FFI entrypoint for `sift_sbld_raw_open`.
///
/// # Safety
/// `b` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_raw_open(
    b: *const c_void,
    out: *mut *mut SiftSbldRawIterState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view and opens cursors for all runs.
    let v = unsafe { bld_view(b.cast_mut()) };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nruns = unsafe { *v.nruns };
    let mut state = Box::new(SiftSbldRawIterState {
        c: RawCursors {
            sec: crate::f2a_cube_ffi::empty_section(),
            off: Vec::new(),
            end: Vec::new(),
            head: Vec::new(),
        },
    });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { cursors_open(&v, 0, nruns, &mut state.c, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { *out = Box::into_raw(state) };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_raw_next`.
///
/// # Safety
/// `b`, `it`, `l1_sec`, `nodes`, `nnodes`, and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_sbld_raw_next(
    b: *mut c_void,
    it: *mut SiftSbldRawIterState,
    l1_sec: *const SiftScopeSectionC,
    nodes: *mut SiftScopeSectionC,
    nnodes: *mut u32,
    out: *mut *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads view, spec, and borrows `it`.
    let (v, sp, itr) = unsafe {
        let v = bld_view(b);
        let sp = bld_spec(&v);
        *nnodes = 0;
        *out = ptr::null_mut();
        (v, sp, &mut *it)
    };
    let Some(first_i) = cursors_min(&itr.c) else {
        return SiftStatus::Ok;
    };
    let pool = v.end_nodes;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let cur_cx = unsafe { crate::flip5_agg_exec::sift_host_current_mcxt() };
    // SAFETY: initializes `end_work.nodes` entries pool.
    crate::try_status!(unsafe { sift_rs_f2a_scpool_init_entries(pool, cur_cx, err) });
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if unsafe { sift_f2a_temp_file_limit() } == 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*pool).limit = *v.budget as u64 };
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_scpool_attach_budget(pool, *v.pool_budget_ptr) };

    let ord = itr.c.head[first_i].ord;
    let mut k = ptr::null_mut();
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    crate::try_status!(unsafe { sift_rs_f2a_sbld_key_new(b, ord, &mut k, err) });
    for i in first_i..itr.c.head.len() {
        while itr.c.head[i].ord == ord {
            let len = itr.c.head[i].len;
            let mut owned: *mut c_char = ptr::null_mut();
            let mut p: *const c_char = ptr::null();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe { cursor_take(&mut itr.c, i, &mut owned, &mut p, err) });
            let mut r = RawRd {
                p: p.cast::<u8>(),
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                end: unsafe { p.cast::<u8>().add(len as usize) },
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let st = unsafe { fold_key(b, &v, &sp, k, &mut r, l1_sec, pool, err) };
            let st2 = if st.is_ok() {
                // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
                unsafe { sift_rs_f2a_sbld_time_cut(b, k, false, err) }
            } else {
                st
            };
            if !owned.is_null() {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { pfree(owned.cast::<c_void>()) };
            }
            crate::try_status!(st2);
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe { cursor_head(&mut itr.c, i, err) });
        }
    }
    // SAFETY: returns node section view and count.
    unsafe {
        *nodes = sift_scpool_section(pool);
        *nnodes = ((*pool).len / (size_of::<NodeRecC>() as u64)) as u32;
        *out = k;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_sbld_raw_close`.
///
/// # Safety
/// `it` must be null or returned by `sift_rs_f2a_sbld_raw_open`.
pub unsafe extern "C" fn sift_rs_f2a_sbld_raw_close(it: *mut SiftSbldRawIterState) {
    if !it.is_null() {
        // SAFETY: drops boxed iterator state.
        unsafe { drop(Box::from_raw(it)) };
    }
}
