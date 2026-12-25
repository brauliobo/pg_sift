use super::*;

/// C-ABI export for `sift_scpool_find_source`.
///
/// # Safety
/// `s` and `source_off` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_find_source(
    s: *const SiftScopeSectionC,
    mut off: u64,
    len: u64,
    source: *const c_void,
    source_off: *mut u64,
) -> bool {
    // SAFETY: `s` is valid.
    let sr = unsafe { &*s };
    // SAFETY: returns the static `sift_scpool_read` C callback pointer.
    if sr.read != unsafe { sift_f2a_scpool_read_fn() } || len == 0 {
        return false;
    }
    // SAFETY: `sr.arg` is `SiftScopePoolC`.
    let p = unsafe { &*sr.arg.cast::<SiftScopePoolC>() };
    if p.borrow_source != source {
        return false;
    }
    off += sr.off;
    let i = next_pool_ref(p, off);
    if i == p.nrefs {
        return false;
    }
    // SAFETY: `i < p.nrefs`.
    let r = unsafe { &*p.refs.add(i as usize) };
    if off < r.off || len > r.off + r.len - off {
        return false;
    }
    // SAFETY: `source_off` is valid.
    unsafe { *source_off = r.source.off + (off - r.off) };
    true
}

/// C-ABI export for `sift_scpool_same_source`.
///
/// # Safety
/// `s` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_same_source(
    s: *const SiftScopeSectionC,
    off: u64,
    len: u64,
    source: *const c_void,
    source_off: u64,
) -> bool {
    let mut found = 0u64;
    // SAFETY: delegates to `sift_scpool_find_source`.
    unsafe { sift_scpool_find_source(s, off, len, source, &mut found) && found == source_off }
}

/// FFI entrypoint for `sift_scpool_append_section`.
///
/// # Safety
/// `p` and `s` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scpool_append_section(
    p: *mut SiftScopePoolC,
    s: *const SiftScopeSectionC,
    off: u64,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if len == 0 {
        return SiftStatus::Ok;
    }
    // SAFETY: `s` is valid.
    let sr = unsafe { &*s };
    if !sr.p.is_null() {
        if off > sr.len || len > sr.len - off {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope pool: byte range outside section",
            );
        }
        // SAFETY: `off + len <= sr.len`.
        return unsafe {
            sift_rs_f2a_scpool_append(p, sr.p.add(off as usize).cast::<c_void>(), len, err)
        };
    }
    let mut buf = [0u8; 8192];
    let mut at = 0u64;
    while at < len {
        let take = (buf.len() as u64).min(len - at);
        // SAFETY: reads chunk from `s`.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                s.cast::<c_void>(),
                off + at,
                take,
                buf.as_mut_ptr().cast::<c_void>(),
                err,
            )
        });
        // SAFETY: appends chunk to `p`.
        crate::try_status!(unsafe {
            sift_rs_f2a_scpool_append(p, buf.as_ptr().cast::<c_void>(), take, err)
        });
        at += take;
    }
    SiftStatus::Ok
}

unsafe fn pool_read_owned(
    p: &mut SiftScopePoolC,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pool(3) };
    if p.spill.file.is_null() {
        // SAFETY: copies inline bytes.
        unsafe {
            ptr::copy_nonoverlapping(
                p.bytes.data.add(off as usize).cast::<u8>(),
                dst.cast::<u8>(),
                len as usize,
            );
        }
        SiftStatus::Ok
    } else if p.spill.blk == 0 {
        if off != p.spill.disk_len {
            // SAFETY: seeks spill file to `off`.
            crate::try_status!(unsafe { sift_f2a_spill_seek(&mut p.spill, off, err) });
        }
        // SAFETY: reads `len` bytes from spill file.
        let st = unsafe {
            sift_host_buffile_read_exact(
                p.spill.file.cast::<HostBufFile>(),
                dst.cast::<u8>(),
                len as usize,
                err,
            )
        };
        if st.is_ok() {
            p.spill.disk_len = off + len;
        }
        st
    } else {
        // SAFETY: reads from block-compressed spill.
        unsafe { sift_f2a_spill_read(&mut p.spill, off, len, dst, err) }
    }
}

