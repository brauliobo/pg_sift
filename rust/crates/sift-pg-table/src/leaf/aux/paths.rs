use crate::leaf::aux::*;
use core::ffi::CStr;
use sift_pg_base::guard::opt_slice;
struct PthCollectCtx {
    allowed: Vec<String>,
    out: Vec<String>,
}
unsafe extern "C" fn pth_row_cb(ctx: *mut c_void, col_name: *const c_char, path_str: *const c_char) {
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
        if (f & 12) == 12 && !nm.is_null() {
            ctx.allowed.push(unsafe { cstr_str(nm) }.to_owned());
        }
    }
    def_pth_op(&mut CSiftF2PgIo {
        p0: rel.as_ptr().cast(),
        p1: pth_row_cb as *mut c_void,
        p2: ptr::from_mut(&mut ctx).cast(),
        a: 5,
        c: prid,
        ..Default::default()
    })?;
    if let Some(spec) = spec_of.filter(|s| attno > 0 && !s.is_empty()) {
        ctx.out.push(spec.to_str().unwrap_or("").to_owned());
    }
    let joined = ctx.out.join(", ");
    if joined.is_empty() {
        return Ok(None);
    }
    CString::new(joined).map(Some).map_err(|_| SiftError::invalid("invalid path definition"))
}
unsafe extern "C" fn take_paths_opt_cb(name: *const c_char, val: *const c_char, arg: *mut c_void) {
    unsafe {
        if cstr_str(name) == "paths" {
            *arg.cast::<Option<CString>>() = (!val.is_null()).then(|| CStr::from_ptr(val).to_owned());
        }
    }
}
pub fn pth_option_val_try(prid: u32) -> Result<Option<CString>, SiftError> {
    let mut v = None;
    def_pth_op(&mut CSiftF2PgIo {
        p1: (take_paths_opt_cb as *const c_void).cast_mut(),
        p2: ptr::from_mut(&mut v).cast(),
        a: 6,
        b: prid,
        ..Default::default()
    })?;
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
    let mut sh = ptr::null_mut::<c_void>();
    def_pth_op(&mut CSiftF2PgIo {
        p0: rel.as_ptr().cast(),
        p1: store.cx.cast(),
        p2: paths.as_ptr().cast_mut().cast(),
        p3: ptr::from_mut(&mut sh).cast(),
        a: 7,
        b: 1,
        ..Default::default()
    })?;
    store.paths = sh;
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
        let mut sh: *mut c_void = core::ptr::null_mut();
        if let Some(paths) = paths {
            def_pth_op(&mut CSiftF2PgIo {
                p0: rel.as_ptr().cast(),
                p1: tmp.mcxt().as_ptr().cast(),
                p2: paths.as_ptr().cast_mut().cast(),
                p3: ptr::from_mut(&mut sh).cast(),
                a: 7,
                ..Default::default()
            })?;
        }
        let natts = rel_natts(rel)?;
        let mut n = 0;
        for a in 1..=natts {
            let (f, nm) = crate::leaf::def_att_info(rel, a)?;
            if (f & 4) == 0 {
                continue;
            }
            let k = if sh.is_null() { 0 } else { unsafe { sift_col_shred_nleaves(&*sh.cast(), a) } };
            if k > 0 {
                let mut metas = Vec::with_capacity(k as usize);
                for i in 0..k {
                    let mut d = crate::types::CColDef::new_zeroed();
                    unsafe { sift_col_shred_leaf(&*sh.cast(), a, i, &mut *ptr::from_mut(&mut d).cast()) };
                    d.name = nm;
                    metas.push(d);
                }
                unsafe {
                    let nm = (!nm.is_null()).then(|| core::ffi::CStr::from_ptr(nm));
                    sift_rs_tbl_f2_paths_distinct(rel, &metas, nm)
                }?;
            }
            n += 1 + k;
        }
        Ok(n)
    })
}
pub unsafe fn pth_changed_try(rel: &sift_abi::HostRel) -> Result<(), sift_host::SiftError> {
    unsafe { crate::leaf::ddl::ddl_flush_all_slabs_try(rel) }?;
    let rid = crate::leaf::rel_id(rel);
    unsafe { sift_f2_rel_invalidate(rid) };
    unsafe { sift_r3_stage_note_uncommitted_layout(rel.as_ptr()) }?;
    Ok(())
}
pub unsafe fn pth_add_leaves_try(
    rel: &sift_abi::HostRel,
    store: &mut crate::types::CSiftF2Store,
    a: c_int,
    n: c_int,
) -> Result<c_int, SiftError> {
    let k = unsafe { sift_col_shred_nleaves(&*store.paths.cast(), a) };
    let (_, name) = crate::leaf::def_att_info(rel, a)?;
    unsafe { *store.path_first.add(a as usize) = if k > 0 { n } else { -1 } };
    for i in 0..k {
        let idx = (n + i) as usize;
        let d = unsafe { &mut *store.path_def.add(idx) };
        unsafe { sift_col_shred_leaf(&*store.paths.cast(), a, i, &mut *ptr::from_mut(d).cast()) };
        let _old_cx_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(store.cx) };
        let mut eb = SiftErrBuf::default();
        let dup_name = unsafe { sift_r3_host_pstrdup_in_cur(name, &mut eb) };
        drop(_old_cx_mcxt);
        if dup_name.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        d.id = (n + i) as i16;
        d.attno = a as i16;
        d.name = dup_name;
        d.parent = if d.parent < 0 { -1 } else { (n as i16) + d.parent };
        unsafe {
            *store.leaf_attno.add(idx) = a as i16;
            *store.kinds.add(idx) = sift_f2_def_kind(ptr::from_ref(d).cast());
            *store.hints.add(idx) = sift_f2_def_hint(ptr::from_ref(d).cast());
            *store.scales.add(idx) = d.scale;
            *store.parent.add(idx) = d.parent;
        }
        if d.kind == SIFT_COLK_GROUP {
            store.has_groups = true;
        }
    }
    if k > 0 {
        unsafe {
            let defs = opt_slice(store.path_def.add(n as usize), k as usize);
            let name = (!name.is_null()).then(|| CStr::from_ptr(name));
            sift_rs_tbl_f2_paths_distinct(rel, defs, name)?;
        }
    }
    Ok(n + k)
}
pub unsafe fn pth_ready_try(rel: &HostRel, store: &CSiftF2Store) -> Result<bool, SiftError> {
    unsafe {
        let cur = sift_r3_mcxt_current();
        let snap = sift_plan_cache_get(rel.as_ptr(), cur);
        let extra = &mut *tbl_extra(store);
        if extra.path_parts.is_null() {
            extra.path_parts = sift_pg_base::pg::mcxt::pg_own_box(store.cx, std::collections::HashSet::new())?.0;
        }
        let ready_parts = extra.path_parts;
        let s = &*snap;

        for i in 0..s.npartitions() {
            let pid = (*s.partitions.add(i)).part_id as u32;
            for d in &s.parts_vec(rel, i)? {
                if (*ready_parts).contains(&d.part_gen) {
                    continue;
                }
                let tmp = PgMemCtx::growing(&*cur, c"sift table path parts check")?;
                let ready = tmp.mcxt().switch(|| -> Result<bool, SiftError> {
                    let mut part = ptr::null_mut();
                    sift_r3_part_open_desc(rel.as_ptr(), ptr::from_ref(d).cast(), pid, &mut part)?;
                    let Some(map) = ddl_build_col_map_try(store, rel, &*part, tmp.mcxt())? else { return Ok(true) };
                    let m = &*map.as_ptr();
                    Ok(!paths_missing(store, opt_slice(m.phys_col, usize::from(m.cur_ncols))))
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
pub unsafe fn blob_read_extents_try(
    rel: &sift_abi::HostRel,
    page_gen: u64,
    exts: *const CSiftExtent,
    ne: u16,
    slen: u32,
    dst: *mut u8,
    done_out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut done, target) = (0u64, u64::from(slen));
        for &ex in opt_slice(exts, usize::from(ne)) {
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
                let n = (target - done).min(SIFT_PAGE_PAYLOAD as u64) as u32;
                let (mut buf, mut page) = (0i32, ptr::null_mut());
                (sift_f2_pg_blk_read_try(rel.as_ptr(), blk, BUFFER_LOCK_SHARE, &mut buf, &mut page))?;
                let exp = sift_f2_pg_page_expect_try(rel.as_ptr(), page, blk, u16::from(SIFT_PT_DATA), page_gen, 0);
                if let Err(e) = exp {
                    sift_f2_pg_buf_unlock_release(buf);
                    return Err(e);
                }
                let pd_lower = page.add(12).cast::<u16>().read_unaligned();
                let used = u32::from(pd_lower.saturating_sub(SIFT_PAGE_HDR_SIZE as u16));
                if used < n {
                    sift_f2_pg_buf_unlock_release(buf);
                    let rname = cstr_str(sift_r3_host_rel_name(rel.as_ptr()));
                    let msg = CString::new(format!("a wide value of table \"{rname}\" is longer than its page"))
                        .unwrap_or_default();
                    crate::leaf::cd_report_err(crate::leaf::CdError::Damage, &msg)?;
                }
                sift_pg_base::guard::copy_opt(page.add(SIFT_PAGE_HDR_SIZE), dst.add(done as usize), n as usize);
                sift_f2_pg_buf_unlock_release(buf);
                done += u64::from(n);
            }
        }
        *done_out = done;
        Ok(())
    }
}
pub unsafe fn blob_decompress_datum_try(
    rel: &sift_abi::HostRel,
    stored: *const u8,
    slen: u32,
    rlen: u32,
    is_lz4: bool,
    cx: sift_pg_base::pg::McxtRef<'_>,
    out: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let raw = sift_host_alloc(cx.as_ptr(), ptr::null_mut(), rlen as usize, 8, false, &mut eb);
        if raw.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        if !is_lz4 {
            sift_pg_base::guard::copy_opt(stored, raw.cast(), rlen as usize);
        } else {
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
                stored.cast(),
                slen as usize,
                raw.cast(),
                rlen as usize,
            )) {
                let rname = cstr_str(sift_r3_host_rel_name(rel.as_ptr()));
                let msg =
                    CString::new(format!("a wide value of table \"{rname}\" does not decompress")).unwrap_or_default();
                crate::leaf::cd_report_err(crate::leaf::CdError::Damage, &msg)?;
            }
        }
        *out = raw as usize;
        Ok(())
    }
}
pub unsafe fn blob_ext_vec_add_try(
    r: *mut crate::leaf::CExtVec,
    e: *const CSiftExtent,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_ext_vec_add(r.cast(), e.cast()) };
    Ok(())
}
