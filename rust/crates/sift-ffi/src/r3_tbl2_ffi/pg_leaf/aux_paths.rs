use super::*;

struct PthCollectCtx {
    allowed: Vec<String>,
    out: Vec<String>,
}

unsafe extern "C" fn pth_row_cb(
    ctx: *mut c_void,
    col_name: *const c_char,
    path_str: *const c_char,
) {
    let c = unsafe { &mut *ctx.cast::<PthCollectCtx>() };
    let nm = unsafe { cstr_str(col_name) };
    if c.allowed.iter().any(|a| a == nm) {
        c.out.push(unsafe { cstr_str(path_str) }.to_owned());
    }
}

pub(crate) unsafe fn pth_table_paths_try(
    rel: *mut c_void,
    prid: u32,
    attno: i16,
    spec_of: *const c_char,
    out: *mut *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let natts = rel_natts(rel)?;
        let mut ctx = PthCollectCtx {
            allowed: Vec::new(),
            out: Vec::new(),
        };
        for i in 1..=natts {
            if i == c_int::from(attno) {
                continue;
            }
            let (f, nm) = crate::r3_tbl2_ffi::pg_leaf::def_att_info(rel, i)?;
            if (f & 12) == 12 && !nm.is_null() {
                ctx.allowed.push(unsafe { cstr_str(nm) }.to_owned());
            }
        }
        host_try(|eb| unsafe {
            sift_f2_pg_def_pth_op_try(
                5,
                rel,
                pth_row_cb as *mut c_void,
                ptr::from_mut(&mut ctx).cast(),
                0,
                prid as c_int,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                eb,
            )
        })?;
        if attno > 0 && !spec_of.is_null() && unsafe { *spec_of } != 0 {
            ctx.out.push(unsafe { cstr_str(spec_of) }.to_owned());
        }
        let joined = ctx.out.join(", ");
        let c_joined = CString::new(joined).unwrap_or_default();
        let mut eb = SiftErrBuf::zeroed();
        let dup = unsafe { sift_r3_host_pstrdup_in_cur(c_joined.as_ptr(), &mut eb) };
        if dup.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        unsafe { *out = dup };
        Ok(())
    })
}

unsafe extern "C" fn take_paths_opt_cb(name: *const c_char, val: *const c_char, arg: *mut c_void) {
    if unsafe { cstr_str(name) } == "paths" {
        unsafe { *arg.cast::<*const c_char>() = val };
    }
}

pub(crate) unsafe fn pth_option_val_try(
    prid: u32,
    ov: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut v: *const c_char = ptr::null();
        host_try(|eb| unsafe {
            sift_f2_pg_def_pth_op_try(
                6,
                ptr::null_mut(),
                (take_paths_opt_cb as *const c_void).cast_mut(),
                ptr::from_mut(&mut v).cast(),
                prid as c_int,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                eb,
            )
        })?;
        unsafe { *ov = v };
        Ok(())
    })
}

pub(crate) unsafe fn pth_leaf_count_try(
    rel: *mut c_void,
    store_p: *mut c_void,
    paths: *const c_char,
    on: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let store = unsafe { &mut *store_p.cast::<CSiftF2Store>() };
        let mut sh: *mut c_void = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_f2_pg_def_pth_op_try(
                7,
                rel,
                store.cx.cast(),
                paths.cast_mut().cast(),
                1,
                0,
                ptr::from_mut(&mut sh).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                eb,
            )
        })?;
        store.paths = sh;
        let mut n = 0;
        for a in 1..=store.natts {
            let (f, _) = crate::r3_tbl2_ffi::pg_leaf::def_att_info(rel, a)?;
            if (f & 4) != 0 {
                n += unsafe { sift_col_shred_nleaves(sh.cast(), a) };
            }
        }
        unsafe { *on = n };
        Ok(())
    })
}

pub(crate) unsafe fn pth_validate_spec_try(
    rel: *mut c_void,
    paths: *const c_char,
    tot: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let cur = unsafe { sift_r3_mcxt_current() };
        let cx = crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt(cur, c"sift_table paths check")?;
        let old = unsafe { sift_r3_mcxt_switch(cx) };
        let res = (|| -> Result<c_int, SiftError> {
            let mut sh: *mut c_void = ptr::null_mut();
            if !paths.is_null() {
                host_try(|eb| unsafe {
                    sift_f2_pg_def_pth_op_try(
                        7,
                        rel,
                        cx,
                        paths.cast_mut().cast(),
                        0,
                        0,
                        ptr::from_mut(&mut sh).cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        eb,
                    )
                })?;
            }
            let natts = rel_natts(rel)?;
            let mut n = 0;
            for a in 1..=natts {
                let (f, nm) = crate::r3_tbl2_ffi::pg_leaf::def_att_info(rel, a)?;
                if (f & 4) == 0 {
                    continue;
                }
                let k = if sh.is_null() {
                    0
                } else {
                    unsafe { sift_col_shred_nleaves(sh.cast(), a) }
                };
                if k > 0 {
                    let mut metas = Vec::with_capacity(k as usize);
                    for i in 0..k {
                        let mut d: sift_abi::ffi::CSiftColDef = unsafe { zeroed() };
                        unsafe {
                            sift_col_shred_leaf(sh.cast(), a, i, ptr::from_mut(&mut d).cast())
                        };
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
                    host_try(|eb| unsafe {
                        sift_rs_tbl_f2_paths_distinct(rel, metas.as_ptr(), k, nm, eb)
                    })?;
                }
                n += 1 + k;
            }
            Ok(n)
        })();
        unsafe {
            sift_r3_mcxt_switch(old);
            pg_mcxt_delete(cx);
        }
        unsafe { *tot = res? };
        Ok(())
    })
}

