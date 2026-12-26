use super::sections::emit_aligned_block;
use super::*;

/// FFI entrypoint for `sift_emit_l2_root`.
///
/// # Safety
/// `out`, `rec`, `out_root`, and `off64` must be valid; `opt` may be null.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2a_emit_l2_root(
    out: *mut SiftScopeWriteC,
    l2_start: u64,
    rec: *const SiftKeyRecC,
    out_root: *mut SiftScopeL2RootC,
    off64: *mut bool,
    opt: *mut SiftOptWritersC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `rec` and `out_root` are valid.
    let (rr, oroot) = unsafe { (&*rec, &mut *out_root) };
    if rr.l2block_len == 0 {
        return SiftStatus::Ok;
    }
    let old_base = if (rr.root.flags & SIFT_L2_REL_OFF) != 0 {
        0
    } else {
        rr.root.all_cube_off
    };
    let src_cell_rel = (rr.root.flags & (SIFT_L2_REL_OFF | SIFT_L2_CELL_REL)) != 0;
    let cell_delta = if !src_cell_rel && old_base != 0 {
        -i64::from(old_base)
    } else {
        0
    };
    let src_lo = if !rr.from.is_null() {
        scope_l2_base(&rr.root)
    } else {
        u64::from(rr.l2block_off)
    };
    let mut blk_len = rr.l2block_len;
    let mut mdir_rel = rr.root.month_dir_off.wrapping_sub(old_base);

    // SAFETY: pads output to 8 bytes.
    crate::try_status!(unsafe { sift_f2a_scope_write_pad(out.cast::<c_void>(), err) });
    // SAFETY: reads `out->len`.
    let at = unsafe { (*out).len } - l2_start;

    let need_rebind = !rr.from.is_null() && {
        // SAFETY: `rr.from` is non-null `SiftScopeMetaC`.
        let sm = unsafe { &*rr.from.cast::<SiftScopeMetaC>() };
        let has_opt_src = !opt.is_null() || sm.dset_streams.len > 0 || sm.lazy_groups.len > 0;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let same_base = !opt.is_null() && unsafe { (*opt).base_src } == rr.from;
        has_opt_src && !same_base
    };

    if need_rebind {
        // SAFETY: `rr.from` is valid `SiftScopeMetaC`.
        let sm = unsafe { &*rr.from.cast::<SiftScopeMetaC>() };
        let base = if (rr.root.flags & SIFT_L2_REL_OFF) != 0 {
            src_lo
        } else {
            0
        };
        let cbase = if src_cell_rel { src_lo } else { 0 };
        let all_abs = if (rr.root.flags & SIFT_L2_REL_OFF) != 0 {
            src_lo
        } else {
            u64::from(rr.root.all_cube_off)
        };
        // SAFETY: allocates StringInfo buffer for rebound L2 block.
        let bdata = unsafe { palloc(1024, false) }.cast::<c_char>();
        let mut blk = StringInfoDataC {
            data: bdata,
            len: 0,
            maxlen: 1024,
            cursor: 0,
        };
        let mut status = SiftStatus::Ok;
        if rr.root.all_cube_len > 0 {
            // SAFETY: rebinds all-time cube opt streams.
            status = unsafe {
                sift_rs_f2a_opt_rebind_cube(
                    ptr::from_mut(&mut blk).cast::<c_void>(),
                    rr.from,
                    ptr::from_ref(&sm.l2).cast::<c_void>(),
                    all_abs,
                    rr.root.all_cube_len,
                    opt,
                    err,
                )
            };
        }
        oroot.all_cube_len = blk.len as u32;
        if status.is_ok() && rr.root.nmonths > 0 {
            let nm = usize::from(rr.root.nmonths);
            let mut cells = vec![SiftScopeMonthCellC::default(); nm];
            // SAFETY: reads month cell directory.
            status = unsafe {
                sift_f2a_bytes_read(
                    ptr::from_ref(&sm.l2).cast::<c_void>(),
                    base + u64::from(rr.root.month_dir_off),
                    (nm * size_of::<SiftScopeMonthCellC>()) as u64,
                    cells.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            };
            if status.is_ok() {
                for cell in &mut cells {
                    if cell.cube_len == rr.root.all_cube_len
                        && cbase + u64::from(cell.cube_off) == all_abs
                    {
                        cell.cube_off = 0;
                        cell.cube_len = oroot.all_cube_len;
                    } else {
                        let cat = blk.len as u32;
                        if cell.cube_len > 0 {
                            // SAFETY: rebinds month cube.
                            status = unsafe {
                                sift_rs_f2a_opt_rebind_cube(
                                    ptr::from_mut(&mut blk).cast::<c_void>(),
                                    rr.from,
                                    ptr::from_ref(&sm.l2).cast::<c_void>(),
                                    cbase + u64::from(cell.cube_off),
                                    cell.cube_len,
                                    opt,
                                    err,
                                )
                            };
                            if !status.is_ok() {
                                break;
                            }
                        }
                        cell.cube_off = cat;
                        cell.cube_len = (blk.len as u32) - cat;
                    }
                }
            }
            if status.is_ok() {
                mdir_rel = blk.len as u32;
                // SAFETY: `cells` is POD.
                let cbytes = unsafe {
                    core::slice::from_raw_parts(
                        cells.as_ptr().cast::<u8>(),
                        nm * size_of::<SiftScopeMonthCellC>(),
                    )
                };
                // SAFETY: appends month directory cells.
                status =
                    unsafe { si_append(ptr::from_mut(&mut blk).cast::<c_void>(), cbytes, err) };
            }
        }
        if status.is_ok() {
            blk_len = blk.len as u32;
            let mut stream_orig = false;
            if cell_delta == 0 && blk_len == rr.l2block_len {
                let mut owned: *mut c_char = ptr::null_mut();
                let mut prev: *const c_char = ptr::null();
                // SAFETY: views original block to check if unchanged.
                status = unsafe {
                    sift_f2a_bytes_view(
                        ptr::from_ref(&sm.l2).cast::<c_void>(),
                        src_lo,
                        u64::from(blk_len),
                        &mut owned,
                        &mut prev,
                        err,
                    )
                };
                if status.is_ok() {
                    // SAFETY: compares bytes.
                    stream_orig = unsafe {
                        core::slice::from_raw_parts(prev.cast::<u8>(), blk_len as usize)
                            == core::slice::from_raw_parts(blk.data.cast::<u8>(), blk_len as usize)
                    };
                }
                // SAFETY: frees temporary view copy.
                unsafe { pfree(owned.cast::<c_void>()) };
            }
            if status.is_ok() {
                status = if stream_orig {
                    // SAFETY: streams original unchanged bytes.
                    unsafe {
                        sift_rs_f2a_scope_stream_range(out, &sm.l2, src_lo, u64::from(blk_len), err)
                    }
                } else {
                    // SAFETY: writes rebound bytes.
                    unsafe {
                        sift_f2a_scope_write(
                            out.cast::<c_void>(),
                            blk.data.cast::<c_void>(),
                            u64::from(blk_len),
                            err,
                        )
                    }
                };
            }
        }
        // SAFETY: frees `blk.data`.
        unsafe { pfree(blk.data.cast::<c_void>()) };
        crate::try_status!(status);
    } else {
        let p = if rr.from.is_null() {
            rr.l2block
        } else {
            ptr::null()
        };
        let sec: *const SiftScopeSectionC = if !rr.from.is_null() {
            // SAFETY: `rr.from` is valid `SiftScopeMetaC`.
            unsafe { ptr::from_ref(&(*rr.from.cast::<SiftScopeMetaC>()).l2) }
        } else {
            &rr.l2section
        };
        // SAFETY: emits aligned L2 block.
        crate::try_status!(unsafe {
            emit_aligned_block(
                out,
                p,
                sec,
                src_lo,
                rr.l2block_len,
                old_base,
                rr.root.month_dir_off,
                u32::from(rr.root.nmonths),
                cell_delta,
                err,
            )
        });
    }

    if at + u64::from(blk_len) <= u64::from(u32::MAX) {
        oroot.flags = (oroot.flags & !SIFT_L2_REL_OFF) | SIFT_L2_CELL_REL;
        oroot.all_cube_off = at as u32;
        if oroot.nmonths > 0 {
            oroot.month_dir_off = (at + u64::from(mdir_rel)) as u32;
        }
        oroot.reserved1[1] &= 0xFFFF_FFFF;
    } else {
        oroot.flags |= SIFT_L2_REL_OFF | SIFT_L2_CELL_REL;
        oroot.all_cube_off = at as u32;
        if oroot.nmonths > 0 {
            oroot.month_dir_off = mdir_rel;
        }
        oroot.reserved1[1] = (oroot.reserved1[1] & 0xFFFF_FFFF) | ((at >> 32) << 32);
        // SAFETY: `off64` is valid.
        unsafe { *off64 = true };
    }
    SiftStatus::Ok
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
unsafe fn emit_wrapped_sec(
    out: *mut SiftScopeWriteC,
    dir: *mut SiftScopeSecEntryC,
    nsec: *mut u32,
    tag: u16,
    err: *mut SiftErrBuf,
    body: impl FnOnce(u64) -> SiftStatus,
) -> SiftStatus {
    let mut s = 0u64;
    // SAFETY: begins section.
    crate::try_status!(unsafe { sift_rs_f2a_emit_begin_section(out, dir, nsec, tag, &mut s, err) });
    crate::try_status!(body(s));
    // SAFETY: ends section.
    unsafe { sift_emit_end_section(out, dir, nsec, s) };
    SiftStatus::Ok
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// FFI entrypoint for `sift_emit_object`.
///
/// # Safety
/// `em` and `recs` (for `nrecs`) must be valid; either `flat` or `stream` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_emit_object(
    flat: *mut StringInfoDataC,
    stream: *mut SiftScopeWriteC,
    em: *mut SiftEmitC,
    recs: *mut SiftKeyRecC,
    nrecs: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut local = crate::f2::cube::empty_write();
    // SAFETY: returns the static `sift_scope_write_flat` C callback pointer.
    local.append = unsafe { sift_f2a_scope_write_flat_fn() };
    local.arg = flat.cast::<c_void>();
    local.len = if !flat.is_null() {
        // SAFETY: `flat` is non-null.
        unsafe { (*flat).len as u64 }
    } else {
        0
    };
    let out: *mut SiftScopeWriteC = if stream.is_null() { &mut local } else { stream };
    // SAFETY: checks `out->len == 0`.
    if unsafe { (*out).len } != 0 {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope object: the output is not empty",
        );
    }
    let mut dir = [SiftScopeSecEntryC::default(); SIFT_SCOPE_SECTIONS_CAP];
    let mut nsec = 0u32;
    let mut l0_off64 = false;
    let mut l1_off64 = false;
    let mut any_off64 = false;
    // SAFETY: `em` is valid.
    let mut hdr = unsafe { (*em).hdr };
    let wide = hdr.total_granules > u64::from(SIFT_TOPK_COMPACT_GRANS);
    // SAFETY: computes ring count from header.
    let nrings = unsafe { sift_hdr_rings(&hdr) };

    hdr.flags = (if wide {
        hdr.flags | SIFT_SMETA_TOPK_WIDE
    } else {
        hdr.flags & !SIFT_SMETA_TOPK_WIDE
    }) | SIFT_SMETA_VAR_TOPK
        | SIFT_SMETA_TOPK_DELTA;
    hdr.flags &= !(SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64 | SIFT_SMETA_L1_OFF64);

    let mut total_nodes = 0usize;
    for i in 0..(nrecs as usize) {
        // SAFETY: `i < nrecs`.
        total_nodes += unsafe { (*recs.add(i)).nnodes as usize };
    }
    let mut descs = vec![SiftScopeL1NodeC::default(); total_nodes.max(1)];
    let mut l1_hi = vec![0u32; total_nodes.max(1)];

    // 1. L0
    // SAFETY: emits L0 section.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_l0_section(out, dir.as_mut_ptr(), &mut nsec, em, &mut l0_off64, err)
    });

    // 2. L1
    let mut s = 0u64;
    // SAFETY: begins L1 section.
    crate::try_status!(unsafe {
        sift_rs_f2a_emit_begin_section(out, dir.as_mut_ptr(), &mut nsec, SEC_SCOPE_L1, &mut s, err)
    });
    let mut nnodes = 0u32;
    for i in 0..nrecs {
        // SAFETY: `i < nrecs`.
        let r = unsafe { &mut *recs.add(i as usize) };
        r.root.l1_first = nnodes;
        r.root.l1_count = r.nnodes;
        for j in 0..r.nnodes {
            let idx = nnodes as usize;
            // SAFETY: emits L1 node `j` of key `i`.
            crate::try_status!(unsafe {
                sift_rs_f2a_emit_l1_node(
                    out,
                    s,
                    nnodes,
                    i,
                    r.nodes.add(j as usize),
                    &mut descs[idx],
                    &mut l1_hi[idx],
                    &mut l1_off64,
                    err,
                )
            });
            nnodes += 1;
        }
    }
    // SAFETY: reads `out->len`.
    let pool = unsafe { (*out).len } - s;
    // SAFETY: pads and writes L1 descriptor array.
    crate::try_status!(unsafe { sift_f2a_scope_write_pad(out.cast::<c_void>(), err) });
    if nnodes > 0 {
        // SAFETY: writes L1 descriptors.
        crate::try_status!(unsafe {
            sift_f2a_scope_write(
                out.cast::<c_void>(),
                descs.as_ptr().cast::<c_void>(),
                u64::from(nnodes) * (size_of::<SiftScopeL1NodeC>() as u64),
                err,
            )
        });
    }
    if l1_off64 {
        if nnodes > 0 {
            // SAFETY: writes high 32-bit offsets.
            let bytes = unsafe {
                core::slice::from_raw_parts(
                    l1_hi.as_ptr().cast::<u8>(),
                    (nnodes as usize) * size_of::<u32>(),
                )
            };
            // SAFETY: writes high offset bytes to `out`.
            crate::try_status!(unsafe {
                crate::f2::cube::write_bytes_st(out.cast::<c_void>(), bytes, err)
            });
        }
        any_off64 = true;
    }
    // SAFETY: writes L1 footer.
    crate::try_status!(unsafe {
        crate::f2::cube::write_sec_footer_st(
            out,
            nnodes,
            if l1_off64 { SIFT_SEC_FOOTER_OFF64 } else { 0 },
            pool,
            err,
        )
    });
    // SAFETY: ends L1 section.
    unsafe { sift_emit_end_section(out, dir.as_mut_ptr(), &mut nsec, s) };

    // 3. TOPK
    // SAFETY: emits TOPK section.
    let st = unsafe {
        emit_wrapped_sec(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            SEC_SCOPE_TOPK,
            err,
            |_| {
                let mut topk_flags = 0u32;
                let st = sift_rs_f2a_scope_topk_write(
                    out.cast::<c_void>(),
                    recs,
                    nrecs,
                    nrings,
                    wide,
                    &mut topk_flags,
                    err,
                );
                if st.is_ok() {
                    dir[nsec as usize].flags = topk_flags as u16;
                }
                st
            },
        )
    };
    crate::try_status!(st);

    // 4. MONTHMAP
    // SAFETY: emits MONTHMAP section.
    let st = unsafe {
        emit_wrapped_sec(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            SEC_SCOPE_MONTHMAP,
            err,
            |s| {
                for i in 0..nrecs {
                    let r = &mut *recs.add(i as usize);
                    if (r.root.flags & SIFT_L2_HAS_MONTHMAP) == 0 {
                        continue;
                    }
                    let off = (*out).len - s;
                    let st = if !r.from.is_null() {
                        let fm = &*r.from.cast::<SiftScopeMetaC>();
                        let src_off = scope_monthmap_offset(fm, &r.root);
                        sift_rs_f2a_emit_block(
                            out,
                            ptr::null(),
                            &fm.monthmap,
                            src_off,
                            r.root.monthmap_len,
                            0,
                            0,
                            0,
                            0,
                            err,
                        )
                    } else {
                        sift_f2a_scope_write(
                            out.cast::<c_void>(),
                            r.monthmap.cast::<c_void>(),
                            u64::from(r.root.monthmap_len),
                            err,
                        )
                    };
                    crate::try_status!(st);
                    r.root.monthmap_off = off as u32;
                    r.root.reserved1[1] = (r.root.reserved1[1] & !0xFFFF_FFFF) | (off >> 32);
                    if off > u64::from(u32::MAX) {
                        any_off64 = true;
                    }
                    crate::try_status!(sift_f2a_scope_write_pad(out.cast::<c_void>(), err));
                }
                SiftStatus::Ok
            },
        )
    };
    crate::try_status!(st);

    // 5. L2
    // SAFETY: emits L2 section.
    let st = unsafe {
        emit_wrapped_sec(out, dir.as_mut_ptr(), &mut nsec, SEC_SCOPE_L2, err, |s| {
            for i in 0..nrecs {
                let r = recs.add(i as usize);
                crate::try_status!(sift_rs_f2a_emit_l2_root(
                    out,
                    s,
                    r,
                    ptr::addr_of_mut!((*r).root),
                    &mut any_off64,
                    ptr::null_mut(),
                    err,
                ));
            }
            let pool_l2 = (*out).len - s;
            crate::try_status!(sift_f2a_scope_write_pad(out.cast::<c_void>(), err));
            for i in 0..nrecs {
                crate::try_status!(crate::f2::cube::write_pod_st(
                    out.cast::<c_void>(),
                    &(*recs.add(i as usize)).root,
                    err,
                ));
            }
            crate::f2::cube::write_sec_footer_st(out, nrecs, 0, pool_l2, err)
        })
    };
    crate::try_status!(st);

    if l0_off64 {
        hdr.flags |= SIFT_SMETA_OFF64 | SIFT_SMETA_L0_OFF64;
    }
    if l1_off64 {
        hdr.flags |= SIFT_SMETA_OFF64 | SIFT_SMETA_L1_OFF64;
    }
    if any_off64 {
        hdr.flags |= SIFT_SMETA_OFF64;
    }

    // 6, 7, 8. L2_YEAR, DAYBLOCKS, EXCL
    let opt_secs: [(
        bool,
        u16,
        unsafe extern "C" fn(*mut c_void, *mut SiftKeyRecC, u32, *mut SiftErrBuf) -> SiftStatus,
    ); 3] = [
        (
            hdr.time_leaf >= 0,
            SEC_SCOPE_L2_YEAR,
            sift_rs_f2a_emit_years,
        ),
        (
            hdr.time_leaf >= 0,
            SEC_SCOPE_DAYBLOCKS,
            sift_rs_f2a_emit_dayblocks,
        ),
        (
            (hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
            SEC_SCOPE_EXCL,
            sift_rs_f2a_emit_excl,
        ),
    ];
    for (enabled, tag, emit_fn) in opt_secs {
        if !enabled {
            continue;
        }
        // SAFETY: emits optional time/excl section.
        crate::try_status!(unsafe {
            emit_wrapped_sec(out, dir.as_mut_ptr(), &mut nsec, tag, err, |_| {
                emit_fn(out.cast::<c_void>(), recs, nrecs, err)
            })
        });
    }

    // 9. Tail sections
    let nkeydir = nrecs.div_ceil(SIFT_SCOPE_KEY_BLOCK);
    let mut keydir = Vec::with_capacity(nkeydir as usize);
    let mut i = 0u32;
    while i < nrecs {
        // SAFETY: `i < nrecs`.
        keydir.push(unsafe { (*recs.add(i as usize)).root.scope_key });
        i += SIFT_SCOPE_KEY_BLOCK;
    }
    // SAFETY: emits tail sections + trailer.
    unsafe {
        sift_rs_f2a_emit_tail_sections(
            out,
            dir.as_mut_ptr(),
            &mut nsec,
            em,
            &mut hdr,
            nrecs,
            nnodes,
            if keydir.is_empty() {
                ptr::null()
            } else {
                keydir.as_ptr()
            },
            nkeydir,
            ptr::null_mut(),
            err,
        )
    }
}