/// FFI entrypoint for `sift_scpool_read`.
///
/// # Safety
/// `arg` and `dst` (for `len` bytes) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scpool_read(
    arg: *mut c_void,
    mut off: u64,
    mut len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` points to `SiftScopePoolC`.
    let p = unsafe { &mut *arg.cast::<SiftScopePoolC>() };
    let mut out = dst.cast::<u8>();
    let mut i = next_pool_ref(p, off);
    while len > 0 {
        let (take, st) = if i >= p.nrefs {
            let take = len;
            let owned_off = p.owned_len - (p.len - off);
            // SAFETY: reads trailing owned bytes.
            (take, unsafe {
                pool_read_owned(p, owned_off, take, out.cast::<c_void>(), err)
            })
        } else {
            // SAFETY: `i < p.nrefs`.
            let r = unsafe { *p.refs.add(i as usize) };
            if off < r.off {
                let take = len.min(r.off - off);
                let owned_off = r.owned_off - (r.off - off);
                // SAFETY: reads owned bytes before ref `i`.
                (take, unsafe {
                    pool_read_owned(p, owned_off, take, out.cast::<c_void>(), err)
                })
            } else {
                let take = len.min(r.off + r.len - off);
                i += 1;
                // SAFETY: reads borrowed bytes via `r.source.read`.
                (take, unsafe {
                    sift_f2a_sec_call_read(
                        &r.source,
                        r.source.off + (off - r.off),
                        take,
                        out.cast::<c_void>(),
                        err,
                    )
                })
            }
        };
        crate::try_status!(st);
        off += take;
        // SAFETY: advances output pointer by `take`.
        out = unsafe { out.add(take as usize) };
        len -= take;
    }
    SiftStatus::Ok
}

/// C-ABI export for `sift_scpool_section`.
///
/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_section(p: *const SiftScopePoolC) -> SiftScopeSectionC {
    // SAFETY: `p` is valid.
    let pr = unsafe { &*p };
    if !pr.spill.file.is_null() || pr.nrefs > 0 {
        SiftScopeSectionC {
            p: ptr::null(),
            len: pr.len,
            off: 0,
            // SAFETY: returns the static `sift_scpool_read` C callback pointer.
            read: unsafe { sift_f2a_scpool_read_fn() },
            arg: p.cast_mut().cast::<c_void>(),
        }
    } else {
        SiftScopeSectionC {
            p: pr.bytes.data,
            len: pr.len,
            off: 0,
            read: ptr::null(),
            arg: ptr::null_mut(),
        }
    }
}

/// FFI entrypoint for `sift_scpool_seal`.
///
/// # Safety
/// `p` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scpool_seal(
    p: *mut SiftScopePoolC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` is valid.
    let pr = unsafe { &mut *p };
    if pr.spill.file.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: seals spill file.
    crate::try_status!(unsafe { sift_f2a_spill_seal(&mut pr.spill, err) });
    let disk_len = pr.spill.disk_len;
    if pr.spill.prefix.is_null()
        && disk_len > 0
        && disk_len <= u64::from(pr.spill.blk) * u64::from(pr.spill.nslots.max(2))
        // SAFETY: checks shared budget for sealed prefix cache.
        && unsafe { pool_budget_charge(pr, pr.shared_held + disk_len) }
    {
        // SAFETY: allocates sealed prefix cache in `pr.spill.mcxt`.
        let pref = unsafe { palloc_in(pr.spill.mcxt, disk_len as usize, false) }.cast::<c_char>();
        // SAFETY: seeks spill file to 0.
        let st = unsafe { sift_f2a_spill_seek(&mut pr.spill, 0, err) };
        if !st.is_ok() {
            // SAFETY: frees prefix on seek failure.
            unsafe { pfree(pref.cast::<c_void>()) };
            return st;
        }
        // SAFETY: reads entire compressed spill into prefix cache.
        let st = unsafe {
            sift_host_buffile_read_exact(
                pr.spill.file.cast::<HostBufFile>(),
                pref.cast::<u8>(),
                disk_len as usize,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: frees prefix on read failure.
            unsafe { pfree(pref.cast::<c_void>()) };
            return st;
        }
        pr.spill.prefix = pref;
        pr.spill.prefix_cap = disk_len;
        pr.spill.owns_prefix = true;
    }
    SiftStatus::Ok
}

