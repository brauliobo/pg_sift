use super::*;

pub(super) unsafe fn read_sec_footer(
    sec: *const SiftScopeSectionC,
    rec_size: u32,
    nrec_out: &mut u32,
    recs_off_out: &mut u64,
    pool_out: &mut u64,
    off64_out: Option<&mut bool>,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *ok_out = false;
    // SAFETY: `sec` is valid.
    let slen = unsafe { (*sec).len };
    if slen < 16 {
        return SiftStatus::Ok;
    }
    let mut f = [0u32; 2];
    let mut pool = 0u64;
    // SAFETY: reads footer fields.
    crate::try_status!(unsafe {
        sift_f2a_bytes_read(
            sec.cast::<c_void>(),
            slen - 16,
            8,
            f.as_mut_ptr().cast::<c_void>(),
            err,
        )
    });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        sift_f2a_bytes_read(
            sec.cast::<c_void>(),
            slen - 8,
            8,
            ptr::from_mut(&mut pool).cast::<c_void>(),
            err,
        )
    });
    let is_off64 = (f[1] & SIFT_SEC_FOOTER_OFF64) != 0;
    let extra = if is_off64 { u64::from(f[0]) * 4 } else { 0 };
    let rbytes = u64::from(f[0]) * u64::from(rec_size);
    if rbytes > slen - 16 || extra > slen - 16 - rbytes || pool > slen - 16 - extra - rbytes {
        return SiftStatus::Ok;
    }
    *nrec_out = f[0];
    *recs_off_out = slen - 16 - extra - rbytes;
    *pool_out = pool;
    if let Some(o64) = off64_out {
        *o64 = is_off64;
    }
    *ok_out = true;
    SiftStatus::Ok
}

unsafe fn sec_key_bound(
    sec: *const SiftScopeSectionC,
    recs_off: u64,
    mut lo: u32,
    nrec: u32,
    rec_size: u32,
    key_ord: u32,
    upper: bool,
    pos_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut hi = nrec;
    let rsz = u64::from(rec_size);
    let read_ko = |idx: u32| -> Result<u32, SiftStatus> {
        // SAFETY: reads leading key_ord u32 at `idx`.
        unsafe {
            crate::f2a_cube_ffi::read_pod(
                sec.cast::<c_void>(),
                recs_off + u64::from(idx) * rsz,
                err,
            )
        }
    };
    if lo < nrec {
        let ko = match read_ko(lo) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if (!upper && ko >= key_ord) || (upper && ko > key_ord) {
            *pos_out = lo;
            return SiftStatus::Ok;
        }
        if upper && ko == key_ord {
            let mut p = lo + 1;
            while p < nrec && p - lo < 8 {
                let ko = match read_ko(p) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if ko > key_ord {
                    *pos_out = p;
                    return SiftStatus::Ok;
                }
                p += 1;
            }
            lo = p;
        }
    }
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let ko = match read_ko(mid) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if ko < key_ord || (upper && ko == key_ord) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    *pos_out = lo;
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn patch_desc_section(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
    old_sec: *const SiftScopeSectionC,
    pat_sec: *const SiftScopeSectionC,
    snap: &SiftRefreshJobSnapC,
    rec_size: u32,
    is_year: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut old_nrec = 0u32;
    let mut pat_nrec = 0u32;
    let mut old_roff = 0u64;
    let mut old_pool = 0u64;
    let mut pat_roff = 0u64;
    let mut pat_pool = 0u64;
    let mut ok1 = false;
    let mut ok2 = false;
    // SAFETY: reads footers of old and patched descriptor sections.
    crate::try_status!(unsafe {
        read_sec_footer(
            old_sec,
            rec_size,
            &mut old_nrec,
            &mut old_roff,
            &mut old_pool,
            None,
            &mut ok1,
            err,
        )
    });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        read_sec_footer(
            pat_sec,
            rec_size,
            &mut pat_nrec,
            &mut pat_roff,
            &mut pat_pool,
            None,
            &mut ok2,
            err,
        )
    });
    if !ok1 || !ok2 {
        return set_err(
            err,
            SiftStatus::ErrCorruptOtherData,
            "corrupt scope object: malformed descriptor section footer",
        );
    }
    let mut s = 0u64;
    // SAFETY: begins section.
    crate::try_status!(unsafe { sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, &mut s, err) });
    let mut delta = 0u64;
    let mut pool = 0u64;
    // SAFETY: concatenates old and patched payload pools.
    crate::try_status!(unsafe {
        emit_concat_pool(
            out, s, old_sec, old_pool, pat_sec, pat_pool, &mut delta, &mut pool, err,
        )
    });
    let rsz = u64::from(rec_size);
    let mut new_nrec = 0u32;
    let mut cur = 0u32;
    let mut pi = 0u32;
    let stream_old_recs = |from: u32, count: u32, out_n: &mut u32| -> SiftStatus {
        if count == 0 {
            return SiftStatus::Ok;
        }
        // SAFETY: copies untouched descriptors.
        let st = unsafe {
            sift_rs_f2a_scope_stream_range(
                out,
                old_sec,
                old_roff + u64::from(from) * rsz,
                u64::from(count) * rsz,
                err,
            )
        };
        if st.is_ok() {
            *out_n += count;
        }
        st
    };
    for ip in 0..snap.nplans {
        // SAFETY: `ip < snap.nplans`.
        let ord = unsafe { (*snap.plans.add(ip as usize)).old_ord };
        let mut lo = 0u32;
        let mut hi = 0u32;
        // SAFETY: finds `[lo, hi)` for `ord` in `old_sec`.
        crate::try_status!(unsafe {
            sec_key_bound(
                old_sec, old_roff, cur, old_nrec, rec_size, ord, false, &mut lo, err,
            )
        });
        // SAFETY: finds upper bound `hi`.
        crate::try_status!(unsafe {
            sec_key_bound(
                old_sec, old_roff, lo, old_nrec, rec_size, ord, true, &mut hi, err,
            )
        });
        crate::try_status!(stream_old_recs(cur, lo.saturating_sub(cur), &mut new_nrec));
        while pi < pat_nrec {
            // SAFETY: peeks patched descriptor key ordinal.
            let ko: u32 = match unsafe {
                crate::f2a_cube_ffi::read_pod(
                    pat_sec.cast::<c_void>(),
                    pat_roff + u64::from(pi) * rsz,
                    err,
                )
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            if ko < ip {
                pi += 1;
                continue;
            }
            if ko > ip {
                break;
            }
            let st = if is_year {
                // SAFETY: reads, patches, and writes year cell.
                unsafe {
                    patch_copy_rec::<SiftScopeYearCellC>(
                        pat_sec,
                        pat_roff,
                        pi,
                        out,
                        |c| {
                            c.key_ord = ord;
                            c.cube_off += delta;
                        },
                        err,
                    )
                }
            } else {
                // SAFETY: reads, patches, and writes dayblock entry.
                unsafe {
                    patch_copy_rec::<SiftScopeDayBlockEntryC>(
                        pat_sec,
                        pat_roff,
                        pi,
                        out,
                        |e| {
                            e.key_ord = ord;
                            e.off += delta;
                        },
                        err,
                    )
                }
            };
            crate::try_status!(st);
            new_nrec += 1;
            pi += 1;
        }
        cur = hi;
    }
    crate::try_status!(stream_old_recs(
        cur,
        old_nrec.saturating_sub(cur),
        &mut new_nrec
    ));
    // SAFETY: writes footer and ends section.
    crate::try_status!(unsafe {
        crate::f2a_cube_ffi::write_sec_footer_st(out, new_nrec, 0, pool, err)
    });
    // SAFETY: ends section.
    unsafe { sift_emit_end_section(out, dir, nsec, s) };
    SiftStatus::Ok
}

