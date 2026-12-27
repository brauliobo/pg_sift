use super::cursor::{EmSecCur, em_secheap_push, em_secheap_sift_down};
use super::*;
unsafe fn advance_secheap(
    heap: &mut Vec<usize>,
    cur: &mut [EmSecCur],
    idx: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::try_status!(unsafe { cur[idx].next(err) });
    if cur[idx].valid {
        em_secheap_sift_down(heap, 0, cur);
    } else {
        let last = heap.pop().unwrap_or(0);
        if !heap.is_empty() {
            heap[0] = last;
            em_secheap_sift_down(heap, 0, cur);
        }
    }
    SiftStatus::Ok
}
pub unsafe fn sift_rs_f2a_em_split(
    job: *const c_void,
    cuts: *mut i64,
    np: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2a_phase_visit_em_read(0);
        *n_out = 0;
        let mut nsrc = 0u32;
        let mut metas: *const *const SiftScopeMetaC = ptr::null();
        crate::try_status!(sift_f2a_merge_job_em_metas(
            job.cast(),
            &mut nsrc,
            &mut metas,
            err
        ));
        let mut largest: *const SiftScopeSectionC = ptr::null();
        let mut hdr = SiftScopeEntityMonthHeaderC::default();
        let mut sources = 0u32;
        let mut total = 0u64;
        for s in 0..nsrc {
            let m = &*(*metas.add(s as usize));
            if (m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0 {
                return SiftStatus::Ok;
            }
            let mut h = SiftScopeEntityMonthHeaderC::default();
            let mut ok = false;
            crate::try_status!(sift_rs_f2a_em_open_sec_hdr(
                &m.entity_month,
                &mut h,
                &mut ok,
                err
            ));
            if !ok || h.nentries == 0 {
                continue;
            }
            total += u64::from(h.nentries);
            sources += 1;
            if h.nentries > hdr.nentries {
                largest = &m.entity_month;
                hdr = h;
            }
        }
        if sources < 2 || total < u64::from(EM_FENCE) || np == 0 {
            return SiftStatus::Ok;
        }
        let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
        let mut n = 0u32;
        for i in 0..np {
            let mut e = SiftScopeEntityMonthEntryC::default();
            let at = u64::from(i) * u64::from(hdr.nentries) / u64::from(np);
            crate::try_status!(sift_f2a_bytes_read(
                largest,
                hdr.entries_off + at * esz,
                esz,
                ptr::from_mut(&mut e).cast::<c_void>(),
                err,
            ));
            let dup = n > 0 && { *cuts.add((n - 1) as usize) == e.entity_id };
            if !dup {
                *cuts.add(n as usize) = e.entity_id;
                n += 1;
            }
        }
        *n_out = if n > 1 { n } else { 0 };
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_f2a_em_stitch(
    eo: *mut EmOutC,
    sec: *const SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let eor = {
            sift_f2a_phase_visit_em_read(1);
            &mut *eo
        };
        let base = sift_f2a_write_len(eor.out) - eor.base;
        let mut c = EmSecCur::new(sec);
        let mut ok = false;
        crate::try_status!(sift_rs_f2a_em_open_sec_hdr(sec, &mut c.hdr, &mut ok, err));
        if !ok {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope merge: invalid entity-month shard",
            );
        }
        crate::try_status!(c.load_parts(err));
        crate::try_status!(c.next(err));
        let mut end_off = 0u64;
        while c.valid {
            let mut dm_bytes = 0u32;
            let dm_ok = match em_dm_wire_len_inner(
                sec,
                c.hdr.cubes_off + c.cur.cube_off + u64::from(c.cur.cube_len),
                c.cur.day_mask_len,
                &mut dm_bytes,
                err,
            ) {
                Ok(b) => b,
                Err(st) => return st,
            };
            if !dm_ok {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope merge: invalid entity-month day mask length",
                );
            }
            let eend = c.cur.cube_off + u64::from(c.cur.cube_len) + u64::from(dm_bytes);
            if eend > end_off {
                end_off = eend;
            }
            crate::try_status!(sift_rs_f2a_em_out_push(
                eo,
                &c.k,
                base + c.cur.cube_off,
                c.cur.cube_len,
                c.cur.day_mask_len,
                err,
            ));
            crate::try_status!(c.next(err));
        }
        sift_f2a_scope_stream_range(eor.out, sec, c.hdr.cubes_off, end_off, err)
    }
}
#[allow(clippy::too_many_arguments)]
unsafe fn em_merge_sections_impl(
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    drop_ents: *const i64,
    ndrop: u32,
    drop_parts: *const u64,
    ndrop_parts: u32,
    lo: *const i64,
    hi: *const i64,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    pool_limit: u64,
    budget: *mut SiftScopePoolBudgetC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if nsecs == 0 {
        return SiftStatus::Ok;
    }
    let n = nsecs as usize;
    let mut cur: Vec<EmSecCur> = (0..n)
        .map(|s| EmSecCur::new(unsafe { secs.add(s) }))
        .collect();
    let mut heap: Vec<usize> = Vec::with_capacity(n);
    for s in 0..n {
        let sec = unsafe { secs.add(s) };
        if unsafe { (*sec).len } == 0 {
            continue;
        }
        let mut hok = false;
        crate::try_status!(unsafe {
            sift_rs_f2a_em_open_sec_hdr(sec, &mut cur[s].hdr, &mut hok, err)
        });
        if !hok || cur[s].hdr.nentries == 0 {
            continue;
        }
        crate::try_status!(unsafe { cur[s].load_parts(err) });
        if !lo.is_null() {
            let mut pos = 0u32;
            crate::try_status!(unsafe {
                sift_rs_f2a_em_find_entity(sec, &cur[s].hdr, *lo, &mut pos, err)
            });
            cur[s].pos = pos;
        }
        if !hi.is_null() {
            let mut end_pos = 0u32;
            crate::try_status!(unsafe {
                sift_rs_f2a_em_find_entity(sec, &cur[s].hdr, *hi, &mut end_pos, err)
            });
            cur[s].hdr.nentries = end_pos;
        }
        if s == 0 && !drop_ents.is_null() && ndrop > 0 {
            cur[s].drop_ents = drop_ents;
            cur[s].ndrop = ndrop;
        }
        if s == 0 && !drop_parts.is_null() && ndrop_parts > 0 {
            cur[s].drop_parts = drop_parts;
            cur[s].ndrop_parts = ndrop_parts;
        }
        crate::try_status!(unsafe { cur[s].next(err) });
        if cur[s].valid {
            em_secheap_push(&mut heap, s, &cur);
        }
    }
    if heap.is_empty() {
        return SiftStatus::Ok;
    }
    let mut eo = MaybeUninit::<EmOutC>::zeroed();
    crate::try_status!(unsafe {
        sift_rs_f2a_em_out_init_budget(eo.as_mut_ptr(), out, pool_limit, budget, err)
    });
    let eo = unsafe { eo.assume_init_mut() };
    let mut status = SiftStatus::Ok;
    while !heap.is_empty() {
        let s0 = heap[0];
        let best = cur[s0].k;
        let e0 = cur[s0].cur;
        status = unsafe { sift_host_check_interrupts(err) };
        if !status.is_ok() {
            break;
        }
        status = unsafe { advance_secheap(&mut heap, &mut cur, s0, err) };
        if !status.is_ok() {
            break;
        }
        let read_dm_len =
            |c: &EmSecCur, e: &SiftScopeEntityMonthEntryC| -> Result<u32, SiftStatus> {
                let mut dm_bytes = 0u32;
                let dm_ok = unsafe {
                    em_dm_wire_len_inner(
                        c.sec,
                        c.hdr.cubes_off + e.cube_off + u64::from(e.cube_len),
                        e.day_mask_len,
                        &mut dm_bytes,
                        err,
                    )?
                };
                if !dm_ok {
                    return Err(set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope merge: invalid entity-month day mask length",
                    ));
                }
                Ok(dm_bytes)
            };
        let read_cube_and_dm = |c: &EmSecCur,
                                e: &SiftScopeEntityMonthEntryC,
                                dst_cube: *mut SiftScopeCubeAccC,
                                dst_dm: &mut SiftEmDayMasksC|
         -> Result<bool, SiftStatus> {
            let dm_bytes = read_dm_len(c, e)?;
            let (owned, bytes) = unsafe {
                crate::f2::cube::bytes_view(
                    c.sec,
                    c.hdr.cubes_off + e.cube_off,
                    u64::from(e.cube_len) + u64::from(dm_bytes),
                    err,
                )?
            };
            let mut have = false;
            let st = unsafe {
                sift_rs_f2a_scube_read_bytes(
                    bytes, e.cube_len, dst_cube, true, true, &mut have, err,
                )
            };
            if st.is_ok() && have && dm_bytes > 0 {
                let _ = unsafe {
                    sift_em_dm_decode(
                        bytes.add(e.cube_len as usize),
                        dm_bytes,
                        e.day_mask_len == SIFT_EM_DM_WIDE_LEN,
                        dst_dm,
                    )
                };
            }
            unsafe { pfree(owned) };
            if st.is_ok() { Ok(have) } else { Err(st) }
        };
        if heap.is_empty() || em_key_cmp(&cur[heap[0]].k, &best) != Ordering::Equal {
            let off = unsafe { sift_f2a_write_len(eo.out) } - eo.base;
            let dm_bytes = match read_dm_len(&cur[s0], &e0) {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            };
            status = unsafe {
                sift_f2a_scope_stream_range(
                    eo.out,
                    cur[s0].sec,
                    cur[s0].hdr.cubes_off + e0.cube_off,
                    u64::from(e0.cube_len) + u64::from(dm_bytes),
                    err,
                )
            };
            if !status.is_ok() {
                break;
            }
            status = unsafe {
                sift_rs_f2a_em_out_push(eo, &best, off, e0.cube_len, e0.day_mask_len, err)
            };
            if !status.is_ok() {
                break;
            }
        } else {
            let mut acc = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
            let mut dm_acc = MaybeUninit::<SiftEmDayMasksC>::zeroed();
            let dm_acc = unsafe { dm_acc.assume_init_mut() };
            let mut have = match read_cube_and_dm(&cur[s0], &e0, acc.as_mut_ptr(), dm_acc) {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            };
            while !heap.is_empty() && em_key_cmp(&cur[heap[0]].k, &best) == Ordering::Equal {
                let sr = heap[0];
                let er = cur[sr].cur;
                let mut cb = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
                let mut dm_r = MaybeUninit::<SiftEmDayMasksC>::zeroed();
                let dm_r = unsafe { dm_r.assume_init_mut() };
                let cok = match read_cube_and_dm(&cur[sr], &er, cb.as_mut_ptr(), dm_r) {
                    Ok(v) => v,
                    Err(st) => {
                        status = st;
                        break;
                    }
                };
                if cok {
                    if !have {
                        unsafe {
                            *acc.as_mut_ptr() = cb.assume_init();
                        }
                        *dm_acc = *dm_r;
                        have = true;
                    } else {
                        status = unsafe { em_merge_cube(acc.as_mut_ptr(), cb.as_mut_ptr(), err) };
                        if !status.is_ok() {
                            break;
                        }
                        unsafe { sift_em_dm_merge(dm_acc, dm_r) };
                    }
                }
                status = unsafe { advance_secheap(&mut heap, &mut cur, sr, err) };
                if !status.is_ok() {
                    break;
                }
            }
            if !status.is_ok() {
                if have {
                    unsafe { sift_scube_free(acc.as_mut_ptr()) };
                }
                break;
            }
            if have {
                status =
                    unsafe { sift_rs_f2a_em_out_emit_cube(eo, &best, acc.as_ptr(), dm_acc, err) };
                unsafe { sift_scube_free(acc.as_mut_ptr()) };
                if !status.is_ok() {
                    break;
                }
            }
        }
    }
    if status.is_ok() {
        status = unsafe { sift_rs_f2a_em_out_finish(eo, err) };
    }
    let mut eb_f = SiftErrBuf::zeroed();
    let st_f = unsafe { sift_rs_f2a_em_out_free(eo, if status.is_ok() { err } else { &mut eb_f }) };
    crate::try_status!(status);
    st_f
}
pub unsafe fn sift_rs_f2a_em_merge_sections(
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        em_merge_sections_impl(
            secs,
            nsecs,
            ptr::null(),
            0,
            ptr::null(),
            0,
            ptr::null(),
            ptr::null(),
            out,
            0,
            ptr::null_mut(),
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_em_merge_range_budget(
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    lo: *const i64,
    hi: *const i64,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    pool_limit: u64,
    budget: *mut SiftScopePoolBudgetC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        em_merge_sections_impl(
            secs,
            nsecs,
            ptr::null(),
            0,
            ptr::null(),
            0,
            lo,
            hi,
            out,
            pool_limit,
            budget,
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_em_merge_filtered_parts(
    old_sec: *const SiftScopeSectionC,
    drop_ents: *const i64,
    ndrop: u32,
    drop_parts: *const u64,
    ndrop_parts: u32,
    extras: *const SiftScopeSectionC,
    nextras: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut all = Vec::with_capacity((nextras as usize) + 1);
        if !old_sec.is_null() {
            all.push(*old_sec);
        } else {
            all.push(crate::f2::cube::empty_section());
        }
        for i in 0..(nextras as usize) {
            all.push(*extras.add(i));
        }
        em_merge_sections_impl(
            all.as_ptr(),
            nextras + 1,
            drop_ents,
            ndrop,
            drop_parts,
            ndrop_parts,
            ptr::null(),
            ptr::null(),
            out,
            0,
            ptr::null_mut(),
            err,
        )
    }
}
pub unsafe fn sift_rs_f2a_em_merge_filtered(
    old_sec: &SiftScopeSectionC,
    drop_ents: *const i64,
    ndrop: u32,
    extras: *const SiftScopeSectionC,
    nextras: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_rs_f2a_em_merge_filtered_parts(
            old_sec,
            drop_ents,
            ndrop,
            ptr::null(),
            0,
            extras,
            nextras,
            out,
            err,
        )
    }
}