unsafe fn pool_free(p: &mut SiftScopePoolC) {
    // SAFETY: releases budget, frees bytes, spill buffers, and refs.
    unsafe {
        pool_budget_release(p);
        if !p.bytes.data.is_null() {
            pfree(p.bytes.data.cast::<c_void>());
            p.bytes = StringInfoDataC::default();
        }
        sift_f2a_spill_free(&mut p.spill);
        if !p.refs.is_null() {
            pfree(p.refs.cast::<c_void>());
        }
    }
    p.refs = ptr::null_mut();
    p.nrefs = 0;
    p.cap_refs = 0;
    p.len = 0;
    p.owned_len = 0;
}

/// C-ABI export for `sift_scpool_close`.
///
/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_close(p: *mut SiftScopePoolC) {
    // SAFETY: closes spill file and frees pool.
    unsafe {
        let pr = &mut *p;
        sift_f2a_buffile_close_slot(&mut pr.spill.file);
        pool_free(pr);
    }
}

/// C-ABI export for `sift_scpool_close_unwind`.
///
/// # Safety
/// `p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scpool_close_unwind(p: *mut SiftScopePoolC) {
    // SAFETY: unwind-closes spill file and frees pool.
    unsafe {
        let pr = &mut *p;
        sift_f2a_buffile_close_unwind_slot(&mut pr.spill.file);
        pool_free(pr);
    }
}

/// FFI entrypoint for `sift_scope_sections_equal`.
///
/// # Safety
/// `a`, `b`, and `eq_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_sections_equal(
    a: *const SiftScopeSectionC,
    b: *const SiftScopeSectionC,
    eq_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `a` and `b` are valid.
    let (ar, br) = unsafe { (&*a, &*b) };
    if ar.len != br.len || ar.len == 0 {
        // SAFETY: `eq_out` is valid.
        unsafe { *eq_out = ar.len == br.len };
        return SiftStatus::Ok;
    }
    // SAFETY: views section bytes.
    let (oa, pa) =
        match unsafe { crate::f2a_cube_ffi::bytes_view(a.cast::<c_void>(), 0, ar.len, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let mut ob: *mut c_char = ptr::null_mut();
    let mut pb: *const c_char = ptr::null();
    // SAFETY: views `b`.
    let st = unsafe { sift_f2a_bytes_view(b.cast::<c_void>(), 0, br.len, &mut ob, &mut pb, err) };
    if !st.is_ok() {
        // SAFETY: frees `oa`.
        unsafe { pfree(oa.cast::<c_void>()) };
        return st;
    }
    // SAFETY: both views span `ar.len` bytes.
    let eq = unsafe {
        core::slice::from_raw_parts(pa.cast::<u8>(), ar.len as usize)
            == core::slice::from_raw_parts(pb.cast::<u8>(), br.len as usize)
    };
    // SAFETY: frees temporary views and writes output.
    unsafe {
        pfree(oa.cast::<c_void>());
        pfree(ob.cast::<c_void>());
        *eq_out = eq;
    }
    SiftStatus::Ok
}

/* ---- Bounded external merge sort (SiftScopeSort) ---- */

/// C-ABI export for `sift_scsort_init`.
///
/// # Safety
/// `s`, `cx`, `budget`, and `cmp` must be valid; `size > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scsort_init(
    s: *mut SiftScopeSortC,
    cx: *mut HostMemCtx,
    budget: *mut SiftScopePoolBudgetC,
    size: u32,
    cmp: Option<crate::f2a_cube_ffi::abi::SiftSortCmpFn>,
    unique: bool,
) {
    // SAFETY: `budget` and `s` are valid.
    let blim = unsafe { (*budget).limit };
    let max_bytes = (blim / 16).clamp(BLCKSZ as u64, 16 * (BLCKSZ as u64));
    // SAFETY: zeroes and populates `s`.
    unsafe {
        ptr::write_bytes(s, 0, 1);
        let sr = &mut *s;
        sr.cx = cx;
        sr.budget = budget;
        sr.size = size;
        sr.cmp = cmp;
        sr.unique = unique;
        sr.cap = (BLCKSZ as u32) / size;
        sr.max_cap = (max_bytes as u32) / size;
    }
}

