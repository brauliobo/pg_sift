use super::*;
pub unsafe fn sift_rs_f2a_scope_meta_ensure_topk(
    m: *mut SiftScopeMetaC,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mr = &mut *m;
        let mut ok = true;
        if mr.topk_packed {
            if mr.topk.read == sift_f2a_topk_read_blocks_fn() {
                sift_rs_f2a_scope_topk_open_blocks(m, false, &mut ok)?;
            } else {
                let old = sift_f2a_mcxt_switch(mr.topk_cx);
                let res = topk_unpack(mr, true);
                sift_f2a_mcxt_switch(old);
                match res {
                    Ok(v) => ok = v,
                    Err(e) => return Err(e),
                }
            }
            mr.topk_packed = !ok;
        }
        *ok_out = ok;
        Ok(())
    }
}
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
    crate::check_status(unsafe { check_fn(dst, &mut ok, err) })?;
    Ok(ok)
}
unsafe fn open_footer_table<T>(
    sec: &SiftScopeSectionC,
    expect: u32,
    lazy: bool,
    expect_hi: bool,
    out_hi: Option<&mut bool>,
    off_out: &mut u64,
    ptr_out: &mut *const T,
) -> Result<bool, sift_host::SiftError> {
    let mut off = 0u64;
    if !unsafe {
        footer_open(
            sec,
            expect,
            size_of::<T>() as u64,
            &mut off,
            lazy,
            expect_hi,
            out_hi,
        )?
    } {
        return Ok(false);
    }
    *off_out = off;
    *ptr_out = table_at::<T>(sec.p, off);
    Ok(true)
}
pub unsafe fn sift_rs_f2a_scope_meta_open_range(
    m: *mut SiftScopeMetaC,
    obj: *const SiftScopeSectionC,
    flags: u32,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *m = sift_pg_base::zero::FromZeros::new_zeroed();
        *ok_out = false;
        let (mr, objr) = (&mut *m, &*obj);
        let len = objr.len;
        let lazy = objr.p.is_null() && (flags & SIFT_SMETA_OPEN_LAZY_TOPK) != 0;
        let tr_sz = size_of::<SiftScopeTrailerC>() as u64;
        if len < tr_sz {
            return SiftStatus::Ok;
        }
        let tr: SiftScopeTrailerC = match crate::f2::cube::read_pod(obj, len - tr_sz)
            .map_err(|e| crate::status_of(err, Err(e)))
        {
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
        if let Err(st) = crate::f2::cube::read_bytes(
            obj,
            tr.dir_off,
            u64::from(tr.nsec) * dir_esz,
            dir_arr.as_mut_ptr().cast(),
        )
        .map_err(|e| crate::status_of(err, Err(e)))
        {
            return st;
        }
        let dir = &dir_arr[..tr.nsec as usize];
        let mut hdr_sec = crate::f2::cube::empty_section();
        let hdr_sz = size_of::<SiftScopeMetaHeaderC>() as u64;
        if !section_find(objr, tr.dir_off, dir, SEC_SCOPE_HDR, &mut hdr_sec) || hdr_sec.len < hdr_sz
        {
            return SiftStatus::Ok;
        }
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_bytes_read(
                ptr::from_ref(&hdr_sec),
                0,
                hdr_sz,
                ptr::from_mut(&mut mr.hdr).cast()
            )
        ));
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
            || u32::from(mr.hdr.topk) > SIFT_SCOPE_TOPK_CAP as u32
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
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_map_meas_read(mr.map_meas.as_mut_ptr().cast(), &maps, &mut ok)
            ));
            if !ok {
                return SiftStatus::Ok;
            }
        }
        {
            let mut base_bins = hdr_sec;
            if section_find(objr, tr.dir_off, dir, SEC_SCOPE_BASE_BINS, &mut base_bins) {
                let mut ok = false;
                crate::try_status!(crate::status_of(
                    err,
                    sift_f2a_base_bins_read(
                        mr.base_bins.as_mut_ptr().cast(),
                        mr.map_meas.as_ptr().cast(),
                        &base_bins,
                        &mut ok
                    )
                ));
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
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_list_meas_read(mr, &lists, &mut ok)
            ));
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
            match open_checked_sec(
                objr, tr.dir_off, dir, tag, dst, req_flag, lazy, min_len, check_fn, err,
            ) {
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
        {
            let mut l1_dayindex = crate::f2::cube::empty_section();
            if section_find(
                objr,
                tr.dir_off,
                dir,
                crate::f2::consts::SEC_SCOPE_L1_DAYINDEX,
                &mut l1_dayindex,
            ) {
                let hdr_len = sift_f2_cube::l1_dayindex::L1_DAYINDEX_HDR_LEN as u64;
                if l1_dayindex.len < hdr_len {
                    return SiftStatus::Ok;
                }
                if !lazy {
                    let mut raw_hdr = [0u8; sift_f2_cube::l1_dayindex::L1_DAYINDEX_HDR_LEN];
                    crate::try_status!(crate::status_of(
                        err,
                        sift_f2a_bytes_read(
                            ptr::from_ref(&l1_dayindex),
                            0,
                            hdr_len,
                            raw_hdr.as_mut_ptr().cast(),
                        )
                    ));
                    let Ok(dh) = sift_f2_cube::l1_dayindex::decode_l1_dayindex_hdr(&raw_hdr) else {
                        return SiftStatus::Ok;
                    };
                    if dh.nnodes != mr.hdr.nl1_nodes
                        || l1_dayindex.len
                            != sift_f2_cube::l1_dayindex::l1_dayindex_byte_len(dh.nnodes)
                    {
                        return SiftStatus::Ok;
                    }
                }
            }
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
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_v3_meta_open(ptr::from_mut(mr), lazy, &mut ok)
            ));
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
            let dm_sec = ptr::from_ref(&mr.dims_meta).cast::<u8>();
            let dmh: SiftScopeDimsMetaHdrC = match crate::f2::cube::read_pod(dm_sec.cast(), 0)
                .map_err(|e| crate::status_of(err, Err(e)))
            {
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
            for (cnt, sz, dst) in [
                (mr.ndims_meta, dd_sz, mr.dim_desc.as_mut_ptr().cast::<u8>()),
                (
                    u16::from(mr.nrollups_meta),
                    rd_sz,
                    mr.rollup_def.as_mut_ptr().cast(),
                ),
            ] {
                if cnt > 0 {
                    if let Err(st) =
                        crate::f2::cube::read_bytes(dm_sec.cast(), doff, sz, dst.cast())
                            .map_err(|e| crate::status_of(err, Err(e)))
                    {
                        return st;
                    }
                    doff += sz;
                }
            }
        }
        {
            let l0_hi = (mr.hdr.flags & SIFT_SMETA_L0_OFF64) != 0;
            let l1_hi = (mr.hdr.flags & SIFT_SMETA_L1_OFF64) != 0;
            let ok = match open_footer_table(
                &mr.l0,
                mr.hdr.nl0_slices,
                lazy,
                l0_hi,
                Some(&mut mr.l0_off64),
                &mut mr.slices_off,
                &mut mr.slices,
            )
            .map_err(|e| crate::status_of(err, Err(e)))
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
                )
                .map_err(|e| crate::status_of(err, Err(e)))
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
                )
                .map_err(|e| crate::status_of(err, Err(e)))
            }) {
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
            return crate::status_of(
                err,
                sift_rs_f2a_scope_topk_open_blocks(
                    ptr::from_mut(mr),
                    topk_flags == SIFT_SEC_TOPK_BLOCKS64,
                    ok_out,
                ),
            );
        }
        if topk_flags != 0 && topk_flags != SIFT_SEC_LZ4 {
            return SiftStatus::Ok;
        }
        if topk_flags == SIFT_SEC_LZ4 && (flags & SIFT_SMETA_OPEN_LAZY_TOPK) != 0 {
            mr.topk_stored = mr.topk.len;
            mr.topk_cx = sift_host_current_mcxt();
            mr.topk_packed = true;
            *ok_out = true;
            return SiftStatus::Ok;
        }
        match topk_unpack(mr, topk_flags == SIFT_SEC_LZ4).map_err(|e| crate::status_of(err, Err(e)))
        {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
unsafe fn l2_find_ordinal(
    m: &SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
) -> Result<u32, sift_host::SiftError> {
    unsafe {
        let nf = (m.keydir.len / 8) as u32;
        let (mut lo, mut hi) = (0u32, nf);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let fence: i64 =
                crate::f2::cube::read_pod(ptr::from_ref(&m.keydir), u64::from(mid) * 8)?;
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
            let r = root_at(m, mid, dst)?;
            let rk = (*r).scope_key;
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
}
pub unsafe fn sift_rs_f2a_scope_l2_find_ord(
    m: &SiftScopeMetaC,
    scope_key: i64,
    out: *mut SiftScopeL2RootC,
    ord_out: *mut u32,
    res_out: *mut *const SiftScopeL2RootC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mr = m;
        let ord = l2_find_ordinal(mr, scope_key, out)?;
        sift_pg_base::guard::write_opt(ord_out, ord);
        if ord == u32::MAX {
            *res_out = ptr::null();
            return Ok(());
        }
        match root_at(mr, ord, out) {
            Ok(ptr_r) => {
                *res_out = ptr_r;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}
pub(crate) unsafe fn probe_optional_section(
    m: &SiftScopeMetaC,
    tag: u16,
) -> Result<Option<SiftScopeSectionC>, sift_host::SiftError> {
    let tr_sz = size_of::<SiftScopeTrailerC>() as u64;
    if m.len < tr_sz || (m.l1.p.is_null() && m.l1.read.is_null()) {
        return Ok(None);
    }
    let obj = SiftScopeSectionC {
        p: if !m.l1.p.is_null() {
            m.l1.p.wrapping_sub(m.l1.off as usize)
        } else {
            ptr::null()
        },
        len: m.len,
        off: 0,
        read: m.l1.read,
        arg: m.l1.arg,
    };
    // SAFETY: `obj` mirrors the valid object section backing `m` with length `m.len >= tr_sz`.
    let tr: SiftScopeTrailerC = unsafe { crate::f2::cube::read_pod(&obj, m.len - tr_sz)? };
    let dir_esz = size_of::<SiftScopeSecEntryC>() as u64;
    if tr.magic != SIFT_SMETA_META_MAGIC
        || (tr.nsec as usize) > SIFT_SCOPE_SECTIONS_CAP
        || tr.dir_off > m.len - tr_sz
        || m.len - tr_sz - tr.dir_off != u64::from(tr.nsec) * dir_esz
    {
        return Ok(None);
    }
    let mut dir_arr = [SiftScopeSecEntryC::default(); SIFT_SCOPE_SECTIONS_CAP];
    // SAFETY: `dir_arr` holds `SIFT_SCOPE_SECTIONS_CAP >= tr.nsec` entries and `tr.dir_off` is bounds-checked.
    unsafe {
        crate::f2::cube::read_bytes(
            &obj,
            tr.dir_off,
            u64::from(tr.nsec) * dir_esz,
            dir_arr.as_mut_ptr().cast(),
        )?;
    }
    let mut out = crate::f2::cube::empty_section();
    if section_find(
        &obj,
        tr.dir_off,
        &dir_arr[..tr.nsec as usize],
        tag,
        &mut out,
    ) {
        Ok(Some(out))
    } else {
        Ok(None)
    }
}
pub unsafe fn sift_rs_f2a_scope_root_ordinal(
    m: &SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ord_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mr, rr) = (m, &*r);
        match l2_find_ordinal(mr, rr.scope_key, ptr::null_mut()) {
            Ok(ord) => {
                *ord_out = ord;
                Ok(())
            }
            Err(e) => Err(e),
        }
    }
}