pub(crate) unsafe fn pth_leaf_meta(
    store_p: *const c_void,
    leaf: c_int,
    is_p: *mut bool,
    m: *mut CR3PathDefMeta,
) {
    let s = unsafe { &*store_p.cast::<CSiftF2Store>() };
    let ip = leaf_is_path(s, leaf);
    unsafe { *is_p = ip };
    if ip {
        let d = unsafe { &*s.path_def.add(leaf as usize) };
        unsafe {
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

pub(crate) unsafe fn pth_changed_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        host_try(|eb| unsafe { sift_rs_tbl_f2_flush_all_slabs(rel, eb) })?;
        let mut rid = 0u32;
        unsafe {
            sift_f2_pg_rel_info(
                rel,
                ptr::null_mut(),
                &mut rid,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        unsafe { sift_f2_rel_invalidate(rid) };
        host_try(|eb| unsafe { sift_r3_stage_note_uncommitted_layout(rel, eb) })?;
        Ok(())
    })
}

pub(crate) unsafe fn pth_add_leaves_try(
    rel: *mut c_void,
    store_p: *mut c_void,
    a: c_int,
    n: c_int,
    ko: *mut c_int,
    nm: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let store = unsafe { &mut *store_p.cast::<CSiftF2Store>() };
        let k = unsafe { sift_col_shred_nleaves(store.paths.cast(), a) };
        let (_, name) = crate::r3_tbl2_ffi::pg_leaf::def_att_info(rel, a)?;
        unsafe { *store.path_first.add(a as usize) = if k > 0 { n } else { -1 } };
        for i in 0..k {
            let idx = (n + i) as usize;
            let d = unsafe { &mut *store.path_def.add(idx) };
            unsafe { sift_col_shred_leaf(store.paths.cast(), a, i, ptr::from_mut(d).cast()) };
            let old_cx = unsafe { sift_r3_mcxt_switch(store.cx.cast()) };
            let mut eb = SiftErrBuf::zeroed();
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
                *store.parent.add(idx) = d.parent as i16;
            }
            if d.kind as u8 == SIFT_COLK_GROUP {
                store.has_groups = true;
            }
        }
        unsafe {
            *ko = k;
            *nm = name;
        }
        Ok(())
    })
}

pub(crate) unsafe fn pth_ready_try(
    rel: *mut c_void,
    store_p: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let store = unsafe { &*store_p.cast::<CSiftF2Store>() };
        let cur = unsafe { sift_r3_mcxt_current() };
        let snap = unsafe { sift_plan_cache_get(rel, cur) };
        let x = unsafe { &mut *tbl_extra(store_p) };
        if x.path_parts.is_null() {
            host_try(|eb| unsafe {
                sift_host_mcxt_register_cb(store.cx, sift_rs_f2_path_ready_drop, store_p, eb)
            })?;
            x.path_parts = store_p;
        }
        let s = unsafe { &*snap.cast::<CSiftPlanSnapshot>() };
        let mut all_ok = true;
        for i in 0..s.npartitions.max(0) as usize {
            if !all_ok {
                break;
            }
            let pl = unsafe { &*s.partlists.add(i) };
            let pid = unsafe { (*s.partitions.add(i)).part_id as u32 };
            for k in 0..pl.nparts.max(0) as usize {
                if !all_ok {
                    break;
                }
                let d = unsafe { &*pl.parts.add(k) };
                if unsafe { sift_rs_f2_path_ready_has(store_p, d.part_gen) } {
                    continue;
                }
                let tmp =
                    crate::r3_tbl2_ffi::pg_leaf::alloc_mcxt(cur, c"sift table path parts check")?;
                let old = unsafe { sift_r3_mcxt_switch(tmp) };
                let chk_res = (|| -> Result<bool, SiftError> {
                    let mut part = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_r3_part_open_desc(rel, ptr::from_ref(d).cast(), pid, &mut part, eb)
                    })?;
                    let mut map_raw = ptr::null_mut();
                    host_try(|eb| unsafe {
                        sift_rs_tbl_f2_build_col_map(store_p, rel, part, tmp, &mut map_raw, eb)
                    })?;
                    let mut ready = true;
                    if !map_raw.is_null() {
                        let m = unsafe { &*map_raw.cast::<CSiftF2ColMap>() };
                        for c in 0..store.ncols.max(0) as usize {
                            if unsafe { *m.phys_col.add(c) } < 0 && leaf_is_path(store, c as c_int)
                            {
                                ready = false;
                                break;
                            }
                        }
                    }
                    Ok(ready)
                })();
                unsafe {
                    sift_r3_mcxt_switch(old);
                    pg_mcxt_delete(tmp);
                }
                if chk_res? {
                    unsafe { sift_rs_f2_path_ready_put(store_p, d.part_gen) };
                } else {
                    all_ok = false;
                }
            }
        }
        unsafe { *out = all_ok };
        Ok(())
    })
}

