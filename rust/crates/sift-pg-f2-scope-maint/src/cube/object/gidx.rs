use super::*;
use sift_pg_base::zero::FromZeros;
pub unsafe fn sift_rs_f2a_scope_gidx_part(
    m: *const SiftScopeMetaC,
    gidx: u32,
    part_gen: *mut u64,
    granule_id: *mut u32,
    found_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mr = &*m;
        if is_native_v3(mr) {
            return crate::status_of(
                err,
                sift_rs_f2a_v3_gidx_part(m, u64::from(gidx), part_gen, granule_id, found_out),
            );
        }
        let (mut lo, mut hi) = (0u32, mr.hdr.nparts);
        let mut entry = SiftScopePartMapEntryC::default();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let part = match part_at(mr, mid, &mut entry, err) {
                Ok(p) => &*p,
                Err(st) => return st,
            };
            if part.base_granule_idx + part.ngranules <= gidx {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == mr.hdr.nparts {
            *found_out = false;
            return SiftStatus::Ok;
        }
        let part = match part_at(mr, lo, &mut entry, err) {
            Ok(p) => &*p,
            Err(st) => return st,
        };
        if part.base_granule_idx > gidx || part.part_gen == 0 {
            *found_out = false;
            return SiftStatus::Ok;
        }
        *part_gen = part.part_gen;
        *granule_id = gidx - part.base_granule_idx;
        *found_out = true;
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_scope_node_refs(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    out: *mut SiftScopeGranRefC,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (mr, nr) = (&*m, &*n);
        let mut ref_off = 0u64;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scope_l1_base(m, n, &mut ref_off)
        ));
        let (owned, view) = match crate::f2::cube::bytes_view(
            ptr::from_ref(&mr.l1),
            ref_off,
            u64::from(nr.ref_len),
            err,
        ) {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut c = WireCurC::from_raw(view, nr.ref_len as usize);
        let mut prev = 0i64;
        for i in 0..u32::from(nr.nrefs) {
            let g = c.get_var();
            let slice = (c.get_var() as u32).wrapping_sub(1);
            if i == 0 {
                prev = wire_unzig(g);
            } else {
                match prev.checked_add(wire_unzig(g)) {
                    Some(v) => prev = v,
                    None => c.bad = true,
                }
            }
            if prev < 0 || prev > i64::from(u32::MAX) {
                c.bad = true;
            }
            *out.add(i as usize) = SiftScopeGranRefC {
                global_granule_idx: prev as u32,
                slice_id: slice,
            };
        }
        pfree(owned);
        if c.bad {
            return set_err(
                err,
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: a damaged list of the granules of a node",
            );
        }
        *n_out = u32::from(nr.nrefs);
        SiftStatus::Ok
    })
}
pub(super) unsafe fn find_overlay_root(
    mr: &SiftScopeMetaC,
    scope_key: i64,
    scratch: &mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<Option<*const SiftScopeL2RootC>, SiftStatus> {
    if mr.delta_overlay.is_null() {
        return Ok(None);
    }
    let mut ov = ptr::null();
    crate::check_status(unsafe {
        crate::status_of(
            err,
            sift_rs_f2a_scope_l2_find_ord(
                &*mr.delta_overlay,
                scope_key,
                scratch,
                ptr::null_mut(),
                &mut ov,
            ),
        )
    })?;
    Ok((!ov.is_null()).then_some(ov))
}
unsafe fn read_month_cube_from(
    m: *const SiftScopeMetaC,
    sec: &SiftScopeSectionC,
    dir_off: u64,
    nmonths: u32,
    cbase: u64,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut c = SiftScopeMonthCellC::default();
        match month_cell(sec, dir_off, nmonths, month, &mut c, err) {
            Ok(true) => crate::status_of(
                err,
                sift_rs_f2a_scube_read_ext(
                    m,
                    ptr::from_ref(sec),
                    cbase + u64::from(c.cube_off),
                    c.cube_len,
                    need,
                    out,
                    ok_out,
                ),
            ),
            Ok(false) => {
                *ok_out = false;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub unsafe fn sift_rs_f2a_scope_key_refs(
    m: *const SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    out: *mut SiftScopeGranRefC,
    n_out: *mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (mr, rr) = (&*m, r);
        let mut dr = SiftScopeL2RootC::default();
        match find_overlay_root(mr, rr.scope_key, &mut dr, err) {
            Ok(Some(ov)) => {
                return crate::status_of(
                    err,
                    sift_rs_f2a_scope_key_refs(mr.delta_overlay, &*ov, out, n_out),
                );
            }
            Ok(None) => {}
            Err(st) => return st,
        }
        let max_refs = (PG_MAX_ALLOC_SIZE / size_of::<SiftScopeGranRefC>()) as u64;
        let mut n = 0u64;
        for i in 0..rr.l1_count {
            let mut scratch = SiftScopeL1NodeC::default();
            let nd = match node_at(mr, rr.l1_first + i, &mut scratch, err) {
                Ok(p) => &*p,
                Err(st) => return st,
            };
            if u64::from(nd.nrefs) > max_refs - n {
                return set_err(
                    err,
                    SiftStatus::ErrCorruptOtherData,
                    "corrupt scope object: the granules of a key pass maximum allocation size",
                );
            }
            if !out.is_null() {
                let mut nr = 0u32;
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_scope_node_refs(m, nd, out.add(n as usize), &mut nr)
                ));
            }
            n += u64::from(nd.nrefs);
        }
        *n_out = n as u32;
        SiftStatus::Ok
    })
}
pub fn sift_bloom_blocks(members: u32) -> u32 {
    ((members.wrapping_mul(10).wrapping_add(255)) / 256).max(1)
}
pub unsafe fn sift_bloom_add(bits: *mut c_char, nblocks: u32, member: i64) {
    unsafe {
        let h = sift_f2a_member_hash(member);
        let blk_off = ((h >> 32) % u64::from(nblocks)) * 32;
        let blk = bits.add(blk_off as usize).cast::<u32>();
        for (i, &salt) in BLOOM_SALT.iter().enumerate() {
            let bit = 1u32 << (((h as u32).wrapping_mul(salt)) >> 27);
            let cur = ptr::read_unaligned(blk.add(i));
            ptr::write_unaligned(blk.add(i), cur | bit);
        }
    }
}
fn bloom_block_has(block: &[u8; 32], h: u64) -> bool {
    for (i, &salt) in BLOOM_SALT.iter().enumerate() {
        let word = u32::from_ne_bytes([
            block[i * 4],
            block[i * 4 + 1],
            block[i * 4 + 2],
            block[i * 4 + 3],
        ]);
        if (word & (1u32 << (((h as u32).wrapping_mul(salt)) >> 27))) == 0 {
            return false;
        }
    }
    true
}
unsafe fn sorted_list_has(
    s: &SiftScopeSectionC,
    off: u64,
    mut n: u32,
    member: i64,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut lo = 0u32;
    while lo < n {
        let mid = lo + (n - lo) / 2;
        let mut v = 0i64;
        crate::check_status(unsafe {
            crate::status_of(
                err,
                sift_f2a_bytes_read(
                    ptr::from_ref(s),
                    off + u64::from(mid) * 8,
                    8,
                    ptr::from_mut(&mut v).cast(),
                ),
            )
        })?;
        if v == member {
            return Ok(true);
        }
        if v < member {
            lo = mid + 1;
        } else {
            n = mid;
        }
    }
    Ok(false)
}
pub unsafe fn sift_rs_f2a_scope_node_has_member(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    member: i64,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (mr, nr) = (&*m, &*n);
        if member < nr.member_lo || member > nr.member_hi {
            *has_out = false;
            return SiftStatus::Ok;
        }
        if nr.bloom_len == 0 {
            *has_out = true;
            return SiftStatus::Ok;
        }
        let boff = if (nr.flags & SIFT_L1_REL_OFF) != 0 {
            let mut base = 0u64;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_l1_base(m, n, &mut base)
            ));
            base + u64::from(nr.bloom_off)
        } else {
            u64::from(nr.bloom_off)
        };
        if (nr.flags & SIFT_L1_HAS_BLOOM) != 0 {
            if nr.bloom_len < 32 || !nr.bloom_len.is_multiple_of(32) {
                return set_err(
                    err,
                    SiftStatus::ErrCorruptOtherData,
                    "corrupt scope object: a member Bloom filter is not whole 32-byte blocks",
                );
            }
            let h = sift_f2a_member_hash(member);
            let blk_idx = (h >> 32) % u64::from(nr.bloom_len / 32);
            let mut bits = [0u8; 32];
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_bytes_read(
                    ptr::from_ref(&mr.l1),
                    boff + blk_idx * 32,
                    32,
                    bits.as_mut_ptr().cast()
                )
            ));
            *has_out = bloom_block_has(&bits, h);
            return SiftStatus::Ok;
        }
        if !nr.bloom_len.is_multiple_of(8) {
            return set_err(
                err,
                SiftStatus::ErrCorruptOtherData,
                "corrupt scope object: a member list is not whole 8-byte entries",
            );
        }
        match sorted_list_has(&mr.l1, boff, nr.bloom_len / 8, member, err) {
            Ok(has) => {
                *has_out = has;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
pub unsafe fn sift_rs_f2a_scope_node_hits_any(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    sorted: &[i64],
    nm: u32,
    hit_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nr = &*n;
        if nm == 0 {
            *hit_out = false;
            return Ok(());
        }
        let vals = sorted;
        if vals[vals.len() - 1] < nr.member_lo || vals[0] > nr.member_hi {
            *hit_out = false;
            return Ok(());
        }
        let (mut lo, mut hi) = (0usize, vals.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if vals[mid] < nr.member_lo {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if nr.bloom_len == 0 {
            *hit_out = lo < vals.len() && vals[lo] <= nr.member_hi;
            return Ok(());
        }
        while lo < vals.len() && vals[lo] <= nr.member_hi {
            let mut has = false;
            sift_rs_f2a_scope_node_has_member(m, n, vals[lo], &mut has)?;
            if has {
                *hit_out = true;
                return Ok(());
            }
            lo += 1;
        }
        *hit_out = false;
        Ok(())
    }
}
unsafe fn month_cell(
    s: &SiftScopeSectionC,
    off: u64,
    nmonths: u32,
    month: i32,
    cell: &mut SiftScopeMonthCellC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let (mut lo, mut hi) = (0u32, nmonths);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        crate::check_status(unsafe {
            crate::status_of(
                err,
                sift_f2a_bytes_read(
                    ptr::from_ref(s),
                    off + u64::from(mid) * (size_of::<SiftScopeMonthCellC>() as u64),
                    size_of::<SiftScopeMonthCellC>() as u64,
                    ptr::from_mut(cell).cast(),
                ),
            )
        })?;
        if cell.month_id == month {
            return Ok(true);
        }
        if cell.month_id < month {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(false)
}
pub unsafe fn sift_rs_f2a_scope_key_cube_mask_stored(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    need: SiftScopeNeedMaskC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (mr, rr) = (&*m, &*r);
        let mut dr = SiftScopeL2RootC::default();
        match find_overlay_root(mr, rr.scope_key, &mut dr, err) {
            Ok(Some(ov)) => {
                return crate::status_of(
                    err,
                    sift_rs_f2a_scope_key_cube_mask_stored(
                        mr.delta_overlay,
                        ov,
                        month,
                        need,
                        out,
                        ok_out,
                    ),
                );
            }
            Ok(None) => {}
            Err(st) => return st,
        }
        if (rr.flags & SIFT_L2_PART_LOCAL) != 0 {
            let mut ord = u32::MAX;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_root_ordinal(&*m, r, &mut ord)
            ));
            return crate::status_of(
                err,
                sift_f2a_v3_key_cube_needs(
                    m,
                    ord,
                    month,
                    need.distinct,
                    need.dim_bins,
                    out,
                    ok_out,
                ),
            );
        }
        let base = if (rr.flags & SIFT_L2_REL_OFF) != 0 {
            l2_base(rr)
        } else {
            0
        };
        let cbase = if (rr.flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0 {
            l2_base(rr)
        } else {
            0
        };
        if month == SIFT_SCOPE_NO_MONTH {
            let off = if (rr.flags & SIFT_L2_REL_OFF) != 0 {
                base
            } else {
                u64::from(rr.all_cube_off)
            };
            return crate::status_of(
                err,
                sift_rs_f2a_scube_read_ext(
                    m,
                    ptr::from_ref(&mr.l2),
                    off,
                    rr.all_cube_len,
                    need,
                    out,
                    ok_out,
                ),
            );
        }
        crate::status_of(
            err,
            read_month_cube_from(
                m,
                &mr.l2,
                base + u64::from(rr.month_dir_off),
                u32::from(rr.nmonths),
                cbase,
                month,
                need,
                out,
                ok_out,
            ),
        )
    })
}
pub unsafe fn sift_rs_f2a_scope_key_cube(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    month: i32,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_f2a_scope_key_cube_mask(m, r, month, need_all(), out, ok_out) }
}
pub unsafe fn sift_rs_f2a_scope_node_cube_needs_stored(
    m: *const SiftScopeMetaC,
    n: *const SiftScopeL1NodeC,
    month: i32,
    distinct: bool,
    dim_bins: bool,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let (mr, nr) = (&*m, &*n);
        let mut l1b = 0u64;
        if (nr.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scope_l1_base(m, n, &mut l1b)
            ));
        }
        let base = if (nr.flags & SIFT_L1_REL_OFF) != 0 {
            l1b
        } else {
            0
        };
        let cbase = if (nr.flags & (SIFT_L1_REL_OFF | SIFT_L1_CELL_REL)) != 0 {
            l1b
        } else {
            0
        };
        if month == SIFT_SCOPE_NO_MONTH {
            return crate::status_of(
                err,
                sift_rs_f2a_scube_read_ext(
                    m,
                    ptr::from_ref(&mr.l1),
                    base + u64::from(nr.all_cube_off),
                    nr.all_cube_len,
                    legacy_need(distinct, dim_bins),
                    out,
                    ok_out,
                ),
            );
        }
        if (nr.flags & SIFT_L1_MONTHS_FROM_DAYS) != 0 {
            if nr.day_len == 0
                || !bytes_fit(&mr.l1, base + u64::from(nr.day_off), u64::from(nr.day_len))
            {
                *ok_out = false;
                return SiftStatus::Ok;
            }
            let mut days: SiftScopeDayTableC = FromZeros::new_zeroed();
            sift_sday_init(&raw mut days);
            let (mut owned, mut dbytes) = (ptr::null_mut(), ptr::null());
            let st = crate::status_of(
                err,
                sift_f2a_bytes_view(
                    ptr::from_ref(&mr.l1),
                    base + u64::from(nr.day_off),
                    u64::from(nr.day_len),
                    &mut owned,
                    &mut dbytes,
                ),
            );
            if !st.is_ok() {
                sift_sday_free(&mut days);
                return st;
            }
            let mut ok = false;
            let st = crate::status_of(
                err,
                sift_rs_f2a_l1_days_read(dbytes, nr.day_len, &mut days, &mut ok),
            );
            pfree(owned);
            if !st.is_ok() || !ok {
                sift_sday_free(&mut days);
                crate::try_status!(st);
                *ok_out = false;
                return SiftStatus::Ok;
            }
            let mut months: SiftScopeMonthTableC = FromZeros::new_zeroed();
            sift_smonth_init(&raw mut months);
            let st = crate::status_of(
                err,
                sift_rs_f2a_smonth_from_days(&mut months, days.shape, &days),
            );
            sift_sday_free(&mut days);
            if !st.is_ok() {
                sift_smonth_free(&mut months);
                return st;
            }
            let mut found = false;
            for i in 0..(months.n as usize) {
                let ent = &mut *months.e.add(i);
                if ent.month_id == month {
                    *out = ent.cube;
                    ptr::write_bytes(&mut ent.cube, 0, 1);
                    found = true;
                    break;
                }
            }
            sift_smonth_free(&mut months);
            *ok_out = found;
            return SiftStatus::Ok;
        }
        crate::status_of(
            err,
            read_month_cube_from(
                m,
                &mr.l1,
                base + u64::from(nr.month_dir_off),
                u32::from(nr.nmonths),
                cbase,
                month,
                legacy_need(distinct, dim_bins),
                out,
                ok_out,
            ),
        )
    })
}
