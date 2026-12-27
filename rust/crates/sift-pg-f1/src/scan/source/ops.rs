use super::*;

/// # Safety
/// Pointers must be valid for the call.
pub unsafe fn sift_rs_col_check_access(
    heap: *mut sift_abi::HostRel,
    flags: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to PG hook.
    unsafe { check_access_try(heap, flags, err) }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe fn sift_rs_col_open_table(
    rel: *mut sift_abi::HostRel,
    schema: *const SiftColSchema,
    dir: *mut c_void,
    layouts: *const *const SiftColSchema,
    vis: *const SiftColVisibilityC,
    heap_sbs: u32,
    mcxt: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to PG hook.
    unsafe { open_table_pg_try(rel, schema, dir, layouts, vis, heap_sbs, mcxt, out, err) }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_open(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    snapshot: *mut sift_abi::HostSnap,
    mcxt: *mut HostMemCtx,
    flags: u32,
    view: *const c_void,
    keys: *const SiftKeyRangeC,
    out: *mut *mut sift_abi::HostColSource,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to PG hook.
    unsafe {
        open_pg_try(
            heap,
            index,
            snapshot,
            mcxt,
            flags,
            view,
            keys,
            out.cast(),
            err,
        )
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_close(
    src: *mut sift_abi::HostColSource,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Delegates to PG hook.
    unsafe { close_pg_try(src.cast(), err) }
}

/// # Safety
/// `src` must be a valid `SiftColSource`.
pub unsafe fn sift_col_unit_bytes(src: *const crate::abi::src::SiftColSourceC) -> usize {
    // SAFETY: `src` is valid.
    unsafe {
        let nseg: c_int = src_field(src, CS_OFF_NSEG);
        let segs: *const ColCursorC = src_field(src, CS_OFF_SEG);
        let mut bytes = 0usize;
        for i in 0..nseg as usize {
            bytes += crate::seg::unitbuf::sift_cseg_unit_bytes((*segs.add(i)).seg);
        }
        bytes
    }
}

/// # Safety
/// `src` must be a valid `SiftColSource`; `keys` may be null.
pub unsafe fn sift_col_covers(
    src: *const crate::abi::src::SiftColSourceC,
    keys: *const SiftKeyRangeC,
) -> bool {
    // SAFETY: `src` is valid.
    unsafe {
        let dir: *const u8 = src_field(src, CS_OFF_DIR);
        let partial = ptr::read(dir.add(DIR_OFF_PARTIAL) as *const bool);
        if !partial {
            return true;
        }
        !keys.is_null()
            && sift_pg_core::sys::root::range::sift_key_range_equal(
                ((src as *const u8).add(CS_OFF_KEYS) as *const SiftKeyRangeC).cast(),
                keys.cast(),
            )
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe fn sift_rs_col_current(
    src: *mut crate::abi::src::SiftColSourceC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        if (src_field::<u32>(src, CS_OFF_FLAGS) & COLO_TABLE) != 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        match segments_current_impl(src, err) {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe fn sift_rs_col_rescan(
    src: *mut crate::abi::src::SiftColSourceC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        if src_field::<bool>(src, CS_OFF_BEGUN)
            || src_field::<bool>(src, CS_OFF_SUPER)
            || (src_field::<u32>(src, CS_OFF_FLAGS) & COLO_TABLE) != 0
        {
            *out = false;
            return SiftStatus::Ok;
        }
        match segments_current_impl(src, err) {
            Ok(false) => {
                *out = false;
                return SiftStatus::Ok;
            }
            Err(s) => return s,
            Ok(true) => {}
        }
        let gcx: *mut HostMemCtx = src_field(src, CS_OFF_GCX);
        if !gcx.is_null() {
            sift_r3_mcxt_reset(gcx);
        }
        ptr::write_bytes(
            src_field_mut::<*mut c_void>(src, CS_OFF_GMEM),
            0,
            SIFT_GORD_PIN_MAX,
        );
        ptr::write_bytes(
            src_field_mut::<*mut c_void>(src, CS_OFF_GFMEM),
            0,
            SIFT_GORD_PIN_MAX,
        );
        *src_field_mut::<*mut c_void>(src, CS_OFF_GB) = ptr::null_mut();
        *src_field_mut::<c_int>(src, CS_OFF_NGB) = 0;
        *src_field_mut::<bool>(src, CS_OFF_GFSRC) = false;
        *src_field_mut::<c_int>(src, CS_OFF_GPIN_LEAF) = -1;
        *src_field_mut::<c_int>(src, CS_OFF_GALEAF1) = 0;
        *src_field_mut::<c_int>(src, CS_OFF_GPIN_N) = 0;
        *src_field_mut::<c_int>(src, CS_OFF_GPER) = 0;
        ptr::write_bytes(&raw mut (*src).cnt, 0, 1);
        (*src).cnt.segments = src_field::<c_int>(src, CS_OFF_NSEG) as u64;
        vis_reset_pages(src);
        *out = true;
        SiftStatus::Ok
    }
}

/// # Safety
/// `src` must be valid.
pub unsafe extern "C" fn sift_col_ncols(src: *const sift_abi::HostColSource) -> c_int {
    // SAFETY: `src` is valid.
    unsafe { (*src_field::<*const SiftColSchema>(src.cast(), CS_OFF_SCHEMA)).ncols }
}

/// # Safety
/// `src` must be valid and `col` in range.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_def(
    src: *const sift_abi::HostColSource,
    col: c_int,
) -> *const SiftColDef {
    // SAFETY: `src` is valid.
    unsafe {
        (*src_field::<*const SiftColSchema>(src.cast(), CS_OFF_SCHEMA))
            .cols
            .add(col as usize)
    }
}

/// # Safety
/// `src` must be valid.
pub unsafe fn sift_col_heap_sbs(src: *const crate::abi::src::SiftColSourceC) -> u32 {
    // SAFETY: `src` is valid.
    unsafe { src_field(src, CS_OFF_HEAP_SBS) }
}

/// # Safety
/// `src` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_source_meta(
    src: *const crate::abi::src::SiftColSourceC,
) -> *const c_void {
    // SAFETY: `src` is valid.
    unsafe {
        let dir: *const u8 = src_field(src, CS_OFF_DIR);
        dir.add(DIR_OFF_META) as *const c_void
    }
}

/// # Safety
/// `src` must be valid.
pub unsafe extern "C" fn sift_col_counters(
    src: *const sift_abi::HostColSource,
) -> *const SiftColCountersC {
    // SAFETY: `src` is valid.
    unsafe {
        let cnt = &raw mut (*src.cast_mut().cast::<crate::abi::src::SiftColSourceC>()).cnt;
        (*cnt).simd = cpu_active();
        cnt
    }
}

/// # Safety
/// `src` must be valid.
pub unsafe fn sift_col_drop_batches(
    src: *mut crate::abi::src::SiftColSourceC,
    sb_lo: u32,
    sb_hi: u32,
) {
    // SAFETY: `src` is valid.
    unsafe {
        let nmem: c_int = src_field(src, CS_OFF_NMEM);
        let mem: *mut ColMemC = src_field(src, CS_OFF_MEM);
        let mut n = 0;
        for i in 0..nmem {
            let m = *mem.add(i as usize);
            let sb = (*m.b).sb;
            if sb >= sb_lo && sb < sb_hi {
                *mem.add(n as usize) = m;
                n += 1;
            }
        }
        *src_field_mut::<c_int>(src, CS_OFF_NMEM) = n;
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe fn sift_rs_col_add_batches(
    src: *mut crate::abi::src::SiftColSourceC,
    batches: *const *mut SiftColBatchC,
    nbatches: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        *src_field_mut::<*mut c_void>(src, CS_OFF_WTOK) = ptr::null_mut();
        *src_field_mut::<c_int>(src, CS_OFF_NWTOK) = -1;
        let roots = !test_no_roots();
        for i in 0..nbatches as usize {
            if let Err(s) = scan_add_mem_status(src, *batches.add(i), false, 0, roots, err) {
                return s;
            }
        }
        SiftStatus::Ok
    }
}

/// # Safety
/// `src` must be valid.
pub unsafe fn sift_col_set_bound(
    src: *mut crate::abi::src::SiftColSourceC,
    col: c_int,
    bound: *const SiftF2BoundC,
) {
    // SAFETY: `src` is valid.
    unsafe {
        *src_field_mut::<*const SiftF2BoundC>(src, CS_OFF_BOUND) = bound;
        *src_field_mut::<c_int>(src, CS_OFF_BOUND_COL) = col;
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_begin_zones(
    src: *mut sift_abi::HostColSource,
    preds: *const SiftColPredC,
    npreds: c_int,
    zones: *const SiftColPruneC,
    nzones: c_int,
    sb_lo: u32,
    sb_hi: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let src = src.cast::<crate::abi::src::SiftColSourceC>();
        *src_field_mut::<bool>(src, CS_OFF_BEGUN) = true;
        let scan_cx = src_field(src, CS_OFF_SCAN);
        sift_r3_mcxt_reset(scan_cx);
        let old = sift_r3_mcxt_switch(scan_cx);
        let body = (|| -> Result<(), SiftStatus> {
            let ncols = (*src_field::<*const SiftColSchema>(src, CS_OFF_SCHEMA)).ncols;
            for i in 0..npreds as usize {
                let col = (*preds.add(i)).col;
                if col < 0 || col >= ncols {
                    return Err(invariant_fail_try(
                        c"sift_col: predicate column out of range".as_ptr(),
                        err,
                    ));
                }
            }
            let mut cached = false;
            check_status(sift_pg_base::guard::run_ffi(err, || {
                sift_rs_scan_keep_cached(src, preds, npreds, zones, &mut cached)
            }))?;
            let has_bound = !src_field::<*const SiftF2BoundC>(src, CS_OFF_BOUND).is_null();
            *src_field_mut::<bool>(src, CS_OFF_BACK) = has_bound && best_at_end(src, err)?;
            *src_field_mut::<*mut u64>(src, CS_OFF_PTID) = ptr::null_mut();
            *src_field_mut::<u32>(src, CS_OFF_NPTID) = 0;
            *src_field_mut::<u32>(src, CS_OFF_CAPPTID) = 0;
            *src_field_mut::<bool>(src, CS_OFF_PTID_UNSORTED) = false;
            *src_field_mut::<c_int>(src, CS_OFF_PSTREAM) = 0;
            let nseg: c_int = src_field(src, CS_OFF_NSEG);
            let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
            let ahead_kept: *mut u64 = src_field(src, CS_OFF_AHEAD_KEPT);
            for i in 0..nseg as usize {
                let c = segs.add(i);
                check_status(sift_pg_base::guard::run_ffi(err, || {
                    sift_rs_scan_prune_segment(
                        src, c, preds, npreds, zones, nzones, sb_lo, sb_hi, cached,
                    )
                }))?;
                (*c).src = src;
                if !ahead_kept.is_null() {
                    sr_ahead_attach((*c).seg, c);
                }
            }
            if src_field::<bool>(src, CS_OFF_PTID_UNSORTED) {
                scan_ptid_merge_runs(src_field(src, CS_OFF_PTID), src_field(src, CS_OFF_NPTID));
            }
            check_status(sift_pg_base::guard::run_ffi(err, || {
                sift_rs_scan_load_mem(src, preds, npreds)
            }))?;
            let nmem: c_int = src_field(src, CS_OFF_NMEM);
            let mem: *mut ColMemC = src_field(src, CS_OFF_MEM);
            let order = crate::common::palloc_typed::<*mut ColMemC>(nmem.max(1) as usize, err)?;
            let mut norder = 0usize;
            for i in 0..nmem as usize {
                let m = mem.add(i);
                let b = &*(*m).b;
                if b.nrows > 0 && b.sb >= sb_lo && b.sb < sb_hi {
                    *order.add(norder) = m;
                    norder += 1;
                }
            }
            core::slice::from_raw_parts_mut(order, norder).sort_by(|&x, &y| {
                (*(*x).b)
                    .sb
                    .cmp(&(*(*y).b).sb)
                    .then_with(|| (*x).id.cmp(&(*y).id))
            });
            *src_field_mut::<*mut *mut ColMemC>(src, CS_OFF_ORDER) = order;
            *src_field_mut::<c_int>(src, CS_OFF_NORDER) = norder as c_int;
            *src_field_mut::<c_int>(src, CS_OFF_OCUR) = 0;
            Ok(())
        })();
        sift_r3_mcxt_switch(old);
        match body {
            Ok(()) => SiftStatus::Ok,
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_next(
    src: *mut sift_abi::HostColSource,
    unit: *mut SiftColUnitC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let src = src.cast::<crate::abi::src::SiftColSourceC>();
        let arena = src_field(src, CS_OFF_ARENA);
        sift_r3_mcxt_reset(arena);
        let old = sift_r3_mcxt_switch(arena);
        let body = (|| -> Result<bool, SiftStatus> {
            let cu = src_field_mut::<ColUnitC>(src, CS_OFF_CU);
            let best = cursor_best(src, err)?;
            let mut brank = u32::MAX;
            let mut bsb = 0u32;
            let mut u = 0u32;
            let mut mem = false;
            if !best.is_null() {
                brank = (*src_field::<*const u64>(src, CS_OFF_CHEAD) >> 32) as u32;
                u = cursor_unit(src, best);
                bsb = (*(*(*best).seg).sbdir.add(u as usize)).id;
            }
            let ocur: c_int = src_field(src, CS_OFF_OCUR);
            let norder: c_int = src_field(src, CS_OFF_NORDER);
            let order: *const *mut ColMemC = src_field(src, CS_OFF_ORDER);
            let back: bool = src_field(src, CS_OFF_BACK);
            if ocur < norder {
                let mn = *order.add(if back {
                    (norder - 1 - ocur) as usize
                } else {
                    ocur as usize
                });
                let msb = (*(*mn).b).sb;
                let mr = walk_rank(src, msb);
                if mr < brank {
                    mem = true;
                    bsb = msb;
                    brank = mr;
                }
            }
            if brank == u32::MAX {
                return Ok(false);
            }
            ptr::write_bytes(cu, 0, 1);
            (*cu).src = src;
            if mem {
                let mn = *order.add(if back {
                    (norder - 1 - ocur) as usize
                } else {
                    ocur as usize
                });
                check_status(load_memory_pg_try(cu, mn, err))?;
                *src_field_mut::<c_int>(src, CS_OFF_OCUR) = ocur + 1;
                (*src).cnt.wbuf_rows += (*cu).v.nrows as u64;
            } else if src_field::<bool>(src, CS_OFF_SUPER)
                && !back
                && (*best).prow.is_null()
                && (*best).ptidv.is_null()
                && col_super_take_impl(src, best, cu, err)?
            {
                (*src).cnt.units += ((*cu).nsu - 1) as u64;
            } else {
                let next_k = cursor_next_kept(best, u);
                check_status(load_stored_pg_try(cu, best, u, next_k, err))?;
                let mut dirty = false;
                check_status(sift_pg_base::guard::run_ffi(err, || {
                    crate::seg::seg_core_exports::sift_rs_unit_dirty((*best).seg, u, &mut dirty)
                }))?;
                if dirty {
                    (*src).cnt.dirty_rows += (*(*(*best).seg).sbdir.add(u as usize)).nrows as u64;
                }
                if !(*best).prow.is_null() {
                    let r = &*(*(*best).seg).sbdir.add(u as usize);
                    let prow = core::slice::from_raw_parts((*best).prow, (*best).nprow as usize);
                    let lo = prow.partition_point(|&v| (v as u64) < r.rank_base);
                    let mut hi = lo;
                    while hi < prow.len() && (prow[hi] as u64) < r.rank_base + r.nrows as u64 {
                        hi += 1;
                    }
                    (*cu).prow = (*best).prow.add(lo);
                    (*cu).nprow = (hi - lo) as u32;
                    (*cu).ppred = (*best).ppred;
                } else if !(*best).ptidv.is_null() {
                    let usb = cseg_unit_sb((*best).seg, u);
                    let ptidv = core::slice::from_raw_parts((*best).ptidv, (*best).nptidv as usize);
                    let lo = ptidv.partition_point(|&k| ((k >> 16) as u32) / sb_pages() < usb);
                    let mut hi = lo;
                    while hi < ptidv.len() && ((ptidv[hi] >> 16) as u32) / sb_pages() == usb {
                        hi += 1;
                    }
                    (*cu).ptid = (*best).ptidv.add(lo);
                    (*cu).nptid = (hi - lo) as u32;
                }
                cursor_step(src, best);
            }
            if !mem {
                *src_field_mut::<bool>(src, CS_OFF_HSTALE) = true;
            }
            jitter();
            if (*cu).nsu == 0 {
                let schema: *const SiftColSchema = src_field(src, CS_OFF_SCHEMA);
                if (*schema).ngroups > 0 {
                    let mut gp = ptr::null_mut();
                    check_status(palloc0_try(
                        (*schema).ncols as usize * size_of::<ColGroupC>(),
                        &mut gp,
                        err,
                    ))?;
                    (*cu).grp = gp as *mut ColGroupC;
                } else {
                    (*cu).grp = ptr::null_mut();
                }
                (*src).cnt.rows_scanned += (*cu).v.nrows as u64;
            }
            (*src).cnt.units += 1;
            (*unit).src = src.cast();
            (*unit).sb = bsb;
            (*unit).nrows = (*cu).v.nrows;
            (*unit).in_wbuf = mem;
            (*unit).nsu = (*cu).nsu;
            (*unit).except = -1;
            (*unit).priv_ptr = cu as *mut c_void;
            Ok(true)
        })();
        sift_r3_mcxt_switch(old);
        match body {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// `src` must be valid.
pub unsafe fn sift_col_super(src: *mut crate::abi::src::SiftColSourceC, on: bool) {
    // SAFETY: `src` is valid.
    unsafe {
        *src_field_mut::<bool>(src, CS_OFF_SUPER) =
            on && (src_field::<u32>(src, CS_OFF_FLAGS) & COLO_TABLE) == 0;
    }
}

/// # Safety
/// `src` and `unit` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_split(
    src: *mut crate::abi::src::SiftColSourceC,
    unit: *const SiftColUnitC,
) {
    // SAFETY: `src` and `unit` are valid.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let nseg: c_int = src_field(src, CS_OFF_NSEG);
        let segs: *mut ColCursorC = src_field(src, CS_OFF_SEG);
        for i in 0..nseg as usize {
            let c = segs.add(i);
            if (*c).seg == (*cu).seg {
                (*c).cur = (*cu).u;
                (*c).nosuper_to = (*cu).u + (*cu).nsu;
                *src_field_mut::<bool>(src, CS_OFF_HVALID) = false;
            }
        }
        (*src).cnt.units -= (*cu).nsu as u64;
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_sel_alloc(
    src: *mut crate::abi::src::SiftColSourceC,
    n: u32,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        match sel_alloc_impl(src, n, sel, err) {
            Ok(()) => SiftStatus::Ok,
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_sel_all(
    unit: *const SiftColUnitC,
    sel: *mut SiftColSelC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let res = (|| -> Result<(), SiftStatus> {
            sel_alloc_impl((*unit).src.cast(), (*cu).v.nrows, sel, err)?;
            if unit_clean_impl(cu, err)? {
                set_ones((*sel).bits, (*sel).n);
            } else if !(*cu).live.is_null() {
                ptr::copy_nonoverlapping((*cu).live, (*sel).bits, (*sel).nwords as usize);
            } else {
                check_status(cseg_live_try((*cu).seg, (*cu).u, (*sel).bits, err))?;
            }
            (*sel).count = bits_count((*sel).bits, (*sel).nwords);
            Ok(())
        })();
        match res {
            Ok(()) => SiftStatus::Ok,
            Err(s) => s,
        }
    }
}

/// # Safety
/// `sel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_sel_count(sel: *mut SiftColSelC) -> u32 {
    // SAFETY: `sel` is valid.
    unsafe {
        (*sel).count = bits_count((*sel).bits, (*sel).nwords);
        (*sel).count
    }
}

/// # Safety
/// `sel` and `idx` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_sel_idx(sel: *const SiftColSelC, idx: *mut u32) -> u32 {
    // SAFETY: `sel` and `idx` are valid.
    unsafe { bits_to_idx((*sel).bits, (*sel).nwords, 0, idx) }
}
