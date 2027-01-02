use crate::leaf::aux::*;
use core::ffi::CStr;
use sift_pg_base::guard::opt_slice;
struct PthCollectCtx {
    allowed: Vec<String>,
    out: Vec<String>,
}
unsafe extern "C" fn pth_row_cb(ctx: *mut u8, col_name: *const c_char, path_str: *const c_char) {
    unsafe {
        let (c, nm) = (&mut *ctx.cast::<PthCollectCtx>(), cstr_str(col_name));
        if c.allowed.iter().any(|a| a == nm) {
            c.out.push(cstr_str(path_str).to_owned());
        }
    }
}
pub fn pth_table_paths_try(
    rel: &sift_abi::HostRel,
    prid: u32,
    attno: i16,
    spec_of: Option<&CStr>,
) -> Result<Option<CString>, SiftError> {
    let natts = rel_natts(rel)?;
    let mut ctx = PthCollectCtx { allowed: Vec::new(), out: Vec::new() };
    for i in 1..=natts {
        if i == c_int::from(attno) {
            continue;
        }
        let (f, nm) = crate::leaf::def_att_info(rel, i)?;
        if (f & 12) == 12 {
            ctx.allowed.push(unsafe { cstr_str(nm.as_ptr()) }.to_owned());
        }
    }
    crate::f2::pg::table_paths(prid, pth_row_cb, ptr::from_mut(&mut ctx).cast())?;
    if let Some(spec) = spec_of.filter(|s| attno > 0 && !s.is_empty()) {
        ctx.out.push(spec.to_str().unwrap_or("").to_owned());
    }
    let joined = ctx.out.join(", ");
    if joined.is_empty() {
        return Ok(None);
    }
    CString::new(joined).map(Some).map_err(|_| SiftError::invalid("invalid path definition"))
}
unsafe extern "C" fn take_paths_opt_cb(name: *const c_char, val: *const c_char, arg: *mut u8) {
    unsafe {
        if cstr_str(name) == "paths" {
            *arg.cast::<Option<CString>>() = (!val.is_null()).then(|| CStr::from_ptr(val).to_owned());
        }
    }
}
pub fn pth_option_val_try(prid: u32) -> Result<Option<CString>, SiftError> {
    let mut v = None;
    crate::f2::pg::read_options(prid, take_paths_opt_cb, ptr::from_mut(&mut v).cast())?;
    Ok(v)
}
pub fn pth_leaf_count_try(
    rel: &HostRel,
    store: &mut CSiftF2Store,
    paths: Option<&core::ffi::CStr>,
) -> Result<c_int, SiftError> {
    let Some(paths) = paths else {
        return Ok(0);
    };
    let sh = crate::f2::pg::shred_create_host(rel.as_ptr(), store.cx.cast(), paths.as_ptr(), true)?;
    store.paths = sh.cast();
    let mut n = 0;
    for a in 1..=store.natts {
        let (f, _) = crate::leaf::def_att_info(rel, a)?;
        if (f & 4) != 0 {
            n += unsafe { sift_col_shred_nleaves(&*sh.cast(), a) };
        }
    }
    Ok(n)
}
pub fn pth_validate_spec_try(rel: &HostRel, paths: Option<&core::ffi::CStr>) -> Result<c_int, SiftError> {
    let cur = unsafe { &*sift_r3_mcxt_current() };
    let tmp = PgMemCtx::growing(cur, c"sift_table paths check")?;
    tmp.mcxt().switch(|| {
        let sh = paths
            .map(|paths| crate::f2::pg::shred_create_host(rel.as_ptr(), tmp.mcxt().as_ptr(), paths.as_ptr(), false))
            .transpose()?
            .and_then(|sh| unsafe { sh.cast::<sift_pg_col::host::types::SiftColShredAdapter>().as_ref() });
        let natts = rel_natts(rel)?;
        let mut n = 0;
        for a in 1..=natts {
            let (f, nm) = crate::leaf::def_att_info(rel, a)?;
            if (f & 4) == 0 {
                continue;
            }
            n += 1;
            let Some(sh) = sh else { continue };
            let k = sift_col_shred_nleaves(sh, a);
            if k > 0 {
                let mut metas = Vec::with_capacity(k as usize);
                for i in 0..k {
                    let mut d = crate::types::CColDef::new_zeroed();
                    unsafe { sift_col_shred_leaf(sh, a, i, &mut *ptr::from_mut(&mut d).cast()) };
                    d.name = nm.as_ptr();
                    metas.push(d);
                }
                sift_rs_tbl_f2_paths_distinct(rel, &metas, Some(nm))?;
            }
            n += k;
        }
        Ok(n)
    })
}
pub fn pth_changed_try(rel: &sift_abi::HostRel) -> Result<(), sift_host::SiftError> {
    crate::leaf::ddl::ddl_flush_all_slabs_try(rel)?;
    let rid = crate::leaf::rel_id(rel);
    sift_f2_rel_invalidate(rid);
    { sift_r3_stage_note_uncommitted_layout(rel) }?;
    Ok(())
}
pub fn pth_add_leaves_try(
    rel: &sift_abi::HostRel,
    store: &mut crate::types::CSiftF2Store,
    a: c_int,
    n: c_int,
) -> Result<c_int, SiftError> {
    unsafe {
        use sift_pg_base::guard::opt_slice_mut;
        let k = sift_col_shred_nleaves(&*store.paths.cast(), a);
        let (_, name) = crate::leaf::def_att_info(rel, a)?;
        let cap = (n + k).max(0) as usize;
        opt_slice_mut(store.path_first, a as usize + 1)[a as usize] = if k > 0 { n } else { -1 };
        let path_defs = opt_slice_mut(store.path_def, cap);
        let leaf_attnos = opt_slice_mut(store.leaf_attno, cap);
        let kinds = opt_slice_mut(store.kinds, cap);
        let hints = opt_slice_mut(store.hints, cap);
        let scales = opt_slice_mut(store.scales, cap);
        let parents = opt_slice_mut(store.parent, cap);
        for i in 0..k {
            let idx = (n + i) as usize;
            let d = &mut path_defs[idx];
            sift_col_shred_leaf(&*store.paths.cast(), a, i, &mut *ptr::from_mut(d).cast());
            let _old_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(store.cx);
            let mut eb = SiftErrBuf::default();
            let dup_name = sift_r3_host_pstrdup_in_cur(name.as_ptr(), &mut eb);
            drop(_old_cx_mcxt);
            if dup_name.is_null() {
                return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
            }
            d.id = (n + i) as i16;
            d.attno = a as i16;
            d.name = dup_name;
            d.parent = if d.parent < 0 { -1 } else { (n as i16) + d.parent };
            leaf_attnos[idx] = a as i16;
            (kinds[idx], hints[idx]) = column_encoding(&*ptr::from_ref(d).cast());
            scales[idx] = d.scale;
            parents[idx] = d.parent;
            if d.kind == SIFT_COLK_GROUP {
                store.has_groups = true;
            }
        }
        if k > 0 {
            sift_rs_tbl_f2_paths_distinct(rel, &path_defs[n as usize..cap], Some(name))?;
        }
        Ok(n + k)
    }
}
pub fn pth_ready_try(rel: &HostRel, store: &CSiftF2Store) -> Result<bool, SiftError> {
    unsafe {
        let cur = sift_r3_mcxt_current();
        let snap = sift_plan_cache_get(rel.as_ptr(), cur);
        let extra = &mut *tbl_extra(store).get();
        if extra.path_parts.is_null() {
            extra.path_parts = sift_pg_base::pg::mcxt::pg_own_box(store.cx, std::collections::HashSet::new())?.0;
        }
        let ready_parts = extra.path_parts;
        let s = &*snap;

        for i in 0..s.npartitions() {
            let pid = s.partitions()[i].part_id as u32;
            for d in &s.parts_vec(rel, i)? {
                if (*ready_parts).contains(&d.part_gen) {
                    continue;
                }
                let tmp = PgMemCtx::growing(&*cur, c"sift table path parts check")?;
                let ready = tmp.mcxt().switch(|| -> Result<bool, SiftError> {
                    let part = sift_r3_part_open_desc(rel, *ptr::from_ref(d).cast(), pid)?;
                    let Some(map) = ddl_build_col_map_try(store, rel, &part, tmp.mcxt())? else { return Ok(true) };
                    let m = &*map.as_ptr();
                    Ok(!paths_missing(store, m.slices().phys_col))
                })?;
                if !ready {
                    return Ok(false);
                }
                (*ready_parts).insert(d.part_gen);
            }
        }
        Ok(true)
    }
}
/* ---- Wide Blob host hooks ---- */
pub fn blob_read_extents_try(
    rel: &sift_abi::HostRel,
    page_gen: u64,
    exts: &[CSiftExtent],
    dst: &mut [u8],
) -> Result<usize, sift_host::SiftError> {
    unsafe {
        let (mut done, target) = (0usize, dst.len());
        for &ex in exts {
            for b in 0..ex.nblocks {
                if done >= target {
                    break;
                }
                if ex.nblocks > INVALID_BLOCK_NUMBER - ex.start {
                    let rname = cstr_str(sift_r3_host_rel_name(rel.as_ptr()));
                    let msg =
                        CString::new(format!("a wide value of table \"{rname}\" has an extent past the last block"))
                            .unwrap_or_default();
                    crate::leaf::cd_report_err(crate::leaf::CdError::Damage, &msg)?;
                }
                let blk = ex.start + b;
                let n = (target - done).min(SIFT_PAGE_PAYLOAD as usize);
                let (mut buf, mut page) = (0i32, ptr::null_mut());
                (sift_f2_pg_blk_read_try(rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page))?;
                let exp = sift_f2_pg_page_expect_try(rel, page, blk, u16::from(SIFT_PT_DATA), page_gen, 0);
                if let Err(e) = exp {
                    sift_f2_pg_buf_unlock_release(buf);
                    return Err(e);
                }
                let page_bytes = &*page.cast::<[u8; sift_abi::SIFT_RS_BLCKSZ]>();
                let pd_lower = u16::from_ne_bytes([page_bytes[12], page_bytes[13]]);
                let used = usize::from(pd_lower.saturating_sub(SIFT_PAGE_HDR_SIZE as u16));
                if used < n {
                    sift_f2_pg_buf_unlock_release(buf);
                    let rname = cstr_str(sift_r3_host_rel_name(rel.as_ptr()));
                    let msg = CString::new(format!("a wide value of table \"{rname}\" is longer than its page"))
                        .unwrap_or_default();
                    crate::leaf::cd_report_err(crate::leaf::CdError::Damage, &msg)?;
                }
                dst[done..done + n].copy_from_slice(&page_bytes[SIFT_PAGE_HDR_SIZE..SIFT_PAGE_HDR_SIZE + n]);
                sift_f2_pg_buf_unlock_release(buf);
                done += n;
            }
        }
        Ok(done)
    }
}
pub fn blob_decompress_datum_try(
    rel: &sift_abi::HostRel,
    stored: &[u8],
    rlen: u32,
    is_lz4: bool,
    cx: sift_pg_base::pg::McxtRef<'_>,
) -> Result<usize, sift_host::SiftError> {
    if !is_lz4 {
        return Ok(cx.alloc_slice(stored)?.as_ptr() as usize);
    }
    let raw = cx.alloc_zeroed_slice::<u8>(rlen as usize)?.as_mut_ptr();
    unsafe {
        if !sift_colz_available(c_int::from(SIFT_CC_ALG_LZ4)) {
            return Err(raise_pg_err(
                TABLE_ERR_FEATURE_NOT_SUPPORTED,
                "wide blob requires LZ4 compression support",
                None,
                None,
            ));
        }
        if !(sift_colz_decompress(
            c_int::from(SIFT_CC_ALG_LZ4),
            stored.as_ptr().cast(),
            stored.len(),
            raw.cast(),
            rlen as usize,
        )) {
            let rname = cstr_str(sift_r3_host_rel_name(rel.as_ptr()));
            let msg =
                CString::new(format!("a wide value of table \"{rname}\" does not decompress")).unwrap_or_default();
            crate::leaf::cd_report_err(crate::leaf::CdError::Damage, &msg)?;
        }
    }
    Ok(raw as usize)
}