unsafe fn sort_pool(s: &mut SiftScopeSortC, idx: usize, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: `s.budget` is valid.
    let lim = unsafe { (*s.budget).limit };
    let p = &mut s.pool[idx] as *mut SiftScopePoolC;
    // SAFETY: initializes sort run pool.
    let st = unsafe { sift_rs_f2a_scpool_init_blk(p, s.cx, lim, BLCKSZ as u32, 2, err) };
    if st.is_ok() {
        // SAFETY: attaches shared budget.
        unsafe { sift_scpool_attach_budget(p, s.budget) };
    }
    st
}

unsafe fn sort_batch(s: &mut SiftScopeSortC) {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pool(4) };
    let n = s.n as usize;
    let sz = s.size as usize;
    if n <= 1 {
        return;
    }
    let Some(cmp_fn) = s.cmp else {
        return;
    };
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_unstable_by(|&a, &b| {
        // SAFETY: `a, b < n`.
        let c = unsafe {
            cmp_fn(
                s.items.add(a * sz).cast::<c_void>(),
                s.items.add(b * sz).cast::<c_void>(),
            )
        };
        c.cmp(&0)
    });
    let mut sorted = vec![0u8; n * sz];
    for (dst_i, &src_i) in order.iter().enumerate() {
        // SAFETY: copies record `src_i`.
        unsafe {
            ptr::copy_nonoverlapping(
                s.items.add(src_i * sz).cast::<u8>(),
                sorted.as_mut_ptr().add(dst_i * sz),
                sz,
            );
        }
    }
    if !s.unique {
        // SAFETY: copies sorted records back into `s.items`.
        unsafe { ptr::copy_nonoverlapping(sorted.as_ptr(), s.items.cast::<u8>(), n * sz) };
        return;
    }
    let mut out = 0usize;
    for i in 0..n {
        // SAFETY: `i < n`.
        let cur = unsafe { sorted.as_ptr().add(i * sz) };
        let dup = out > 0 && {
            // SAFETY: compares against last kept item.
            unsafe {
                cmp_fn(
                    s.items.add((out - 1) * sz).cast::<c_void>(),
                    cur.cast::<c_void>(),
                ) == 0
            }
        };
        if dup {
            continue;
        }
        // SAFETY: writes unique item to `s.items[out]`.
        unsafe { ptr::copy_nonoverlapping(cur, s.items.add(out * sz).cast::<u8>(), sz) };
        out += 1;
    }
    s.n = out as u32;
}

unsafe fn sort_flush(s: &mut SiftScopeSortC, err: *mut SiftErrBuf) -> SiftStatus {
    let len = u64::from(s.n) * u64::from(s.size);
    let was_zero = s.runs == 0;
    s.runs += 1;
    if was_zero {
        // SAFETY: initializes `s.pool[0]`.
        crate::try_status!(unsafe { sort_pool(s, 0, err) });
    }
    let p = &mut s.pool[0] as *mut SiftScopePoolC;
    // SAFETY: writes run length header.
    crate::try_status!(unsafe {
        sift_rs_f2a_scpool_append(
            p,
            ptr::from_ref(&len).cast::<c_void>(),
            size_of::<u64>() as u64,
            err,
        )
    });
    // SAFETY: writes run records.
    let st = unsafe { sift_rs_f2a_scpool_append(p, s.items.cast::<c_void>(), len, err) };
    if st.is_ok() {
        s.n = 0;
    }
    st
}

