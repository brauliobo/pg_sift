use super::*;
pub(crate) unsafe fn sift_scpool_find_source(
    s: *const SiftScopeSectionC,
    mut off: u64,
    len: u64,
    source: *const c_void,
) -> Option<u64> {
    unsafe {
        let sr = &*s;
        if sr.read != sift_f2a_scpool_read_fn() || len == 0 {
            return None;
        }
        let p = &*sr.arg.cast::<SiftScopePoolC>();
        if p.borrow_source != source {
            return None;
        }
        off += sr.off;
        let i = next_pool_ref(p, off);
        if i == p.nrefs {
            return None;
        }
        let r = &*p.refs.add(i as usize);
        if off < r.off || len > r.off + r.len - off {
            return None;
        }
        Some(r.source.off + (off - r.off))
    }
}
pub unsafe fn sift_rs_f2a_scpool_append_section(
    p: *mut SiftScopePoolC,
    s: *const SiftScopeSectionC,
    off: u64,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        if len == 0 {
            return SiftStatus::Ok;
        }
        let sr = unsafe { &*s };
        if !sr.p.is_null() {
            if off > sr.len || len > sr.len - off {
                return set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope pool: byte range outside section",
                );
            }
            return unsafe {
                crate::status_of(
                    err,
                    sift_rs_f2a_scpool_append(
                        p,
                        (sr.p.add(off as usize).cast::<u8>()).cast::<u8>(),
                        len,
                    ),
                )
            };
        }
        let mut buf = [0u8; 8192];
        let mut at = 0u64;
        while at < len {
            let take = (buf.len() as u64).min(len - at);
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_f2a_bytes_read(s, off + at, take, buf.as_mut_ptr().cast()),
                )
            });
            crate::try_status!(unsafe {
                crate::status_of(err, sift_rs_f2a_scpool_append(p, buf.as_ptr().cast(), take))
            });
            at += take;
        }
        SiftStatus::Ok
    })
}
unsafe fn pool_read_owned(
    p: &mut SiftScopePoolC,
    off: u64,
    len: u64,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2a_phase_visit_pool(3);
        if p.spill.file.is_null() {
            ptr::copy_nonoverlapping(
                p.bytes.data.add(off as usize).cast::<u8>(),
                dst.cast::<u8>(),
                len as usize,
            );
            SiftStatus::Ok
        } else if p.spill.blk == 0 {
            if off != p.spill.disk_len {
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_spill_seek(&mut p.spill, off)
                ));
            }
            let st = sift_host_buffile_read_exact(
                p.spill.file.cast::<HostBufFile>(),
                dst.cast::<u8>(),
                len as usize,
                err,
            );
            if st.is_ok() {
                p.spill.disk_len = off + len;
            }
            st
        } else {
            crate::status_of(err, sift_f2a_spill_read(&mut p.spill, off, len, dst))
        }
    }
}
pub unsafe fn sift_rs_f2a_scpool_read(
    arg: *mut SiftScopePoolC,
    mut off: u64,
    mut len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let p = &mut *arg;
        let mut out = dst.cast::<u8>();
        let mut i = next_pool_ref(p, off);
        while len > 0 {
            let (take, st) = if i >= p.nrefs {
                let take = len;
                let owned_off = p.owned_len - (p.len - off);
                (take, pool_read_owned(p, owned_off, take, out.cast(), err))
            } else {
                let r = *p.refs.add(i as usize);
                if off < r.off {
                    let take = len.min(r.off - off);
                    let owned_off = r.owned_off - (r.off - off);
                    (take, pool_read_owned(p, owned_off, take, out.cast(), err))
                } else {
                    let take = len.min(r.off + r.len - off);
                    i += 1;
                    (
                        take,
                        crate::status_of(
                            err,
                            sift_f2a_sec_call_read(
                                &r.source,
                                r.source.off + (off - r.off),
                                take,
                                out.cast(),
                            ),
                        ),
                    )
                }
            };
            crate::try_status!(st);
            off += take;
            out = out.add(take as usize);
            len -= take;
        }
        SiftStatus::Ok
    })
}
pub(crate) unsafe fn sift_scpool_section(p: *const SiftScopePoolC) -> SiftScopeSectionC {
    let pr = unsafe { &*p };
    if !pr.spill.file.is_null() || pr.nrefs > 0 {
        SiftScopeSectionC {
            p: ptr::null(),
            len: pr.len,
            off: 0,
            read: sift_f2a_scpool_read_fn(),
            arg: p.cast_mut().cast(),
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
pub unsafe fn sift_rs_f2a_scpool_seal(p: *mut SiftScopePoolC) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let pr = &mut *p;
        if pr.spill.file.is_null() {
            return SiftStatus::Ok;
        }
        crate::try_status!(crate::status_of(err, sift_f2a_spill_seal(&mut pr.spill)));
        let disk_len = pr.spill.disk_len;
        if pr.spill.prefix.is_null()
            && disk_len > 0
            && disk_len <= u64::from(pr.spill.blk) * u64::from(pr.spill.nslots.max(2))
            && pool_budget_charge(pr, pr.shared_held + disk_len)
        {
            let pref = palloc_in(pr.spill.mcxt, disk_len as usize, false).cast::<c_char>();
            let st = crate::status_of(err, sift_f2a_spill_seek(&mut pr.spill, 0));
            if !st.is_ok() {
                pfree(pref);
                return st;
            }
            let st = sift_host_buffile_read_exact(
                pr.spill.file.cast::<HostBufFile>(),
                pref.cast::<u8>(),
                disk_len as usize,
                err,
            );
            if !st.is_ok() {
                pfree(pref);
                return st;
            }
            pr.spill.prefix = pref;
            pr.spill.prefix_cap = disk_len;
            pr.spill.owns_prefix = true;
        }
        SiftStatus::Ok
    })
}
fn pool_free(p: &mut SiftScopePoolC) {
    unsafe {
        pool_budget_release(p);
        if !p.bytes.data.is_null() {
            pfree(p.bytes.data);
            p.bytes = StringInfoDataC::default();
        }
        sift_f2a_spill_free(&mut p.spill);
        if !p.refs.is_null() {
            pfree(p.refs);
        }
    }
    p.refs = ptr::null_mut();
    p.nrefs = 0;
    p.cap_refs = 0;
    p.len = 0;
    p.owned_len = 0;
}
pub unsafe extern "C" fn sift_scpool_close(p: *mut SiftScopePoolC) {
    unsafe {
        let pr = &mut *p;
        sift_f2a_buffile_close_slot(&mut pr.spill.file);
        pool_free(pr);
    }
}
pub(crate) unsafe fn sift_scpool_close_unwind(pr: &mut SiftScopePoolC) {
    unsafe {
        sift_f2a_buffile_close_unwind_slot(&mut pr.spill.file);
        pool_free(pr);
    }
}
pub unsafe fn sift_rs_f2a_scope_sections_equal(
    a: *const SiftScopeSectionC,
    b: *const SiftScopeSectionC,
    eq_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (ar, br) = (&*a, &*b);
        if ar.len != br.len || ar.len == 0 {
            *eq_out = ar.len == br.len;
            return SiftStatus::Ok;
        }
        let (oa, pa) =
            sift_pg_base::try_status!(value, crate::f2::cube::bytes_view(a, 0, ar.len, err));
        let (mut ob, mut pb) = (ptr::null_mut(), ptr::null());
        let st = crate::status_of(err, sift_f2a_bytes_view(b, 0, br.len, &mut ob, &mut pb));
        if !st.is_ok() {
            pfree(oa);
            return st;
        }
        let eq = core::slice::from_raw_parts(pa.cast::<u8>(), ar.len as usize)
            == core::slice::from_raw_parts(pb.cast::<u8>(), br.len as usize);
        pfree(oa);
        pfree(ob);
        *eq_out = eq;
        SiftStatus::Ok
    })
}
/* ---- Bounded external merge sort (SiftScopeSort) ---- */
pub(crate) unsafe fn sift_scsort_init(
    s: *mut SiftScopeSortC,
    cx: *mut HostMemCtx,
    budget: *mut SiftScopePoolBudgetC,
    size: u32,
    cmp: Option<crate::f2::cube::abi::SiftSortCmpFn>,
    unique: bool,
) {
    unsafe {
        let blim = (*budget).limit;
        let max_bytes = (blim / 16).clamp(BLCKSZ as u64, 16 * (BLCKSZ as u64));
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
unsafe fn sort_pool(s: &mut SiftScopeSortC, idx: usize) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let lim = (*s.budget).limit;
        let p = &mut s.pool[idx] as *mut SiftScopePoolC;
        let st = crate::status_of(
            err,
            sift_rs_f2a_scpool_init_blk(p, s.cx, lim, BLCKSZ as u32, 2),
        );
        if st.is_ok() {
            sift_scpool_attach_budget(p, s.budget);
        }
        st
    })
}
fn sort_batch(s: &mut SiftScopeSortC) {
    unsafe {
        sift_f2a_phase_visit_pool(4);
        let (n, sz) = (s.n as usize, s.size as usize);
        if n <= 1 {
            return;
        }
        let Some(cmp_fn) = s.cmp else {
            return;
        };
        let mut order: Vec<usize> = (0..n).collect();
        sift_host::sort::sort_unstable_by(&mut order[..], &mut |&a, &b| {
            let c = cmp_fn(
                s.items.add(a * sz).cast::<c_void>(),
                s.items.add(b * sz).cast::<c_void>(),
            );
            c.cmp(&0)
        });
        let mut sorted = vec![0u8; n * sz];
        for (dst_i, &src_i) in order.iter().enumerate() {
            ptr::copy_nonoverlapping(
                s.items.add(src_i * sz).cast::<u8>(),
                sorted.as_mut_ptr().add(dst_i * sz),
                sz,
            );
        }
        if !s.unique {
            ptr::copy_nonoverlapping(sorted.as_ptr(), s.items.cast::<u8>(), n * sz);
            return;
        }
        let mut out = 0usize;
        for i in 0..n {
            let cur = sorted.as_ptr().add(i * sz);
            let dup = out > 0 && { cmp_fn(s.items.add((out - 1) * sz).cast(), cur.cast()) == 0 };
            if dup {
                continue;
            }
            ptr::copy_nonoverlapping(cur, s.items.add(out * sz).cast::<u8>(), sz);
            out += 1;
        }
        s.n = out as u32;
    }
}
unsafe fn sort_flush(s: &mut SiftScopeSortC) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let len = u64::from(s.n) * u64::from(s.size);
        let was_zero = s.runs == 0;
        s.runs += 1;
        if was_zero {
            crate::try_status!(crate::status_of(err, sort_pool(s, 0)));
        }
        let p = &mut s.pool[0] as *mut SiftScopePoolC;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scpool_append(p, ptr::from_ref(&len).cast(), size_of::<u64>() as u64)
        ));
        let st = crate::status_of(err, sift_rs_f2a_scpool_append(p, s.items.cast(), len));
        if st.is_ok() {
            s.n = 0;
        }
        st
    })
}
fn sort_grow(s: &mut SiftScopeSortC) -> bool {
    unsafe {
        sift_f2a_phase_visit_pool(5);
        let (delta, budget) = (u64::from(s.cap) * u64::from(s.size), &*s.budget);
        if s.cap * 2 > s.max_cap || pool_budget_live(budget) + delta > budget.limit {
            return false;
        }
        s.items = repalloc_or_alloc(s.items.cast(), (s.cap as usize) * 2 * (s.size as usize))
            .cast::<c_char>();
        s.cap *= 2;
        true
    }
}
pub unsafe fn sift_rs_f2a_scsort_put(
    s: *mut SiftScopeSortC,
    record: *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sr = {
            sift_f2a_phase_visit_pool(6);
            &mut *s
        };
        let sz = sr.size as usize;
        if sr.items.is_null() {
            sr.items = palloc_in(sr.cx, sz * (sr.cap as usize), false).cast::<c_char>();
        }
        if sr.n == sr.cap {
            sort_batch(sr);
            if sr.n >= sr.cap / 2 && !sort_grow(sr) {
                sort_flush(sr)?;
            }
        }
        ptr::copy_nonoverlapping(
            record.cast::<u8>(),
            sr.items.add((sr.n as usize) * sz).cast::<u8>(),
            sz,
        );
        sr.n += 1;
        Ok(())
    }
}
unsafe fn sort_merge(s: &mut SiftScopeSortC, err: *mut SiftErrBuf) -> SiftStatus {
    sift_f2a_phase_visit_pool(7);
    let active = s.active as usize;
    let next = 1 - active;
    crate::try_status!(unsafe {
        crate::status_of(err, sift_rs_f2a_scpool_seal(&mut s.pool[active]))
    });
    crate::try_status!(unsafe { crate::status_of(err, sort_pool(s, next)) });
    let Some(cmp_fn) = s.cmp else {
        return SiftStatus::Ok;
    };
    let sz = u64::from(s.size);
    let src_ptr = &mut s.pool[active] as *mut SiftScopePoolC;
    let dst_ptr = &mut s.pool[next] as *mut SiftScopePoolC;
    let src_len = unsafe { (*src_ptr).len };
    let mut pos = 0u64;
    let head0 = s.items;
    let head1 = unsafe { s.items.add(s.size as usize) };
    let heads = [head0, head1];
    while pos < src_len {
        let mut at = [0u64; 2];
        let mut end = [0u64; 2];
        let mut total = 0u64;
        for i in 0..2 {
            let mut len = 0u64;
            if pos < src_len {
                crate::try_status!(unsafe {
                    crate::status_of(
                        err,
                        crate::f2::cube::pool_read_into(src_ptr.cast(), pos, &mut len),
                    )
                });
                pos += size_of::<u64>() as u64;
                if len > 0 {
                    crate::try_status!(unsafe {
                        crate::status_of(
                            err,
                            sift_rs_f2a_scpool_read(src_ptr, pos, sz, heads[i].cast()),
                        )
                    });
                }
            }
            at[i] = pos;
            pos += len;
            end[i] = pos;
            total += len;
        }
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                sift_rs_f2a_scpool_append(
                    dst_ptr,
                    ptr::from_ref(&total).cast(),
                    size_of::<u64>() as u64,
                ),
            )
        });
        while at[0] < end[0] || at[1] < end[1] {
            let i = usize::from(
                at[0] == end[0]
                    || (at[1] < end[1] && {
                        unsafe { cmp_fn(heads[0].cast(), heads[1].cast()) > 0 }
                    }),
            );
            crate::try_status!(unsafe { sift_host_check_interrupts(err) });
            crate::try_status!(unsafe {
                crate::status_of(err, sift_rs_f2a_scpool_append(dst_ptr, heads[i].cast(), sz))
            });
            at[i] += sz;
            if at[i] < end[i] {
                crate::try_status!(unsafe {
                    crate::status_of(
                        err,
                        sift_rs_f2a_scpool_read(src_ptr, at[i], sz, heads[i].cast()),
                    )
                });
            }
        }
    }
    unsafe { sift_scpool_close(src_ptr) };
    s.active = next as u32;
    s.runs = s.runs.div_ceil(2);
    SiftStatus::Ok
}
pub unsafe fn sift_rs_f2a_scsort_finish(
    s: *mut SiftScopeSortC,
    sec_out: *mut SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sr = {
            sift_f2a_phase_visit_pool(8);
            &mut *s
        };
        if sr.n > 0 {
            sort_batch(sr);
        }
        if sr.runs == 0 {
            *sec_out = SiftScopeSectionC {
                p: sr.items,
                len: u64::from(sr.n) * u64::from(sr.size),
                off: 0,
                read: ptr::null(),
                arg: ptr::null_mut(),
            };
            return Ok(());
        }
        sort_flush(sr)?;
        while sr.runs > 1 {
            crate::call_host_ptr(|err| sort_merge(sr, err))?;
        }
        let active = sr.active as usize;
        let p = &mut sr.pool[active] as *mut SiftScopePoolC;
        sift_rs_f2a_scpool_seal(p)?;
        let mut sec = sift_scpool_section(p);
        if !sec.p.is_null() {
            sec.p = sec.p.add(size_of::<u64>());
        }
        sec.off += size_of::<u64>() as u64;
        sec.len -= size_of::<u64>() as u64;
        *sec_out = sec;
        Ok(())
    }
}
pub unsafe fn sift_scsort_close(s: *mut SiftScopeSortC) {
    unsafe {
        let sr = &mut *s;
        pfree(sr.items);
        if sr.runs > 0 {
            sift_scpool_close(&mut sr.pool[sr.active as usize]);
        }
    }
}
