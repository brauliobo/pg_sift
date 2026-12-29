use super::*;
pub(super) struct ReadSecFooterArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(super) sec: *const SiftScopeSectionC,
    pub(super) rec_size: u32,
    pub(super) nrec_out: &'a0 mut u32,
    pub(super) recs_off_out: &'a1 mut u64,
    pub(super) pool_out: &'a2 mut u64,
    pub(super) off64_out: Option<&'a3 mut bool>,
    pub(super) ok_out: &'a4 mut bool,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn read_sec_footer(
    ReadSecFooterArgs {
        sec,
        rec_size,
        nrec_out,
        recs_off_out,
        pool_out,
        off64_out,
        ok_out,
        err,
    }: ReadSecFooterArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    *ok_out = false;
    let slen = unsafe { (*sec).len };
    if slen < 16 {
        return SiftStatus::Ok;
    }
    let mut f = [0u32; 2];
    let mut pool = 0u64;
    crate::try_status!(unsafe {
        sift_f2a_bytes_read(sec, slen - 16, 8, f.as_mut_ptr().cast(), err)
    });
    crate::try_status!(unsafe {
        sift_f2a_bytes_read(sec, slen - 8, 8, ptr::from_mut(&mut pool).cast(), err)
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
struct SecKeyBoundArgs<'a0> {
    sec: *const SiftScopeSectionC,
    recs_off: u64,
    lo: u32,
    nrec: u32,
    rec_size: u32,
    key_ord: u32,
    upper: bool,
    pos_out: &'a0 mut u32,
    err: *mut SiftErrBuf,
}
unsafe fn sec_key_bound(
    SecKeyBoundArgs {
        sec,
        recs_off,
        mut lo,
        nrec,
        rec_size,
        key_ord,
        upper,
        pos_out,
        err,
    }: SecKeyBoundArgs<'_>,
) -> SiftStatus {
    let (mut hi, rsz) = (nrec, u64::from(rec_size));
    let read_ko = |idx: u32| -> Result<u32, SiftStatus> {
        unsafe { crate::f2::cube::read_pod(sec, recs_off + u64::from(idx) * rsz, err) }
    };
    if lo < nrec {
        let ko = sift_pg_base::try_status!(value, read_ko(lo));
        if (!upper && ko >= key_ord) || (upper && ko > key_ord) {
            *pos_out = lo;
            return SiftStatus::Ok;
        }
        if upper && ko == key_ord {
            let mut p = lo + 1;
            while p < nrec && p - lo < 8 {
                let ko = sift_pg_base::try_status!(value, read_ko(p));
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
        let ko = sift_pg_base::try_status!(value, read_ko(mid));
        if ko < key_ord || (upper && ko == key_ord) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    *pos_out = lo;
    SiftStatus::Ok
}
pub(super) struct PatchDescSectionArgs<'a0, 'a1> {
    pub(super) out: *mut SiftScopeWriteC,
    pub(super) dir: *mut SiftScopeSecEntryC,
    pub(super) nsec: &'a0 mut u32,
    pub(super) tag: u16,
    pub(super) old_sec: *const SiftScopeSectionC,
    pub(super) pat_sec: *const SiftScopeSectionC,
    pub(super) snap: &'a1 SiftRefreshJobSnapC,
    pub(super) rec_size: u32,
    pub(super) is_year: bool,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn patch_desc_section(
    PatchDescSectionArgs {
        out,
        dir,
        nsec,
        tag,
        old_sec,
        pat_sec,
        snap,
        rec_size,
        is_year,
        err,
    }: PatchDescSectionArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let (mut old_nrec, mut pat_nrec, mut old_roff, mut old_pool) = (0u32, 0u32, 0u64, 0u64);
        let (mut pat_roff, mut pat_pool, mut ok1, mut ok2) = (0u64, 0u64, false, false);
        crate::try_status!(read_sec_footer(ReadSecFooterArgs {
            sec: old_sec,
            rec_size,
            nrec_out: &mut old_nrec,
            recs_off_out: &mut old_roff,
            pool_out: &mut old_pool,
            off64_out: None,
            ok_out: &mut ok1,
            err
        }));
        crate::try_status!(read_sec_footer(ReadSecFooterArgs {
            sec: pat_sec,
            rec_size,
            nrec_out: &mut pat_nrec,
            recs_off_out: &mut pat_roff,
            pool_out: &mut pat_pool,
            off64_out: None,
            ok_out: &mut ok2,
            err
        }));
        if !ok1 || !ok2 {
            return set_err(
                err,
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: malformed descriptor section footer",
            );
        }
        let mut s = 0u64;
        crate::try_status!(sift_rs_f2a_emit_begin_section(
            out, dir, nsec, tag, &mut s, err
        ));
        let (mut delta, mut pool) = (0u64, 0u64);
        crate::try_status!(emit_concat_pool(EmitConcatPoolArgs {
            out,
            sec_start: s,
            a: old_sec,
            a_len: old_pool,
            b: pat_sec,
            b_len: pat_pool,
            delta_out: &mut delta,
            pool_out: &mut pool,
            err
        }));
        let rsz = u64::from(rec_size);
        let (mut new_nrec, mut cur, mut pi) = (0u32, 0u32, 0u32);
        let stream_old_recs = |from: u32, count: u32, out_n: &mut u32| -> SiftStatus {
            if count == 0 {
                return SiftStatus::Ok;
            }
            let st = sift_rs_f2a_scope_stream_range(
                out,
                old_sec,
                old_roff + u64::from(from) * rsz,
                u64::from(count) * rsz,
                err,
            );
            if st.is_ok() {
                *out_n += count;
            }
            st
        };
        for ip in 0..snap.nplans {
            let ord = (*snap.plans.add(ip as usize)).old_ord;
            let (mut lo, mut hi) = (0u32, 0u32);
            crate::try_status!(sec_key_bound(SecKeyBoundArgs {
                sec: old_sec,
                recs_off: old_roff,
                lo: cur,
                nrec: old_nrec,
                rec_size,
                key_ord: ord,
                upper: false,
                pos_out: &mut lo,
                err
            }));
            crate::try_status!(sec_key_bound(SecKeyBoundArgs {
                sec: old_sec,
                recs_off: old_roff,
                lo,
                nrec: old_nrec,
                rec_size,
                key_ord: ord,
                upper: true,
                pos_out: &mut hi,
                err
            }));
            crate::try_status!(stream_old_recs(cur, lo.saturating_sub(cur), &mut new_nrec));
            while pi < pat_nrec {
                let ko: u32 =
                    match crate::f2::cube::read_pod(pat_sec, pat_roff + u64::from(pi) * rsz, err) {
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
                } else {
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
        crate::try_status!(crate::f2::cube::write_sec_footer_st(
            out, new_nrec, 0, pool, err
        ));
        sift_emit_end_section(out, dir, nsec, s);
        SiftStatus::Ok
    }
}
unsafe fn patch_copy_rec<T: Default>(
    pat_sec: *const SiftScopeSectionC,
    pat_roff: u64,
    pi: u32,
    out: *mut SiftScopeWriteC,
    patch: impl FnOnce(&mut T),
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sz = size_of::<T>() as u64;
        let mut rec = T::default();
        crate::try_status!(crate::f2::cube::read_pod_into(
            pat_sec,
            pat_roff + u64::from(pi) * sz,
            &mut rec,
            err
        ));
        patch(&mut rec);
        crate::f2::cube::write_pod_st(out, &rec, err)
    }
}
pub(super) struct BeginConcatSecArgs<'a0, 'a1, 'a2, 'a3> {
    pub(super) out: *mut SiftScopeWriteC,
    pub(super) dir: *mut SiftScopeSecEntryC,
    pub(super) nsec: &'a0 mut u32,
    pub(super) tag: u16,
    pub(super) a: *const SiftScopeSectionC,
    pub(super) a_len: u64,
    pub(super) b: *const SiftScopeSectionC,
    pub(super) b_len: u64,
    pub(super) start_out: &'a1 mut u64,
    pub(super) delta_out: &'a2 mut u64,
    pub(super) pool_out: &'a3 mut u64,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn begin_concat_sec(
    BeginConcatSecArgs {
        out,
        dir,
        nsec,
        tag,
        a,
        a_len,
        b,
        b_len,
        start_out,
        delta_out,
        pool_out,
        err,
    }: BeginConcatSecArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        crate::try_status!(sift_rs_f2a_emit_begin_section(
            out, dir, nsec, tag, start_out, err
        ));
        emit_concat_pool(EmitConcatPoolArgs {
            out,
            sec_start: *start_out,
            a,
            a_len,
            b,
            b_len,
            delta_out,
            pool_out,
            err,
        })
    }
}
pub(super) unsafe fn build_patched_pcontrib_pool(
    old: *const SiftScopeMetaC,
    pat_sec: *const SiftScopeSectionC,
    snap: &SiftRefreshJobSnapC,
    pc_pool: *mut SiftScopePoolC,
    out_sec: &mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out_sec = crate::f2::cube::empty_section();
        let oldr = &*old;
        let (mut old_blob_len, mut old_dir_off, mut old_nentries) = (0u64, 0u64, 0u32);
        if oldr.key_part_route.len > 0 {
            let (mut rhdr, mut rok) = (ScopeKeyPartRouteHdrC::default(), false);
            crate::try_status!(sift_rs_f2a_v3_route_read_hdr(old, &mut rhdr, &mut rok, err));
            if rok && rhdr.nentries > 0 {
                old_blob_len = rhdr.payload_bytes;
                old_dir_off = rhdr.entries_off;
                old_nentries = rhdr.nentries;
            }
        }
        let (mut pat_blob_len, mut pat_dir_off, mut pat_nentries) = (0u64, 0u64, 0u32);
        if !pat_sec.is_null() && (*pat_sec).len > 0 {
            let (mut phdr, mut pok) = (SiftScopePartContribHdrC::default(), false);
            crate::try_status!(sift_rs_f2a_pcontrib_read_hdr(
                pat_sec, &mut phdr, &mut pok, err
            ));
            if pok && phdr.nentries > 0 {
                pat_blob_len = phdr.dir_off;
                pat_dir_off = phdr.dir_off;
                pat_nentries = phdr.nentries;
            }
        }
        if old_nentries == 0 && pat_nentries == 0 {
            return SiftStatus::Ok;
        }
        let append_or_borrow = |sec: *const SiftScopeSectionC, off: u64, len: u64| -> SiftStatus {
            if len == 0 {
                return SiftStatus::Ok;
            }
            let mut borrowed = false;
            crate::try_status!(sift_rs_f2a_scpool_borrow(
                pc_pool,
                sec,
                off,
                len,
                &mut borrowed,
                err,
            ));
            if borrowed {
                SiftStatus::Ok
            } else {
                sift_rs_f2a_scpool_append_section(pc_pool, sec, off, len, err)
            }
        };
        crate::try_status!(append_or_borrow(&oldr.part_cubes, 0, old_blob_len));
        let pc_delta = (*pc_pool).len;
        crate::try_status!(append_or_borrow(pat_sec, 0, pat_blob_len));
        let dir_off = (*pc_pool).len;
        let esz = size_of::<SiftScopePartContribEntryC>() as u64;
        let (mut out_n, mut cur, mut pi) = (0u32, 0u32, 0u32);
        let append_old_entries = |from: u32, count: u32, out_n: &mut u32| -> SiftStatus {
            if count == 0 {
                return SiftStatus::Ok;
            }
            let st = append_or_borrow(
                &oldr.key_part_route,
                old_dir_off + u64::from(from) * esz,
                u64::from(count) * esz,
            );
            if st.is_ok() {
                *out_n += count;
            }
            st
        };
        for ip in 0..snap.nplans {
            let ord = (*snap.plans.add(ip as usize)).old_ord;
            if old_nentries > 0 {
                let (mut lo, mut hi) = (0u32, 0u32);
                crate::try_status!(sec_key_bound(SecKeyBoundArgs {
                    sec: &oldr.key_part_route,
                    recs_off: old_dir_off,
                    lo: cur,
                    nrec: old_nentries,
                    rec_size: esz as u32,
                    key_ord: ord,
                    upper: false,
                    pos_out: &mut lo,
                    err,
                }));
                crate::try_status!(sec_key_bound(SecKeyBoundArgs {
                    sec: &oldr.key_part_route,
                    recs_off: old_dir_off,
                    lo,
                    nrec: old_nentries,
                    rec_size: esz as u32,
                    key_ord: ord,
                    upper: true,
                    pos_out: &mut hi,
                    err,
                }));
                crate::try_status!(append_old_entries(
                    cur,
                    lo.saturating_sub(cur),
                    &mut out_n
                ));
                cur = hi;
            }
            while pi < pat_nentries {
                let mut pe: SiftScopePartContribEntryC = match crate::f2::cube::read_pod(
                    pat_sec,
                    pat_dir_off + u64::from(pi) * esz,
                    err,
                ) {
                    Ok(v) => v,
                    Err(st) => return st,
                };
                if pe.key_ord < ord {
                    pi += 1;
                    continue;
                }
                if pe.key_ord > ord {
                    break;
                }
                pe.cube_off += pc_delta;
                crate::try_status!(sift_rs_f2a_scpool_append(
                    pc_pool,
                    ptr::from_ref(&pe).cast(),
                    esz,
                    err,
                ));
                out_n += 1;
                pi += 1;
            }
        }
        crate::try_status!(append_old_entries(
            cur,
            old_nentries.saturating_sub(cur),
            &mut out_n
        ));
        if out_n > 0 {
            let hdr = SiftScopePartContribHdrC {
                magic: SIFT_PART_CONTRIB_MAGIC,
                nentries: out_n,
                dir_off,
            };
            crate::try_status!(sift_rs_f2a_scpool_append(
                pc_pool,
                ptr::from_ref(&hdr).cast(),
                size_of::<SiftScopePartContribHdrC>() as u64,
                err,
            ));
            crate::try_status!(sift_rs_f2a_scpool_seal(pc_pool, err));
            *out_sec = sift_scpool_section(pc_pool);
        }
        SiftStatus::Ok
    }
}
pub(super) struct EmitConcatPoolArgs<'a0, 'a1> {
    pub(super) out: *mut SiftScopeWriteC,
    pub(super) sec_start: u64,
    pub(super) a: *const SiftScopeSectionC,
    pub(super) a_len: u64,
    pub(super) b: *const SiftScopeSectionC,
    pub(super) b_len: u64,
    pub(super) delta_out: &'a0 mut u64,
    pub(super) pool_out: &'a1 mut u64,
    pub(super) err: *mut SiftErrBuf,
}
pub(super) unsafe fn emit_concat_pool(
    EmitConcatPoolArgs {
        out,
        sec_start,
        a,
        a_len,
        b,
        b_len,
        delta_out,
        pool_out,
        err,
    }: EmitConcatPoolArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        if a_len > 0 {
            crate::try_status!(sift_rs_f2a_scope_stream_range(out, a, 0, a_len, err));
        }
        crate::try_status!(sift_f2a_scope_write_pad(out, err));
        *delta_out = (*out).len - sec_start;
        if b_len > 0 {
            crate::try_status!(sift_rs_f2a_scope_stream_range(out, b, 0, b_len, err));
        }
        *pool_out = (*out).len - sec_start;
        sift_f2a_scope_write_pad(out, err)
    }
}