/* ---- Wide Blob host hooks ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn blob_read_extents_try(
    rel: *mut c_void,
    page_gen: u64,
    exts: *const CSiftExtent,
    ne: u16,
    slen: u32,
    dst: *mut u8,
    done_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut done = 0u64;
        let target = u64::from(slen);
        for e in 0..usize::from(ne) {
            let ex = unsafe { *exts.add(e) };
            for b in 0..ex.nblocks {
                if done >= target {
                    break;
                }
                if ex.nblocks > INVALID_BLOCK_NUMBER - ex.start {
                    let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
                    let msg = CString::new(format!(
                        "a wide value of table \"{rname}\" has an extent past the last block"
                    ))
                    .unwrap_or_default();
                    host_try(|eb| unsafe { aux_damage_other_try(msg.as_ptr(), eb) })?;
                }
                let blk = ex.start + b;
                let n = (target - done).min(SIFT_PAGE_PAYLOAD as u64) as u32;
                let mut buf = 0i32;
                let mut page = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_f2_pg_blk_read_try(rel, blk, BUFFER_LOCK_SHARE, &mut buf, &mut page, eb)
                })?;
                let exp = host_try(|eb| unsafe {
                    sift_f2_pg_page_expect_try(
                        rel,
                        page,
                        blk,
                        u16::from(SIFT_PT_DATA),
                        page_gen,
                        0,
                        eb,
                    )
                });
                if let Err(e) = exp {
                    unsafe { sift_f2_pg_buf_unlock_release(buf) };
                    return Err(e);
                }
                let pd_lower = unsafe { *page.add(12).cast::<u16>() };
                let used = u32::from(pd_lower.saturating_sub(SIFT_PAGE_HDR_SIZE as u16));
                if used < n {
                    unsafe { sift_f2_pg_buf_unlock_release(buf) };
                    let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
                    let msg = CString::new(format!(
                        "a wide value of table \"{rname}\" is longer than its page"
                    ))
                    .unwrap_or_default();
                    host_try(|eb| unsafe { aux_damage_other_try(msg.as_ptr(), eb) })?;
                }
                unsafe {
                    ptr::copy_nonoverlapping(
                        page.add(SIFT_PAGE_HDR_SIZE),
                        dst.add(done as usize),
                        n as usize,
                    );
                    sift_f2_pg_buf_unlock_release(buf);
                }
                done += u64::from(n);
            }
        }
        unsafe { *done_out = done };
        Ok(())
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn blob_decompress_datum_try(
    rel: *mut c_void,
    stored: *const u8,
    slen: u32,
    rlen: u32,
    is_lz4: bool,
    cx: *mut c_void,
    out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let raw = unsafe {
            sift_host_alloc(cx.cast(), ptr::null_mut(), rlen as usize, 8, false, &mut eb)
        };
        if raw.is_null() {
            return Err(crate::guard::err_from_buf(SiftStatus::ErrOom, &eb));
        }
        if !is_lz4 {
            unsafe { ptr::copy_nonoverlapping(stored, raw.cast(), rlen as usize) };
        } else {
            if !sift_colz_available(c_int::from(SIFT_CC_ALG_LZ4)) {
                return Err(raise_pg_err(
                    R3_ERR_FEATURE_NOT_SUPPORTED,
                    "wide blob requires LZ4 compression support",
                    None,
                    None,
                ));
            }
            if !unsafe {
                sift_colz_decompress(
                    c_int::from(SIFT_CC_ALG_LZ4),
                    stored.cast(),
                    slen as usize,
                    raw.cast(),
                    rlen as usize,
                )
            } {
                let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
                let msg = CString::new(format!(
                    "a wide value of table \"{rname}\" does not decompress"
                ))
                .unwrap_or_default();
                host_try(|eb2| unsafe { aux_damage_other_try(msg.as_ptr(), eb2) })?;
            }
        }
        unsafe { *out = raw as usize };
        Ok(())
    })
}

pub(crate) unsafe fn blob_ext_vec_add_try(
    r: *mut c_void,
    e: *const CSiftExtent,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        unsafe { sift_ext_vec_add(r.cast(), e.cast()) };
        Ok(())
    })
}