unsafe fn sort_grow(s: &mut SiftScopeSortC) -> bool {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pool(5) };
    let delta = u64::from(s.cap) * u64::from(s.size);
    // SAFETY: `s.budget` is valid.
    let budget = unsafe { &*s.budget };
    // SAFETY: checks live budget.
    if s.cap * 2 > s.max_cap || unsafe { pool_budget_live(budget) } + delta > budget.limit {
        return false;
    }
    // SAFETY: grows `s.items`.
    s.items = unsafe {
        repalloc_or_alloc(
            s.items.cast::<c_void>(),
            (s.cap as usize) * 2 * (s.size as usize),
        )
    }
    .cast::<c_char>();
    s.cap *= 2;
    true
}

/// FFI entrypoint for `sift_scsort_put`.
///
/// # Safety
/// `s` and `record` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scsort_put(
    s: *mut SiftScopeSortC,
    record: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `s`.
    let sr = unsafe {
        sift_f2a_phase_visit_pool(6);
        &mut *s
    };
    let sz = sr.size as usize;
    if sr.items.is_null() {
        // SAFETY: allocates initial batch buffer in `sr.cx`.
        sr.items = unsafe { palloc_in(sr.cx, sz * (sr.cap as usize), false) }.cast::<c_char>();
    }
    if sr.n == sr.cap {
        // SAFETY: sorts current batch.
        unsafe { sort_batch(sr) };
        // SAFETY: grows or flushes run.
        if sr.n >= sr.cap / 2 && !unsafe { sort_grow(sr) } {
            // SAFETY: flushes run to pool.
            crate::try_status!(unsafe { sort_flush(sr, err) });
        }
    }
    // SAFETY: appends record to `sr.items`.
    unsafe {
        ptr::copy_nonoverlapping(
            record.cast::<u8>(),
            sr.items.add((sr.n as usize) * sz).cast::<u8>(),
            sz,
        );
    }
    sr.n += 1;
    SiftStatus::Ok
}

