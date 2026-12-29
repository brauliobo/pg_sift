use super::*;
unsafe fn topk_ensure_loaded(b: &mut TopKBlocks, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    unsafe {
        if b.loaded {
            return Ok(true);
        }
        let mut cx = ptr::null_mut();
        let st = crate::status_of(
            err,
            sift_f2a_allocset_create(b.parent_cx, c"sift scope ring blocks".as_ptr(), &mut cx),
        );
        st.into_result()?;
        b.cx = cx;
        let ok = match topk_load_fences(b, err) {
            Ok(v) => v,
            Err(st) => {
                b.cx = ptr::null_mut();
                sift_f2a_mcxt_delete(cx);
                return Err(st);
            }
        };
        if !ok {
            b.cx = ptr::null_mut();
            sift_f2a_mcxt_delete(cx);
            return Ok(false);
        }
        if !b.meta.is_null() {
            let MetaTopkGet { mut topk, .. } = meta_topk_get(b.meta);
            let read_fn = sift_f2a_topk_read_blocks_fn();
            if topk.read == read_fn && topk.arg == ptr::from_mut(b).cast() {
                let raw_total = (*b.fences.add(b.count as usize)).raw_off;
                topk.len = raw_total;
                sift_f2a_meta_topk_set(b.meta, &topk, cx, b.disk.len, false);
            }
        }
        Ok(true)
    }
}
pub(crate) unsafe fn sift_rs_f2a_scope_topk_read_blocks(
    arg: *mut TopKBlocks,
    off: u64,
    len: u64,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let b = &mut *(arg);
        if !b.loaded {
            match topk_ensure_loaded(b, err) {
                Ok(true) => {}
                Ok(false) => {
                    return set_err(
                        err,
                        SiftStatus::ErrCorruptOtherData,
                        "invalid scope ring block fences",
                    );
                }
                Err(st) => return st,
            }
        }
        let (mut lo, mut hi) = (0u32, b.count);
        while lo + 1 < hi {
            let mid = lo + (hi - lo) / 2;
            if (*b.fences.add(mid as usize)).raw_off <= off {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        let (a, z) = (*b.fences.add(lo as usize), *b.fences.add(lo as usize + 1));
        let stored = (z.stored_off - a.stored_off) as u32;
        let raw = (z.raw_off - a.raw_off) as u32;
        if off + len > z.raw_off {
            return set_err(
                err,
                SiftStatus::ErrCorruptOtherData,
                "scope ring crosses its key block",
            );
        }
        if stored == raw {
            return crate::status_of(
                err,
                sift_f2a_bytes_read(
                    ptr::from_ref(&b.disk),
                    a.stored_off + off - a.raw_off,
                    len,
                    dst,
                ),
            );
        }
        let ptr_raw = sift_pg_base::try_status!(value, unpack_block(b, lo, stored, raw, err));
        if len > 0 {
            ptr::copy_nonoverlapping(
                ptr_raw.add((off - a.raw_off) as usize),
                dst.cast::<u8>(),
                len as usize,
            );
        }
        SiftStatus::Ok
    })
}
pub(super) struct MetaTopkGet {
    pub(super) topk: SiftScopeSectionC,
    pub(super) raw: *mut c_char,
    pub(super) packed: bool,
    pub(super) nkeys: u32,
    pub(super) ntr: u32,
}
pub(super) unsafe fn meta_topk_get(m: *const crate::cube::abi::SiftScopeMetaC) -> MetaTopkGet {
    let mut info = MetaTopkGet {
        topk: crate::f2::cube::empty_section(),
        raw: ptr::null_mut(),
        packed: false,
        nkeys: 0,
        ntr: 0,
    };
    unsafe {
        sift_f2a_meta_topk_get(
            m,
            &mut info.topk,
            &mut info.raw,
            &mut info.packed,
            &mut info.nkeys,
            &mut info.ntr,
        );
    }
    info
}
pub unsafe fn sift_rs_f2a_scope_topk_open_blocks(
    m: *mut crate::cube::abi::SiftScopeMetaC,
    wide: bool,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let MetaTopkGet {
            mut topk,
            packed: topk_packed,
            nkeys,
            ntr,
            ..
        } = meta_topk_get(m);
        let read_fn = sift_f2a_topk_read_blocks_fn();
        if topk.read == read_fn {
            let b = &mut *(topk.arg.cast::<TopKBlocks>());
            b.meta = m;
            let ok = sift_pg_base::try_status!(value, topk_ensure_loaded(b, err));
            if !ok {
                *ok_out = false;
                return SiftStatus::Ok;
            }
            topk.len = (*b.fences.add(b.count as usize)).raw_off;
            sift_f2a_meta_topk_set(m, &topk, b.cx, b.disk.len, false);
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let n = nkeys.div_ceil(SIFT_SCOPE_KEY_BLOCK);
        let cap = SIFT_SCOPE_KEY_BLOCK
            * ntr
            * SIFT_SCOPE_TOPK_CAP as u32
            * (size_of::<SiftScopeTopKEntryWideC>() as u32);
        let bytes = ((n as usize) + 1)
            * if wide {
                size_of::<SiftScopeTopKBlock64C>()
            } else {
                size_of::<SiftScopeTopKBlockC>()
            };
        if n < 2 || topk.len < bytes as u64 {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let b_ptr = palloc(size_of::<TopKBlocks>(), true).cast::<TopKBlocks>();
        let cur_cx = sift_host_current_mcxt();
        let b = &mut *b_ptr;
        b.disk = topk;
        b.parent_cx = cur_cx;
        b.meta = m;
        b.count = n;
        b.cap = cap;
        b.wide = wide;
        let stored = topk.len;
        let new_sec = SiftScopeSectionC {
            p: ptr::null(),
            len: stored,
            off: 0,
            read: read_fn,
            arg: b_ptr.cast(),
        };
        sift_f2a_meta_topk_set(m, &new_sec, ptr::null_mut(), stored, topk_packed);
        if topk_packed {
            *ok_out = true;
            return SiftStatus::Ok;
        }
        let ok = match topk_ensure_loaded(b, err) {
            Ok(v) => v,
            Err(st) => {
                {
                    pfree(b_ptr);
                    let mut cleared = new_sec;
                    cleared.read = ptr::null();
                    cleared.arg = ptr::null_mut();
                    sift_f2a_meta_topk_set(m, &cleared, ptr::null_mut(), stored, false);
                }
                return st;
            }
        };
        if !ok {
            {
                pfree(b_ptr);
                let mut cleared = new_sec;
                cleared.read = ptr::null();
                cleared.arg = ptr::null_mut();
                sift_f2a_meta_topk_set(m, &cleared, ptr::null_mut(), stored, false);
                *ok_out = false;
            }
            return SiftStatus::Ok;
        }
        *ok_out = true;
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_scope_topk_can_append(
    old: *const crate::cube::abi::SiftScopeMetaC,
    add_len: u64,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let MetaTopkGet {
            topk,
            raw: topk_raw,
            packed: topk_packed,
            ..
        } = meta_topk_get(old);
        if !topk_raw.is_null() {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let read_fn = sift_f2a_topk_read_blocks_fn();
        if topk.read != read_fn {
            *ok_out = !topk_packed;
            return SiftStatus::Ok;
        }
        let b = &mut *(topk.arg.cast::<TopKBlocks>());
        if !b.loaded {
            let ok = sift_pg_base::try_status!(value, topk_ensure_loaded(b, err));
            if !ok {
                *ok_out = false;
                return SiftStatus::Ok;
            }
        }
        if b.count == 0 {
            *ok_out = false;
            return SiftStatus::Ok;
        }
        let (prev, last) = (
            (*b.fences.add((b.count - 1) as usize)).raw_off,
            (*b.fences.add(b.count as usize)).raw_off,
        );
        *ok_out = (last - prev) + add_len <= u64::from(b.cap);
        SiftStatus::Ok
    })
}
unsafe fn topk_copy_all(
    sec: *const SiftScopeSectionC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    dst: *mut u8,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let sr = &*sec;
        if sr.len == 0 {
            return SiftStatus::Ok;
        }
        let read_fn = sift_f2a_topk_read_blocks_fn();
        if sr.read != read_fn {
            if !out.is_null() {
                return crate::status_of(err, sift_f2a_scope_stream_range(out, sec, 0, sr.len));
            }
            return crate::status_of(err, sift_f2a_bytes_read(sec, 0, sr.len, dst.cast()));
        }
        let b = &mut *(sr.arg.cast::<TopKBlocks>());
        if !b.loaded {
            match topk_ensure_loaded(b, err) {
                Ok(true) => {}
                Ok(false) => {
                    return set_err(
                        err,
                        SiftStatus::ErrCorruptOtherData,
                        "invalid scope ring block fences",
                    );
                }
                Err(st) => return st,
            }
        }
        for i in 0..b.count {
            let (off, next) = (
                (*b.fences.add(i as usize)).raw_off,
                (*b.fences.add(i as usize + 1)).raw_off,
            );
            let len = next - off;
            if len == 0 {
                continue;
            }
            crate::try_status!(if !out.is_null() {
                crate::status_of(err, sift_f2a_scope_stream_range(out, sec, off, len))
            } else {
                crate::status_of(
                    err,
                    sift_rs_f2a_scope_topk_read_blocks(
                        sr.arg.cast(),
                        off,
                        len,
                        (dst.add(off as usize).cast::<u8>()).cast::<u8>(),
                    ),
                )
            });
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_scope_topk_append_blocks(
    old: *const crate::cube::abi::SiftScopeMetaC,
    pat_topk: *const SiftScopeSectionC,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    flags_out: &mut u16,
    delta_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let MetaTopkGet { topk: old_topk, .. } = meta_topk_get(old);
        let read_fn = sift_f2a_topk_read_blocks_fn();
        if old_topk.read != read_fn {
            *delta_out = old_topk.len;
            *flags_out = 0;
            if old_topk.len > 0 {
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_scope_stream_range(out, ptr::from_ref(&old_topk), 0, old_topk.len)
                ));
            }
            return crate::status_of(err, topk_copy_all(pat_topk, out, ptr::null_mut()));
        }
        let (b, pat) = (&mut *(old_topk.arg.cast::<TopKBlocks>()), &*pat_topk);
        let n = b.count;
        let (la, lz) = (*b.fences.add((n - 1) as usize), *b.fences.add(n as usize));
        let (last_raw, last_stored) = (lz.raw_off - la.raw_off, lz.stored_off - la.stored_off);
        let new_raw = last_raw + pat.len;
        *delta_out = lz.raw_off;
        if pat.len == 0 {
            let st = crate::status_of(
                err,
                sift_f2a_scope_stream_range(out, ptr::from_ref(&b.disk), 0, b.disk.len),
            );
            if st.is_ok() {
                *flags_out = if b.wide {
                    SIFT_SEC_TOPK_BLOCKS64 as u16
                } else {
                    SIFT_SEC_TOPK_BLOCKS as u16
                };
            }
            return st;
        }
        if la.stored_off > 0 {
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_scope_stream_range(out, ptr::from_ref(&b.disk), 0, la.stored_off)
            ));
        }
        let mut raw = vec![0u8; new_raw as usize];
        if last_raw > 0 {
            if last_stored == last_raw {
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_bytes_read(
                        ptr::from_ref(&b.disk),
                        la.stored_off,
                        last_raw,
                        raw.as_mut_ptr().cast()
                    )
                ));
            } else {
                let p = sift_pg_base::try_status!(
                    value,
                    unpack_block(b, n - 1, last_stored as u32, last_raw as u32, err)
                );
                ptr::copy_nonoverlapping(p, raw.as_mut_ptr(), last_raw as usize);
            }
        }
        crate::try_status!(crate::status_of(
            err,
            topk_copy_all(
                pat_topk,
                ptr::null_mut(),
                raw.as_mut_ptr().add(last_raw as usize)
            )
        ));
        let have_lz4 = sift_host_colz_available(SIFT_CC_ALG_LZ4);
        let comp = if last_stored < last_raw && new_raw > 0 && have_lz4 {
            lz4_try_compress(&raw).filter(|c| new_raw <= (c.len() as u64).saturating_mul(255))
        } else {
            None
        };
        let (write_bytes, new_stored) = match &comp {
            Some(c) => (c.as_slice(), c.len() as u64),
            None => (raw.as_slice(), new_raw),
        };
        crate::try_status!(crate::status_of(
            err,
            crate::f2::cube::write_bytes_st(out, write_bytes)
        ));
        let mut fences = vec![SiftScopeTopKBlock64C::default(); n as usize + 1];
        ptr::copy_nonoverlapping(b.fences, fences.as_mut_ptr(), n as usize);
        fences[n as usize] = SiftScopeTopKBlock64C {
            raw_off: lz.raw_off + pat.len,
            stored_off: la.stored_off + new_stored,
        };
        let mut flags_u32 = 0u32;
        let st = crate::status_of(err, write_topk_fences_dir(out, &fences, &mut flags_u32));
        if st.is_ok() {
            *flags_out = flags_u32 as u16;
        }
        st
    })
}
pub(super) unsafe fn write_topk_fences_dir(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    fences: &[SiftScopeTopKBlock64C],
    flags_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let end_f = fences.last().copied().unwrap_or_default();
        let (st, flag) =
            if end_f.raw_off <= u64::from(u32::MAX) && end_f.stored_off <= u64::from(u32::MAX) {
                let small: Vec<SiftScopeTopKBlockC> = fences
                    .iter()
                    .map(|f| SiftScopeTopKBlockC {
                        raw_off: f.raw_off as u32,
                        stored_off: f.stored_off as u32,
                    })
                    .collect();
                let st = crate::status_of(
                    err,
                    sift_f2a_scope_write(
                        out,
                        small.as_ptr().cast(),
                        (small.len() * size_of::<SiftScopeTopKBlockC>()) as u64,
                    ),
                );
                (st, SIFT_SEC_TOPK_BLOCKS)
            } else {
                let st = crate::status_of(
                    err,
                    sift_f2a_scope_write(
                        out,
                        fences.as_ptr().cast(),
                        core::mem::size_of_val(fences) as u64,
                    ),
                );
                (st, SIFT_SEC_TOPK_BLOCKS64)
            };
        if st.is_ok() {
            *flags_out = flag;
        }
        st
    })
}
