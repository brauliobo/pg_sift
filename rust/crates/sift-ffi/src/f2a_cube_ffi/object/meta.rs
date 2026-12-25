use super::*;

/// FFI entrypoint for `sift_scope_meta_ensure_topk`.
///
/// # Safety
/// `m` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_meta_ensure_topk(
    m: *mut SiftScopeMetaC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &mut *m };
    let mut ok = true;
    if mr.topk_packed {
        // SAFETY: compares callback pointer.
        if mr.topk.read == unsafe { sift_f2a_topk_read_blocks_fn() } {
            // SAFETY: opens topk blocks.
            crate::try_status!(unsafe {
                sift_rs_f2a_scope_topk_open_blocks(m.cast::<c_void>(), false, &mut ok, err)
            });
        } else {
            // SAFETY: switches into `mr.topk_cx` for unpacking.
            let old = unsafe { sift_f2a_mcxt_switch(mr.topk_cx) };
            // SAFETY: unpacks LZ4 topk section.
            let res = unsafe { topk_unpack(mr, true, err) };
            // SAFETY: restores previous context.
            unsafe { sift_f2a_mcxt_switch(old) };
            match res {
                Ok(v) => ok = v,
                Err(st) => return st,
            }
        }
        mr.topk_packed = !ok;
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn open_checked_sec(
    objr: &SiftScopeSectionC,
    dir_off: u64,
    dir: &[SiftScopeSecEntryC],
    tag: u16,
    dst: &mut SiftScopeSectionC,
    require_flag: bool,
    lazy: bool,
    min_len: u64,
    check_fn: unsafe extern "C" fn(
        *const SiftScopeSectionC,
        *mut bool,
        *mut SiftErrBuf,
    ) -> SiftStatus,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if !section_find(objr, dir_off, dir, tag, dst) {
        return Ok(true);
    }
    if !require_flag {
        return Ok(false);
    }
    if lazy {
        return Ok(dst.len >= min_len);
    }
    let mut ok = false;
    // SAFETY: validates section header/layout.
    let st = unsafe { check_fn(dst, &mut ok, err) };
    if !st.is_ok() {
        return Err(st);
    }
    Ok(ok)
}

#[allow(clippy::too_many_arguments)]
unsafe fn open_footer_table<T>(
    sec: &SiftScopeSectionC,
    expect: u32,
    lazy: bool,
    expect_hi: bool,
    out_hi: Option<&mut bool>,
    off_out: &mut u64,
    ptr_out: &mut *const T,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let mut off = 0u64;
    // SAFETY: validates section footer and resolves table offset.
    if !unsafe {
        footer_open(
            sec,
            expect,
            size_of::<T>() as u64,
            &mut off,
            lazy,
            expect_hi,
            out_hi,
            err,
        )?
    } {
        return Ok(false);
    }
    *off_out = off;
    *ptr_out = table_at::<T>(sec.p, off);
    Ok(true)
}

/// FFI entrypoint for `sift_scope_meta_open_range`.
///
/// # Safety
/// `m`, `obj`, and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_meta_open_range(
    m: *mut SiftScopeMetaC,
    obj: *const SiftScopeSectionC,
    flags: u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: zeroes `m` and accesses `obj`.
    unsafe {
        ptr::write_bytes(m, 0, 1);
        *ok_out = false;
    }
    // SAFETY: `m` and `obj` are valid.
    let (mr, objr) = unsafe { (&mut *m, &*obj) };
    let len = objr.len;
    let lazy = objr.p.is_null() && (flags & SIFT_SMETA_OPEN_LAZY_TOPK) != 0;

    let tr_sz = size_of::<SiftScopeTrailerC>() as u64;
    if len < tr_sz {
        return SiftStatus::Ok;
    }
    // SAFETY: reads trailer.
    let tr: SiftScopeTrailerC =
        match unsafe { crate::f2a_cube_ffi::read_pod(obj.cast::<c_void>(), len - tr_sz, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
    let dir_esz = size_of::<SiftScopeSecEntryC>() as u64;
    if tr.magic != SIFT_SMETA_META_MAGIC
        || (tr.nsec as usize) > SIFT_SCOPE_SECTIONS_CAP
        || tr.dir_off > len - tr_sz
        || len - tr_sz - tr.dir_off != u64::from(tr.nsec) * dir_esz
    {
        return SiftStatus::Ok;
    }
    let mut dir_arr = [SiftScopeSecEntryC::default(); SIFT_SCOPE_SECTIONS_CAP];
    // SAFETY: reads section directory.
    if let Err(st) = unsafe {
        crate::f2a_cube_ffi::read_bytes(
            obj.cast::<c_void>(),
            tr.dir_off,
            u64::from(tr.nsec) * dir_esz,
            dir_arr.as_mut_ptr().cast::<c_void>(),
            err,
        )
    } {
        return st;
    }
    let dir = &dir_arr[..tr.nsec as usize];
    let mut hdr_sec = crate::f2a_cube_ffi::empty_section();
    let hdr_sz = size_of::<SiftScopeMetaHeaderC>() as u64;
    if !section_find(objr, tr.dir_off, dir, SEC_SCOPE_HDR, &mut hdr_sec) || hdr_sec.len < hdr_sz {
        return SiftStatus::Ok;
    }
    // SAFETY: reads header bytes.
    crate::try_status!(unsafe {
        sift_f2a_bytes_read(
            ptr::from_ref(&hdr_sec).cast::<c_void>(),
            0,
            hdr_sz,
            ptr::from_mut(&mut mr.hdr).cast::<c_void>(),
            err,
        )
    });
    let is_v3 = is_native_v3(mr);
    let expect_hdr_len = hdr_sz
        + if is_v3 {
            0
        } else {
            u64::from(mr.hdr.nparts) * (size_of::<SiftScopePartMapEntryC>() as u64)
        };
    if mr.hdr.magic != SIFT_SMETA_META_MAGIC
        || (!is_v3 && mr.hdr.version != SIFT_SCOPE_META_VER)
        || hdr_sec.len != expect_hdr_len
        || ((mr.hdr.flags & SIFT_SMETA_TOPK_WIDE) != 0)
            != (mr.hdr.total_granules > u64::from(SIFT_TOPK_COMPACT_GRANS))
        || (mr.hdr.flags & (SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA))
            != (SIFT_SMETA_VAR_TOPK | SIFT_SMETA_TOPK_DELTA)
    {
        return SiftStatus::Ok;
    }
    if !rings_valid(&mr.hdr, &mut mr.ntopk_rings)
        || !filter_valid(&mr.hdr)
        || u32::from(mr.hdr.topk) > SIFT_SCOPE_TOPK_CAP
        || mr.hdr.reserved_tail != 0
    {
        return SiftStatus::Ok;
    }
    if (mr.hdr.flags & SIFT_SMETA_MAP_MEAS) != 0 {
        let mut maps = hdr_sec;
        if !section_find(objr, tr.dir_off, dir, SEC_SCOPE_MAP_MEAS, &mut maps) {
            return SiftStatus::Ok;
        }
        let mut ok = false;
        // SAFETY: reads map_meas section.
        crate::try_status!(unsafe {
            sift_f2a_map_meas_read(
                mr.map_meas.as_mut_ptr().cast::<c_void>(),
                &maps,
                &mut ok,
                err,
            )
        });
        if !ok {
            return SiftStatus::Ok;
        }
    }
    {
        let mut base_bins = hdr_sec;
        if section_find(objr, tr.dir_off, dir, SEC_SCOPE_BASE_BINS, &mut base_bins) {
            let mut ok = false;
            // SAFETY: reads base_bins section.
            crate::try_status!(unsafe {
                sift_f2a_base_bins_read(
                    mr.base_bins.as_mut_ptr().cast::<c_void>(),
                    mr.map_meas.as_ptr().cast::<c_void>(),
                    &base_bins,
                    &mut ok,
                    err,
                )
            });
            if !ok {
                return SiftStatus::Ok;
            }
            mr.has_base_bins = true;
        }
    }
    if (mr.hdr.flags & SIFT_SMETA_LIST_MEAS) != 0 {
        let mut lists = hdr_sec;
        if !section_find(objr, tr.dir_off, dir, SEC_SCOPE_LIST_MEAS, &mut lists) {
            return SiftStatus::Ok;
        }
        let mut ok = false;
        // SAFETY: reads list_meas section.
        crate::try_status!(unsafe { sift_f2a_list_meas_read(mr, &lists, &mut ok, err) });
        if !ok {
            return SiftStatus::Ok;
        }
    }

    mr.len = len;
    mr.partmap = hdr_sec;
    mr.partmap.off += hdr_sz;
    mr.partmap.len -= hdr_sz;
    if !hdr_sec.p.is_null() {
        mr.partmap.p = hdr_sec.p.wrapping_add(hdr_sz as usize);
    }
    mr.parts = table_at::<SiftScopePartMapEntryC>(mr.partmap.p, 0);

    if !section_find(objr, tr.dir_off, dir, SEC_SCOPE_L0_SLICE, &mut mr.l0)
        || !section_find(objr, tr.dir_off, dir, SEC_SCOPE_L1, &mut mr.l1)
        || !section_find(objr, tr.dir_off, dir, SEC_SCOPE_TOPK, &mut mr.topk)
        || !section_find(objr, tr.dir_off, dir, SEC_SCOPE_MONTHMAP, &mut mr.monthmap)
        || !section_find(objr, tr.dir_off, dir, SEC_SCOPE_L2, &mut mr.l2)
        || !section_find(objr, tr.dir_off, dir, SEC_SCOPE_KEYDIR, &mut mr.keydir)
        || !section_find(objr, tr.dir_off, dir, SEC_SCOPE_DICT, &mut mr.dict)
    {
        return SiftStatus::Ok;
    }
    for (tag, dst, req_flag, min_len, check_fn) in [
        (
            SEC_SCOPE_ENT_ROUTE,
            &mut mr.ent_route,
            (mr.hdr.flags & SIFT_SMETA_CLUSTERED_PP) != 0,
            SIFT_ENT_ROUTE_HDR_SIZE,
            sift_rs_f2a_ent_route_check
                as unsafe extern "C" fn(
                    *const SiftScopeSectionC,
                    *mut bool,
                    *mut SiftErrBuf,
                ) -> SiftStatus,
        ),
        (
            SEC_SCOPE_MEMBER_KEYS,
            &mut mr.member_keys,
            true,
            SIFT_ENT_ROUTE_HDR_SIZE,
            sift_rs_f2a_ent_route_check,
        ),
        (
            SEC_SCOPE_PAIR_CKPT_V2,
            &mut mr.pair_ckpt_v2,
            true,
            SIFT_PAIR_CKPT_V2_HDR_SIZE,
            sift_f2a_pck2_check,
        ),
        (
            SEC_SCOPE_MEMBER_POSTINGS,
            &mut mr.member_postings,
            true,
            SIFT_MEMBER_POST_HDR_SIZE,
            sift_f2a_mpost_check,
        ),
    ] {
        // SAFETY: checks optional indexed section.
        match unsafe {
            open_checked_sec(
                objr, tr.dir_off, dir, tag, dst, req_flag, lazy, min_len, check_fn, err,
            )
        } {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
    }

    for (tag, dst) in [
        (SEC_SCOPE_DAYBLOCKS, &mut mr.dayblocks),
        (SEC_SCOPE_L2_YEAR, &mut mr.l2_year),
        (SEC_SCOPE_EXCL, &mut mr.excl),
        (SEC_SCOPE_ENTITY_MONTH, &mut mr.entity_month),
        (SEC_SCOPE_DSET_STREAMS, &mut mr.dset_streams),
        (SEC_SCOPE_LAZY_GROUPS, &mut mr.lazy_groups),
        (SEC_SCOPE_OPT_DIR, &mut mr.opt_dir),
        (SEC_SCOPE_ABSORBED, &mut mr.absorbed),
        (SEC_SCOPE_LIST_CUBE, &mut mr.list_cube),
    ] {
        let _ = section_find(objr, tr.dir_off, dir, tag, dst);
    }
    if is_v3 {
        let _ = section_find(
            objr,
            tr.dir_off,
            dir,
            SEC_SCOPE_PART_CUBES,
            &mut mr.part_cubes,
        );
        let _ = section_find(
            objr,
            tr.dir_off,
            dir,
            SEC_SCOPE_KEY_PART_ROUTE,
            &mut mr.key_part_route,
        );
        if !section_find(objr, tr.dir_off, dir, SEC_SCOPE_PART_DIR, &mut mr.part_dir) {
            return SiftStatus::Ok;
        }
        let mut ok = false;
        // SAFETY: opens v3 metadata.
        crate::try_status!(unsafe {
            sift_rs_f2a_v3_meta_open(ptr::from_mut(mr).cast::<c_void>(), lazy, &mut ok, err)
        });
        if !ok {
            return SiftStatus::Ok;
        }
    } else {
        if section_find(
            objr,
            tr.dir_off,
            dir,
            SEC_SCOPE_PART_OWNER,
            &mut mr.part_owner,
        ) && mr.part_owner.len != u64::from(mr.hdr.nparts) * 8
        {
            return SiftStatus::Ok;
        }
        let _ = section_find(
            objr,
            tr.dir_off,
            dir,
            SEC_SCOPE_PART_CONTRIB,
            &mut mr.part_contrib,
        );
    }

    if section_find(
        objr,
        tr.dir_off,
        dir,
        SEC_SCOPE_DIMS_META,
        &mut mr.dims_meta,
    ) {
        let dmh_sz = size_of::<SiftScopeDimsMetaHdrC>() as u64;
        if mr.dims_meta.len < dmh_sz {
            return SiftStatus::Ok;
        }
        let dm_sec = ptr::from_ref(&mr.dims_meta).cast::<c_void>();
        // SAFETY: reads dims_meta header.
        let dmh: SiftScopeDimsMetaHdrC =
            match unsafe { crate::f2a_cube_ffi::read_pod(dm_sec, 0, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        let mut doff = dmh_sz;
        let dd_sz = u64::from(dmh.ndims) * (size_of::<SiftScopeDimDescC>() as u64);
        let rd_sz = u64::from(dmh.nrollups) * (size_of::<SiftScopeRollupDefC>() as u64);
        if (dmh.ndims as usize) > SIFT_SCOPE_DIMS_CAP
            || (dmh.nrollups as usize) > SIFT_SCOPE_ROLLUPS_CAP
            || doff + dd_sz + rd_sz > mr.dims_meta.len
        {
            return SiftStatus::Ok;
        }
        mr.ndims_meta = dmh.ndims;
        mr.nrollups_meta = dmh.nrollups as u8;
        if mr.ndims_meta > 0 {
            // SAFETY: reads dim descriptors.
            if let Err(st) = unsafe {
                crate::f2a_cube_ffi::read_bytes(
                    dm_sec,
                    doff,
                    dd_sz,
                    mr.dim_desc.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            } {
                return st;
            }
            doff += dd_sz;
        }
        if mr.nrollups_meta > 0 {
            // SAFETY: reads rollup definitions.
            if let Err(st) = unsafe {
                crate::f2a_cube_ffi::read_bytes(
                    dm_sec,
                    doff,
                    rd_sz,
                    mr.rollup_def.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            } {
                return st;
            }
        }
    }

    {
        let l0_hi = (mr.hdr.flags & SIFT_SMETA_L0_OFF64) != 0;
        let l1_hi = (mr.hdr.flags & SIFT_SMETA_L1_OFF64) != 0;
        // SAFETY: validates L0, L1, L2 footers.
        let ok = match unsafe {
            open_footer_table(
                &mr.l0,
                mr.hdr.nl0_slices,
                lazy,
                l0_hi,
                Some(&mut mr.l0_off64),
                &mut mr.slices_off,
                &mut mr.slices,
                err,
            )
            .and_then(|ok0| {
                if !ok0 {
                    return Ok(false);
                }
                open_footer_table(
                    &mr.l1,
                    mr.hdr.nl1_nodes,
                    lazy,
                    l1_hi,
                    Some(&mut mr.l1_off64),
                    &mut mr.nodes_off,
                    &mut mr.nodes,
                    err,
                )
            })
            .and_then(|ok1| {
                if !ok1 {
                    return Ok(false);
                }
                open_footer_table(
                    &mr.l2,
                    mr.hdr.nkeys,
                    lazy,
                    false,
                    None,
                    &mut mr.roots_off,
                    &mut mr.roots,
                    err,
                )
            })
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !ok {
            return SiftStatus::Ok;
        }
    }

    let expect_kd = u64::from(mr.hdr.nkeys.div_ceil(SIFT_SCOPE_KEY_BLOCK)) * 8;
    if mr.keydir.len != expect_kd {
        return SiftStatus::Ok;
    }

    let mut topk_flags = 0u32;
    for d in dir {
        if d.tag == SEC_SCOPE_TOPK {
            topk_flags = u32::from(d.flags);
        } else if d.flags != 0 {
            return SiftStatus::Ok;
        }
    }
    if topk_flags == SIFT_SEC_TOPK_BLOCKS || topk_flags == SIFT_SEC_TOPK_BLOCKS64 {
        mr.topk_packed = (flags & SIFT_SMETA_OPEN_LAZY_TOPK) != 0;
        // SAFETY: opens blocked topk section.
        return unsafe {
            sift_rs_f2a_scope_topk_open_blocks(
                ptr::from_mut(mr).cast::<c_void>(),
                topk_flags == SIFT_SEC_TOPK_BLOCKS64,
                ok_out,
                err,
            )
        };
    }
    if topk_flags != 0 && topk_flags != SIFT_SEC_LZ4 {
        return SiftStatus::Ok;
    }
    if topk_flags == SIFT_SEC_LZ4 && (flags & SIFT_SMETA_OPEN_LAZY_TOPK) != 0 {
        mr.topk_stored = mr.topk.len;
        // SAFETY: reads `CurrentMemoryContext`.
        mr.topk_cx = unsafe { sift_host_current_mcxt() };
        mr.topk_packed = true;
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = true };
        return SiftStatus::Ok;
    }
    // SAFETY: unpacks topk if LZ4.
    match unsafe { topk_unpack(mr, topk_flags == SIFT_SEC_LZ4, err) } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

unsafe fn l2_find_ordinal(
    m: &SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> Result<u32, SiftStatus> {
    let nf = (m.keydir.len / 8) as u32;
    let mut lo = 0u32;
    let mut hi = nf;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads keydir fence.
        let fence: i64 = unsafe {
            crate::f2a_cube_ffi::read_pod(
                ptr::from_ref(&m.keydir).cast::<c_void>(),
                u64::from(mid) * 8,
                err,
            )?
        };
        if fence <= scope_key {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return Ok(u32::MAX);
    }
    let f = lo - 1;
    lo = f * SIFT_SCOPE_KEY_BLOCK;
    hi = m.hdr.nkeys.min(lo + SIFT_SCOPE_KEY_BLOCK);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let mut scratch = SiftScopeL2RootC::default();
        let dst = if !out.is_null() { out } else { &mut scratch };
        // SAFETY: reads root at `mid`.
        let r = unsafe { root_at(m, mid, dst, err)? };
        // SAFETY: `r` is valid.
        let rk = unsafe { (*r).scope_key };
        if rk == scope_key {
            return Ok(mid);
        }
        if rk < scope_key {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    Ok(u32::MAX)
}

/// FFI entrypoint for `sift_scope_l2_find_ord`.
///
/// # Safety
/// `m` and `res_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_l2_find_ord(
    m: *const SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
    ord_out: *mut u32,
    res_out: *mut *const SiftScopeL2RootC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    // SAFETY: searches keydir + L2 roots.
    let ord = match unsafe { l2_find_ordinal(mr, scope_key, out, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if !ord_out.is_null() {
        // SAFETY: `ord_out` is valid.
        unsafe { *ord_out = ord };
    }
    if ord == u32::MAX {
        // SAFETY: `res_out` is valid.
        unsafe { *res_out = ptr::null() };
        return SiftStatus::Ok;
    }
    // SAFETY: reads root pointer/value.
    match unsafe { root_at(mr, ord, out, err) } {
        Ok(ptr_r) => {
            // SAFETY: `res_out` is valid.
            unsafe { *res_out = ptr_r };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_scope_root_ordinal`.
///
/// # Safety
/// `m`, `r`, and `ord_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_root_ordinal(
    m: *const SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ord_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` and `r` are valid.
    let (mr, rr) = unsafe { (&*m, &*r) };
    // SAFETY: looks up ordinal.
    match unsafe { l2_find_ordinal(mr, rr.scope_key, ptr::null_mut(), err) } {
        Ok(ord) => {
            // SAFETY: `ord_out` is valid.
            unsafe { *ord_out = ord };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
