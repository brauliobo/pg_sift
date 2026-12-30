use super::*;
pub unsafe fn sift_rs_f2a_mmap_write(
    a: *mut SiftMonthMapAccC,
    ngranules: u32,
    remap: *const SiftScopeSectionC,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ar = &mut *a;
        if ar.n > u32::from(u16::MAX) {
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                "scope monthmap month count exceeds limit",
                "Narrow the timestamp range per scope key.",
            ));
        }
        if ar.unsorted && ar.n > 1 {
            let sl = sift_pg_base::guard::opt_slice_mut(ar.e, ar.n as usize);
            sift_host::sort::sort_unstable_by_key(&mut sl[..], |e| e.month_id);
            ar.unsorted = false;
        }
        let h = SiftScopeMonthMapHeaderC {
            ngranules,
            nmonths: ar.n as u16,
            pad: 0,
        };
        let n = ar.n as usize;
        let bitset_bytes = ngranules.div_ceil(8) as usize;
        let mut buckets = vec![SiftScopeMonthBucketC::default(); n];
        let mut payload = Vec::new();
        let mut data =
            (size_of::<SiftScopeMonthMapHeaderC>() + n * size_of::<SiftScopeMonthBucketC>()) as u64;
        for i in 0..n {
            let e = &mut sift_pg_base::guard::opt_slice_mut(ar.e, ar.n as usize)[n - 1 - i];
            if !remap.is_null() && e.n > 0 {
                let ords = sift_pg_base::guard::opt_slice_mut(e.ord, e.n as usize);
                for o in ords.iter_mut() {
                    *o = remap_arrival(remap, *o)?;
                }
                ords.sort_unstable();
            }
            if data > u64::from(u32::MAX) {
                return Err(crate::err_of_hint(
                    SiftStatus::ErrLimit,
                    "scope monthmap exceeds 4 GiB offset limit",
                    "Use fewer granules or months per key.",
                ));
            }
            let en = e.n as usize;
            buckets[i].month_id = e.month_id;
            buckets[i].count = e.n.min(65535) as u16;
            buckets[i].data_off = data as u32;
            let ords = if en == 0 {
                &[][..]
            } else {
                sift_pg_base::guard::opt_slice(e.ord, en)
            };
            if ngranules <= 65535 && en * 2 < bitset_bytes {
                buckets[i].flags = SIFT_MMAP_LIST16;
                for &o in ords {
                    payload.extend_from_slice(&(o as u16).to_ne_bytes());
                }
                data += (en * 2) as u64;
            } else if ngranules > 65535 && en <= 65535 && en * 4 < bitset_bytes {
                buckets[i].flags = SIFT_MMAP_LIST32;
                for &o in ords {
                    payload.extend_from_slice(&o.to_ne_bytes());
                }
                data += (en * 4) as u64;
            } else {
                buckets[i].flags = SIFT_MMAP_BITSET;
                let mut bits = vec![0u8; bitset_bytes];
                for &o in ords {
                    bits[(o / 8) as usize] |= 1u8 << (o % 8);
                }
                payload.extend_from_slice(&bits);
                data += bitset_bytes as u64;
            }
        }
        let mut full = Vec::with_capacity(
            size_of::<SiftScopeMonthMapHeaderC>()
                + n * size_of::<SiftScopeMonthBucketC>()
                + payload.len()
                + 8,
        );
        put_pod(&mut full, &h);
        for b in &buckets {
            put_pod(&mut full, b);
        }
        full.extend_from_slice(&payload);
        si_append(out, &full)?;
        let cur_len = crate::c::sift_host_stringinfo_len(out.cast()) as usize;
        let pad = (8 - (cur_len & 7)) & 7;
        if pad > 0 {
            let zeros = [0u8; 8];
            return si_append(out, &zeros[..pad]);
        }
        Ok(())
    }
}
unsafe fn monthmap_implicit(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
) -> Result<bool, sift_host::SiftError> {
    if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 || r.l1_count != 1 {
        return Ok(false);
    }
    let mut nd = SiftScopeL1NodeC::default();
    unsafe { sift_f2a_scope_node_at(m, r.l1_first, &mut nd) }?;
    Ok(nd.nrefs == 1)
}
unsafe fn monthmap_header(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
) -> Result<(*const SiftScopeSectionC, u64, SiftScopeMonthMapHeaderC), sift_host::SiftError> {
    unsafe {
        let sec = meta_topk_info(m).monthmap_sec;
        let base = sift_f2a_monthmap_offset(&*m, r);
        let h: SiftScopeMonthMapHeaderC = crate::f2::cube::read_pod(sec, base)?;
        Ok((sec, base, h))
    }
}
unsafe fn monthmap_implicit_months(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
) -> Result<Vec<i32>, sift_host::SiftError> {
    unsafe {
        let l2_sec = meta_topk_info(m).l2_sec;
        let mdir_off = sift_f2a_l2_month_dir_off(r);
        let csz = size_of::<SiftScopeMonthCellC>() as u64;
        let l2_len = (&*l2_sec).len;
        let cells =
            (r.flags & SIFT_L2_HAS_MONTHS) != 0 && mdir_off + u64::from(r.nmonths) * csz <= l2_len;
        let nc = if cells { u32::from(r.nmonths) } else { 0 };
        let mut ord = u32::MAX;
        sift_f2a_scope_root_ordinal(&*m, ptr::from_ref(r).cast::<c_void>(), &mut ord)?;
        let mut excl = ptr::null_mut();
        let mut ne = 0u32;
        if ord != u32::MAX {
            sift_rs_f2a_scope_excl_months(m, ord, &mut excl, &mut ne)?;
        }
        let mut mo = Vec::with_capacity((nc + ne) as usize);
        let mut i = nc;
        let mut j = ne;
        while i > 0 || j > 0 {
            let mut c_mid = i32::MIN;
            if i > 0 {
                let c: SiftScopeMonthCellC =
                    match crate::f2::cube::read_pod(l2_sec, mdir_off + u64::from(i - 1) * csz) {
                        Ok(v) => v,
                        Err(e) => {
                            pfree(excl);
                            return Err(e);
                        }
                    };
                c_mid = c.month_id;
            }
            let ex_mid = if j > 0 {
                sift_pg_base::guard::opt_slice(excl, ne as usize)[(j - 1) as usize]
            } else {
                i32::MIN
            };
            let next = if j > 0 && (i == 0 || ex_mid > c_mid) {
                ex_mid
            } else {
                c_mid
            };
            if i > 0 && c_mid == next {
                i -= 1;
            }
            if j > 0 && ex_mid == next {
                j -= 1;
            }
            mo.push(next);
        }
        pfree(excl);
        Ok(mo)
    }
}
pub(super) unsafe fn monthmap_nmonths_inner(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
            let (_, _, h) = monthmap_header(m, r)?;
            return Ok(u32::from(h.nmonths));
        }
        if !monthmap_implicit(m, r)? {
            return Ok(0);
        }
        Ok(monthmap_implicit_months(m, r)?.len() as u32)
    }
}
pub unsafe fn sift_rs_f2a_scope_monthmap_nmonths(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = monthmap_nmonths_inner(m, r)?;
    }
    Ok(())
}
pub(super) unsafe fn monthmap_ngranules_inner(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
) -> Result<u32, sift_host::SiftError> {
    if (r.flags & SIFT_L2_HAS_MONTHMAP) != 0 {
        let (_, _, h) = unsafe { monthmap_header(m, r)? };
        return Ok(h.ngranules);
    }
    let cnt = unsafe { monthmap_nmonths_inner(m, r)? };
    Ok(u32::from(cnt > 0))
}
pub unsafe fn sift_rs_f2a_scope_monthmap_ngranules(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = monthmap_ngranules_inner(m, r)?;
    }
    Ok(())
}
pub(super) unsafe fn monthmap_buckets_inner(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    out: *mut SiftScopeMonthBucketC,
    max: u32,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        if !monthmap_implicit(m, r)? {
            let n = monthmap_nmonths_inner(m, r)?.min(max);
            if n > 0 {
                let monthmap_sec = meta_topk_info(m).monthmap_sec;
                let off =
                    sift_f2a_monthmap_offset(&*m, r) + size_of::<SiftScopeMonthMapHeaderC>() as u64;
                crate::f2::cube::read_bytes(
                    monthmap_sec,
                    off,
                    u64::from(n) * (size_of::<SiftScopeMonthBucketC>() as u64),
                    out.cast(),
                )?;
            }
            return Ok(n);
        }
        let mo = monthmap_implicit_months(m, r)?;
        let n = (mo.len() as u32).min(max);
        for (i, &mid) in mo[..n as usize].iter().enumerate() {
            out.add(i).write(SiftScopeMonthBucketC {
                month_id: mid,
                flags: SIFT_MMAP_LIST16,
                count: 1,
                data_off: 0,
            });
        }
        Ok(n)
    }
}
pub unsafe fn sift_rs_f2a_scope_monthmap_buckets(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    out: *mut SiftScopeMonthBucketC,
    max: u32,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *n_out = monthmap_buckets_inner(m, r, out, max)?;
    }
    Ok(())
}
unsafe fn bucket_granules(
    s: *const SiftScopeSectionC,
    base: u64,
    h: &SiftScopeMonthMapHeaderC,
    b: &SiftScopeMonthBucketC,
    out: &mut [core::mem::MaybeUninit<u32>],
) -> Result<u32, sift_host::SiftError> {
    let max = out.len() as u32;
    unsafe {
        let off = base + u64::from(b.data_off);
        if (b.flags & SIFT_MMAP_BITSET) != 0 {
            let nbytes = h.ngranules.div_ceil(8) as usize;
            let (owned, data) = crate::f2::cube::bytes_view(s, off, nbytes as u64)?;
            let dsl = if nbytes == 0 {
                &[][..]
            } else {
                sift_pg_base::guard::opt_slice(data.cast::<u8>(), nbytes)
            };
            let mut n = 0u32;
            for (chunk_idx, chunk) in dsl.chunks(8).enumerate() {
                if n >= max {
                    break;
                }
                let mut wb = [0u8; 8];
                wb[..chunk.len()].copy_from_slice(chunk);
                let mut word = u64::from_le_bytes(wb);
                let bit_base = (chunk_idx as u32) * 64;
                while word != 0 && n < max {
                    out[n as usize].write(bit_base + word.trailing_zeros());
                    n += 1;
                    word &= word - 1;
                }
            }
            pfree(owned);
            return Ok(n);
        }
        let n = u32::from(b.count).min(max);
        if (b.flags & SIFT_MMAP_LIST16) != 0 {
            let (owned, data) = crate::f2::cube::bytes_view(s, off, u64::from(n) * 2)?;
            let dsl = if n == 0 {
                &[][..]
            } else {
                sift_pg_base::guard::opt_slice(data.cast::<u8>(), (n as usize) * 2)
            };
            for j in 0..(n as usize) {
                let v = u16::from_ne_bytes([dsl[j * 2], dsl[j * 2 + 1]]);
                out[j].write(u32::from(v));
            }
            pfree(owned);
            return Ok(n);
        }
        if n > 0 {
            crate::f2::cube::read_bytes(s, off, u64::from(n) * 4, out.as_mut_ptr().cast())?;
        }
        Ok(n)
    }
}
pub(super) unsafe fn monthmap_bucket_granules_inner(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    b: &SiftScopeMonthBucketC,
    out: *mut u32,
    max: u32,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        if max == 0 {
            return Ok(0);
        }
        if monthmap_implicit(m, r)? {
            *out = 0;
            return Ok(1);
        }
        if (r.flags & SIFT_L2_HAS_MONTHMAP) == 0 {
            return Ok(0);
        }
        let (monthmap_sec, base, h) = monthmap_header(m, r)?;
        let out = out.cast::<core::mem::MaybeUninit<u32>>();
        bucket_granules(
            monthmap_sec,
            base,
            &h,
            b,
            sift_pg_base::guard::opt_slice_mut(out, max as usize),
        )
    }
}
pub unsafe fn sift_rs_f2a_scope_monthmap_bucket_granules(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    b: &SiftScopeMonthBucketC,
    out: *mut u32,
    max: u32,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    match unsafe { monthmap_bucket_granules_inner(m, r, b, out, max) } {
        Ok(n) => {
            unsafe { *n_out = n };
            Ok(())
        }
        Err(e) => Err(e),
    }
}
pub(super) unsafe fn monthmap_granules_inner(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    month: i32,
    out: *mut u32,
    max: u32,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        if monthmap_implicit(m, r)? {
            let mo = monthmap_implicit_months(m, r)?;
            if max > 0 && mo.contains(&month) {
                *out = 0;
                return Ok(1);
            }
            return Ok(0);
        }
        if (r.flags & SIFT_L2_HAS_MONTHMAP) == 0 {
            return Ok(0);
        }
        let (monthmap_sec, base, h) = monthmap_header(m, r)?;
        let hsz = size_of::<SiftScopeMonthMapHeaderC>() as u64;
        let bsz = size_of::<SiftScopeMonthBucketC>() as u64;
        let mut hit = None;
        let _ = sift_host::sort::try_binary_search_u64_err(0, u64::from(h.nmonths), |mid| {
            let b: SiftScopeMonthBucketC =
                crate::f2::cube::read_pod(monthmap_sec, base + hsz + mid * bsz)?;
            let ord = month.cmp(&b.month_id);
            if ord == Ordering::Equal {
                hit = Some(b);
            }
            Ok::<_, sift_host::SiftError>(ord)
        })?;
        if let Some(b) = hit {
            let out = out.cast::<core::mem::MaybeUninit<u32>>();
            return bucket_granules(
                monthmap_sec,
                base,
                &h,
                &b,
                sift_pg_base::guard::opt_slice_mut(out, max as usize),
            );
        }
        Ok(0)
    }
}