unsafe fn patch_copy_rec<T: Default>(
    pat_sec: *const SiftScopeSectionC,
    pat_roff: u64,
    pi: u32,
    out: *mut SiftScopeWriteC,
    patch: impl FnOnce(&mut T),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sz = size_of::<T>() as u64;
    let mut rec = T::default();
    // SAFETY: reads descriptor `pi`.
    crate::try_status!(unsafe {
        crate::f2a_cube_ffi::read_pod_into(
            pat_sec.cast::<c_void>(),
            pat_roff + u64::from(pi) * sz,
            &mut rec,
            err,
        )
    });
    patch(&mut rec);
    // SAFETY: writes patched descriptor.
    unsafe { crate::f2a_cube_ffi::write_pod_st(out.cast::<c_void>(), &rec, err) }
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn begin_concat_sec(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
    a: *const SiftScopeSectionC,
    a_len: u64,
    b: *const SiftScopeSectionC,
    b_len: u64,
    start_out: &mut u64,
    delta_out: &mut u64,
    pool_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: begins section.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, start_out, err)
    });
    // SAFETY: concatenates both payload pools.
    unsafe {
        emit_concat_pool(
            out, *start_out, a, a_len, b, b_len, delta_out, pool_out, err,
        )
    }
}

pub(super) unsafe fn emit_concat_pool(
    out: *mut SiftScopeWriteC,
    sec_start: u64,
    a: *const SiftScopeSectionC,
    a_len: u64,
    b: *const SiftScopeSectionC,
    b_len: u64,
    delta_out: &mut u64,
    pool_out: &mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if a_len > 0 {
        // SAFETY: streams `a`.
        crate::try_status!(unsafe { sift_rs_f2a_scope_stream_range(out, a, 0, a_len, err) });
    }
    // SAFETY: pads output.
    crate::try_status!(unsafe { sift_f2a_scope_write_pad(out.cast::<c_void>(), err) });
    // SAFETY: computes delta.
    *delta_out = unsafe { (*out).len } - sec_start;
    if b_len > 0 {
        // SAFETY: streams `b`.
        crate::try_status!(unsafe { sift_rs_f2a_scope_stream_range(out, b, 0, b_len, err) });
    }
    // SAFETY: captures pool length and pads.
    *pool_out = unsafe { (*out).len } - sec_start;
    // SAFETY: pads output.
    unsafe { sift_f2a_scope_write_pad(out.cast::<c_void>(), err) }
}