unsafe fn sort_merge(s: &mut SiftScopeSortC, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pool(7) };
    let active = s.active as usize;
    let next = 1 - active;
    // SAFETY: seals source pool.
    crate::try_status!(unsafe { sift_rs_f2a_scpool_seal(&mut s.pool[active], err) });
    // SAFETY: initializes destination pool.
    crate::try_status!(unsafe { sort_pool(s, next, err) });
    let Some(cmp_fn) = s.cmp else {
        return SiftStatus::Ok;
    };
    let sz = u64::from(s.size);
    let src_ptr = &mut s.pool[active] as *mut SiftScopePoolC;
    let dst_ptr = &mut s.pool[next] as *mut SiftScopePoolC;
    // SAFETY: reads `src_ptr->len`.
    let src_len = unsafe { (*src_ptr).len };
    let mut pos = 0u64;
    let head0 = s.items;
    // SAFETY: `s.items` has capacity >= 2 records.
    let head1 = unsafe { s.items.add(s.size as usize) };
    let heads = [head0, head1];

    while pos < src_len {
        let mut at = [0u64; 2];
        let mut end = [0u64; 2];
        let mut total = 0u64;
        for i in 0..2 {
            let mut len = 0u64;
            if pos < src_len {
                // SAFETY: reads run length.
                crate::try_status!(unsafe {
                    crate::f2a_cube_ffi::pool_read_into(
                        src_ptr.cast::<c_void>(),
                        pos,
                        &mut len,
                        err,
                    )
                });
                pos += size_of::<u64>() as u64;
                if len > 0 {
                    // SAFETY: reads first record of run `i`.
                    crate::try_status!(unsafe {
                        sift_rs_f2a_scpool_read(
                            src_ptr.cast::<c_void>(),
                            pos,
                            sz,
                            heads[i].cast::<c_void>(),
                            err,
                        )
                    });
                }
            }
            at[i] = pos;
            pos += len;
            end[i] = pos;
            total += len;
        }
        // SAFETY: writes merged run length header.
        crate::try_status!(unsafe {
            sift_rs_f2a_scpool_append(
                dst_ptr,
                ptr::from_ref(&total).cast::<c_void>(),
                size_of::<u64>() as u64,
                err,
            )
        });
        while at[0] < end[0] || at[1] < end[1] {
            let i = usize::from(
                at[0] == end[0]
                    || (at[1] < end[1] && {
                        // SAFETY: compares current heads.
                        unsafe { cmp_fn(heads[0].cast::<c_void>(), heads[1].cast::<c_void>()) > 0 }
                    }),
            );
            // SAFETY: checks interrupts.
            crate::try_status!(unsafe { sift_host_check_interrupts(err) });
            // SAFETY: writes smaller record to `dst_ptr`.
            crate::try_status!(unsafe {
                sift_rs_f2a_scpool_append(dst_ptr, heads[i].cast::<c_void>(), sz, err)
            });
            at[i] += sz;
            if at[i] < end[i] {
                // SAFETY: reads next record from run `i`.
                crate::try_status!(unsafe {
                    sift_rs_f2a_scpool_read(
                        src_ptr.cast::<c_void>(),
                        at[i],
                        sz,
                        heads[i].cast::<c_void>(),
                        err,
                    )
                });
            }
        }
    }
    // SAFETY: closes source pool.
    unsafe { sift_scpool_close(src_ptr) };
    s.active = next as u32;
    s.runs = s.runs.div_ceil(2);
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scsort_finish`.
///
/// # Safety
/// `s` and `sec_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scsort_finish(
    s: *mut SiftScopeSortC,
    sec_out: *mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `s`.
    let sr = unsafe {
        sift_f2a_phase_visit_pool(8);
        &mut *s
    };
    if sr.n > 0 {
        // SAFETY: sorts final in-memory batch.
        unsafe { sort_batch(sr) };
    }
    if sr.runs == 0 {
        // SAFETY: writes in-memory section.
        unsafe {
            *sec_out = SiftScopeSectionC {
                p: sr.items,
                len: u64::from(sr.n) * u64::from(sr.size),
                off: 0,
                read: ptr::null(),
                arg: ptr::null_mut(),
            };
        }
        return SiftStatus::Ok;
    }
    // SAFETY: flushes final batch as a run.
    crate::try_status!(unsafe { sort_flush(sr, err) });
    while sr.runs > 1 {
        // SAFETY: merges runs pairwise.
        crate::try_status!(unsafe { sort_merge(sr, err) });
    }
    let active = sr.active as usize;
    let p = &mut sr.pool[active] as *mut SiftScopePoolC;
    // SAFETY: seals final pool and gets its section.
    crate::try_status!(unsafe { sift_rs_f2a_scpool_seal(p, err) });
    // SAFETY: builds section view skipping 8-byte run-length prefix.
    let mut sec = unsafe { sift_scpool_section(p) };
    if !sec.p.is_null() {
        // SAFETY: advances inline pointer by 8 bytes.
        sec.p = unsafe { sec.p.add(size_of::<u64>()) };
    }
    sec.off += size_of::<u64>() as u64;
    sec.len -= size_of::<u64>() as u64;
    // SAFETY: writes output section.
    unsafe { *sec_out = sec };
    SiftStatus::Ok
}

/// C-ABI export for `sift_scsort_close`.
///
/// # Safety
/// `s` must be valid.
pub unsafe extern "C" fn sift_scsort_close(s: *mut SiftScopeSortC) {
    // SAFETY: `s` is valid.
    let sr = unsafe { &mut *s };
    // SAFETY: frees items buffer.
    unsafe { pfree(sr.items.cast::<c_void>()) };
    if sr.runs > 0 {
        // SAFETY: closes active run pool.
        unsafe { sift_scpool_close(&mut sr.pool[sr.active as usize]) };
    }
}
