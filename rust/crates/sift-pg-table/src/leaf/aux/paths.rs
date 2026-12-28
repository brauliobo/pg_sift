use crate::leaf::aux::*;
use sift_pg_base::guard::opt_slice;
struct PthCollectCtx {
    allowed: Vec<String>,
    out: Vec<String>,
}
unsafe fn pth_row_cb(ctx: *mut c_void, col_name: *const c_char, path_str: *const c_char) {
    unsafe {
        let (c, nm) = (&mut *ctx.cast::<PthCollectCtx>(), cstr_str(col_name));
        if c.allowed.iter().any(|a| a == nm) {
            c.out.push(cstr_str(path_str).to_owned());
        }
    }
}
pub unsafe fn pth_table_paths_try(
    rel: *mut sift_abi::HostRel,
    prid: u32,
    attno: i16,
    spec_of: *const c_char,
    out: &mut *mut c_char,
) -> Result<(), sift_host::SiftError> {
    let natts = rel_natts(rel)?;
    let mut ctx = PthCollectCtx {
        allowed: Vec::new(),
        out: Vec::new(),
    };
    for i in 1..=natts {
        if i == c_int::from(attno) {
            continue;
        }
        let (f, nm) = crate::leaf::def_att_info(rel, i)?;
        if (f & 12) == 12 && !nm.is_null() {
            ctx.allowed.push(unsafe { cstr_str(nm) }.to_owned());
        }
    }
    unsafe {
        sift_pg_base::guard::call_host(|__err| {
            sift_f2_pg_def_pth_op_try(SiftF2PgDefPthOpTryArgs {
                op: 5,
                rel,
                p0: pth_row_cb as *mut c_void,
                p1: ptr::from_mut(&mut ctx).cast(),
                a: 0,
                b: prid as i32,
                out0: ptr::null_mut(),
                out1: ptr::null_mut(),
                out_u64: ptr::null_mut(),
                out_b: ptr::null_mut(),
                err: __err,
            })
        })
    }?;
    if attno > 0 && !spec_of.is_null() && unsafe { *spec_of } != 0 {
        ctx.out.push(unsafe { cstr_str(spec_of) }.to_owned());
    }
    let joined = ctx.out.join(", ");
    let c_joined = CString::new(joined).unwrap_or_default();
    let mut eb = SiftErrBuf::default();
    let dup = unsafe { sift_r3_host_pstrdup_in_cur(c_joined.as_ptr(), &mut eb) };
    if dup.is_null() {
        return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
    }
    *out = dup;
    Ok(())
}
unsafe extern "C" fn take_paths_opt_cb(name: *const c_char, val: *const c_char, arg: *mut c_void) {
    unsafe {
        if cstr_str(name) == "paths" {
            {
                *arg.cast::<*const c_char>() = val
            };
        }
    }
}
pub unsafe fn pth_option_val_try(
    prid: u32,
    ov: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    let v: *const c_char =
        sift_pg_base::guard::host_out(ptr::null::<c_char>(), |output, eb| unsafe {
            sift_f2_pg_def_pth_op_try(SiftF2PgDefPthOpTryArgs {
                op: 6,
                rel: ptr::null_mut(),
                p0: (take_paths_opt_cb as *const c_void).cast_mut(),
                p1: ptr::from_mut(output).cast(),
                a: prid as i32,
                b: 0,
                out0: ptr::null_mut(),
                out1: ptr::null_mut(),
                out_u64: ptr::null_mut(),
                out_b: ptr::null_mut(),
                err: eb,
            })
        })?;
    *ov = v;
    Ok(())
}
pub unsafe fn pth_leaf_count_try(
    rel: *mut sift_abi::HostRel,
    store_p: *mut crate::types::CSiftF2Store,
    paths: *const c_char,
    on: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let store = unsafe { &mut *store_p };
    let sh: *mut c_void =
        (sift_pg_base::guard::host_out(ptr::null_mut::<u8>(), |output, eb| unsafe {
            sift_f2_pg_def_pth_op_try(SiftF2PgDefPthOpTryArgs {
                op: 7,
                rel,
                p0: store.cx.cast(),
                p1: paths.cast_mut().cast(),
                a: 1,
                b: 0,
                out0: ptr::from_mut(output).cast(),
                out1: ptr::null_mut(),
                out_u64: ptr::null_mut(),
                out_b: ptr::null_mut(),
                err: eb,
            })
        })?)
        .cast();
    store.paths = sh;
    let mut n = 0;
    for a in 1..=store.natts {
        let (f, _) = crate::leaf::def_att_info(rel, a)?;
        if (f & 4) != 0 {
            n += unsafe { sift_col_shred_nleaves(sh, a) };
        }
    }
    *on = n;
    Ok(())
}
pub unsafe fn pth_validate_spec_try(
    rel: *mut sift_abi::HostRel,
    paths: *const c_char,
    tot: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    let cur = unsafe { sift_r3_mcxt_current() };
    let cx = crate::leaf::alloc_mcxt(cur, c"sift_table paths check")?;
    let old = unsafe { sift_r3_mcxt_switch(cx.cast()) };
    let res = (|| -> Result<c_int, SiftError> {
        let mut sh: *mut c_void = core::ptr::null_mut();
        if !paths.is_null() {
            unsafe {
                sift_pg_base::guard::call_host(|__err| {
                    sift_f2_pg_def_pth_op_try(SiftF2PgDefPthOpTryArgs {
                        op: 7,
                        rel,
                        p0: cx,
                        p1: paths.cast_mut().cast(),
                        a: 0,
                        b: 0,
                        out0: ptr::from_mut(&mut sh).cast(),
                        out1: ptr::null_mut(),
                        out_u64: ptr::null_mut(),
                        out_b: ptr::null_mut(),
                        err: __err,
                    })
                })
            }?;
        }
        let natts = rel_natts(rel)?;
        let mut n = 0;
        for a in 1..=natts {
            let (f, nm) = crate::leaf::def_att_info(rel, a)?;
            if (f & 4) == 0 {
                continue;
            }
            let k = if sh.is_null() {
                0
            } else {
                unsafe { sift_col_shred_nleaves(sh, a) }
            };
            if k > 0 {
                let mut metas = Vec::with_capacity(k as usize);
                for i in 0..k {
                    let mut d: sift_abi::ffi::CSiftColDef = unsafe { core::mem::zeroed() };
                    unsafe { sift_col_shred_leaf(sh, a, i, ptr::from_mut(&mut d).cast()) };
                    metas.push(CR3PathDefMeta {
                        path: d.path,
                        name: nm,
                        kind: d.kind,
                        store: d.store,
                        col_type: d.col_type,
                        flags: u32::from(d.flags),
                        parent: d.parent,
                    });
                }
                unsafe {
                    sift_rs_tbl_f2_paths_distinct(rel, opt_slice(metas.as_ptr(), k as usize), k, nm)
                }?;
            }
            n += 1 + k;
        }
        Ok(n)
    })();
    unsafe {
        sift_r3_mcxt_switch(old);
        pg_mcxt_delete(cx.cast());
    }
    *tot = res?;
    Ok(())
}
pub unsafe fn pth_leaf_meta(
    s: &crate::types::CSiftF2Store,
    leaf: c_int,
    is_p: &mut bool,
    m: &mut CR3PathDefMeta,
) {
    unsafe {
        let ip = leaf_is_path(s, leaf);
        *is_p = ip;
        if ip {
            let d = &*s.path_def.add(leaf as usize);
            *m = CR3PathDefMeta {
                path: d.path,
                name: d.name,
                kind: d.kind,
                store: d.store,
                col_type: d.r#type,
                flags: u32::from(d.flags),
                parent: d.parent,
            };
        }
    }
}
pub unsafe fn pth_changed_try(rel: *mut sift_abi::HostRel) -> Result<(), sift_host::SiftError> {
    unsafe { crate::leaf::ddl::ddl_flush_all_slabs_try(rel) }?;
    let rid = crate::leaf::rel_id(rel);
    unsafe { sift_f2_rel_invalidate(rid) };
    unsafe { sift_r3_stage_note_uncommitted_layout(rel) }?;
    Ok(())
}
pub unsafe fn pth_add_leaves_try(
    rel: *mut sift_abi::HostRel,
    store: &mut crate::types::CSiftF2Store,
    a: c_int,
    n: c_int,
    ko: &mut c_int,
    nm: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    let k = unsafe { sift_col_shred_nleaves(store.paths, a) };
    let (_, name) = crate::leaf::def_att_info(rel, a)?;
    unsafe { *store.path_first.add(a as usize) = if k > 0 { n } else { -1 } };
    for i in 0..k {
        let idx = (n + i) as usize;
        let d = unsafe { &mut *store.path_def.add(idx) };
        unsafe { sift_col_shred_leaf(store.paths, a, i, ptr::from_mut(d).cast()) };
        let old_cx = unsafe { sift_r3_mcxt_switch(store.cx) };
        let mut eb = SiftErrBuf::default();
        let dup_name = unsafe { sift_r3_host_pstrdup_in_cur(name, &mut eb) };
        unsafe { sift_r3_mcxt_switch(old_cx) };
        if dup_name.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        d.id = (n + i) as i16;
        d.attno = a as i16;
        d.name = dup_name;
        d.parent = if d.parent < 0 {
            -1
        } else {
            (n as i16) + d.parent
        };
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
    *ko = k;
    *nm = name;
    Ok(())
}
pub unsafe fn pth_ready_try(
    rel: *mut sift_abi::HostRel,
    store_p: *mut crate::types::CSiftF2Store,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let store = &*store_p;
        let cur = sift_r3_mcxt_current();
        let snap = sift_plan_cache_get(rel, cur);
        let x = &mut *tbl_extra(&*store_p);
        if x.path_parts.is_null() {
            sift_pg_base::host_result!(sift_host_mcxt_register_cb(
                store.cx,
                sift_rs_f2_path_ready_drop,
                store_p.cast()
            ))?;
            x.path_parts = store_p.cast();
        }
        let s = &*snap;
        let mut all_ok = true;
        for i in 0..s.npartitions.max(0) as usize {
            if !all_ok {
                break;
            }
            let (pl, pid) = (&*s.partlists.add(i), (*s.partitions.add(i)).part_id as u32);
            for k in 0..pl.nparts.max(0) as usize {
                if !all_ok {
                    break;
                }
                let d = &*pl.parts.add(k);
                if sift_rs_f2_path_ready_has(store_p, d.part_gen) {
                    continue;
                }
                let tmp = crate::leaf::alloc_mcxt(cur, c"sift table path parts check")?;
                let old = sift_r3_mcxt_switch(tmp.cast());
                let chk_res = (|| -> Result<bool, SiftError> {
                    let mut part = ptr::null_mut();
                    sift_r3_part_open_desc(rel, ptr::from_ref(d).cast(), pid, &mut part)?;
                    let map_raw = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                        sift_rs_tbl_f2_build_col_map(store_p, rel, part, tmp.cast(), output, eb)
                    })?;
                    let mut ready = true;
                    if !map_raw.is_null() {
                        let m = &*map_raw.cast::<CSiftF2ColMap>();
                        for c in 0..store.ncols.max(0) as usize {
                            if *m.phys_col.add(c) < 0 && leaf_is_path(store, c as c_int) {
                                ready = false;
                                break;
                            }
                        }
                    }
                    Ok(ready)
                })();
                sift_r3_mcxt_switch(old);
                pg_mcxt_delete(tmp.cast());
                if chk_res? {
                    sift_rs_f2_path_ready_put(store_p, d.part_gen);
                } else {
                    all_ok = false;
                }
            }
        }
        *out = all_ok;
        Ok(())
    }
}
/* ---- Wide Blob host hooks ---- */
pub unsafe fn blob_read_extents_try(
    rel: *mut sift_abi::HostRel,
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
                    let rname = cstr_str(sift_r3_host_rel_name(rel));
                    let msg = CString::new(format!(
                        "a wide value of table \"{rname}\" has an extent past the last block"
                    ))
                    .unwrap_or_default();
                    aux_damage_other_try(msg.as_ptr())?;
                }
                let blk = ex.start + b;
                let n = (target - done).min(SIFT_PAGE_PAYLOAD as u64) as u32;
                let (mut buf, mut page) = (0i32, ptr::null_mut());
                (sift_f2_pg_blk_read_try(rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page))?;
                let exp = sift_f2_pg_page_expect_try(
                    rel,
                    page,
                    blk,
                    u16::from(SIFT_PT_DATA),
                    page_gen,
                    0,
                );
                if let Err(e) = exp {
                    sift_f2_pg_buf_unlock_release(buf);
                    return Err(e);
                }
                let pd_lower = *page.add(12).cast::<u16>();
                let used = u32::from(pd_lower.saturating_sub(SIFT_PAGE_HDR_SIZE as u16));
                if used < n {
                    sift_f2_pg_buf_unlock_release(buf);
                    let rname = cstr_str(sift_r3_host_rel_name(rel));
                    let msg = CString::new(format!(
                        "a wide value of table \"{rname}\" is longer than its page"
                    ))
                    .unwrap_or_default();
                    aux_damage_other_try(msg.as_ptr())?;
                }
                ptr::copy_nonoverlapping(
                    page.add(SIFT_PAGE_HDR_SIZE),
                    dst.add(done as usize),
                    n as usize,
                );
                sift_f2_pg_buf_unlock_release(buf);
                done += u64::from(n);
            }
        }
        *done_out = done;
        Ok(())
    }
}
pub unsafe fn blob_decompress_datum_try(
    rel: *mut sift_abi::HostRel,
    stored: *const u8,
    slen: u32,
    rlen: u32,
    is_lz4: bool,
    cx: *mut sift_abi::HostMemCtx,
    out: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let raw = sift_host_alloc(cx, ptr::null_mut(), rlen as usize, 8, false, &mut eb);
        if raw.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        if !is_lz4 {
            ptr::copy_nonoverlapping(stored, raw.cast(), rlen as usize);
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
                let rname = cstr_str(sift_r3_host_rel_name(rel));
                let msg = CString::new(format!(
                    "a wide value of table \"{rname}\" does not decompress"
                ))
                .unwrap_or_default();
                aux_damage_other_try(msg.as_ptr())?;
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
