use super::*;

unsafe fn len_open(out: *mut StringInfoDataC, at_out: &mut u32) {
    // SAFETY: appends 4-byte length placeholder.
    let at = unsafe { (*out).len } as u32;
    *at_out = at;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { strinfo_append(out, ptr::from_ref(&at).cast::<c_void>(), 4) };
}

unsafe fn len_close(out: *mut StringInfoDataC, at: u32) {
    // SAFETY: patches 4-byte length at `at`.
    unsafe {
        let len = ((*out).len as u32) - at - 4;
        ptr::copy_nonoverlapping(
            ptr::from_ref(&len).cast::<u8>(),
            (*out).data.cast::<u8>().add(at as usize),
            4,
        );
    }
}

unsafe fn put_u32(out: *mut StringInfoDataC, v: u32) {
    // SAFETY: appends `u32`.
    unsafe { strinfo_append(out, ptr::from_ref(&v).cast::<c_void>(), 4) };
}

unsafe fn put_cube(
    out: *mut StringInfoDataC,
    c: *const SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut at = 0u32;
    // SAFETY: dumps cube with length prefix.
    unsafe { len_open(out, &mut at) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st = unsafe { sift_rs_f2a_scube_dump(out.cast::<c_void>(), c, err) };
    if st.is_ok() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { len_close(out, at) };
    }
    st
}

/// FFI entrypoint for `sift_key_tables_put`.
///
/// # Safety
/// `out`, `all`, `months`, and `days` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_key_tables_put(
    out: *mut StringInfoDataC,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: serializes `all`, `months`, and `days`.
    crate::try_status!(unsafe { put_cube(out, all, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let mr = unsafe { &*months };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { put_u32(out, mr.n) };
    for i in 0..(mr.n as usize) {
        // SAFETY: `i < mr.n`.
        let entry = unsafe { &*mr.e.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { put_u32(out, entry.month_id as u32) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe { put_cube(out, &entry.cube, err) });
    }
    let mut at = 0u32;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { len_open(out, &mut at) };
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let st = unsafe { sift_rs_f2a_l1_days_write(days, out.cast::<c_void>(), err) };
    if st.is_ok() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { len_close(out, at) };
    }
    st
}

unsafe fn put_rings(out: *mut StringInfoDataC, ring: *const SiftTopKHeapC, nrings: u32) {
    for q in 0..(nrings as usize) {
        // SAFETY: `q < nrings`.
        let rq = unsafe { &*ring.add(q) };
        let dropped = u8::from(rq.dropped);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            put_u32(out, rq.n);
            strinfo_append(out, ptr::from_ref(&dropped).cast::<c_void>(), 1);
            strinfo_append(out, ptr::from_ref(&rq.excl_bits).cast::<c_void>(), 8);
            if rq.n > 0 {
                strinfo_append(
                    out,
                    rq.e.cast::<c_void>(),
                    size_of::<SiftScopeNewestC>() * (rq.n as usize),
                );
            }
        }
    }
}

unsafe fn put_mmap(out: *mut StringInfoDataC, m: *const SiftMonthMapAccC) {
    // SAFETY: `m` is valid.
    let mr = unsafe { &*m };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { put_u32(out, mr.n) };
    for i in 0..(mr.n as usize) {
        // SAFETY: `i < mr.n`.
        let entry = unsafe { &*mr.e.add(i) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            put_u32(out, entry.month_id as u32);
            put_u32(out, entry.n);
            if entry.n > 0 {
                strinfo_append(out, entry.ord.cast::<c_void>(), 4 * (entry.n as usize));
            }
        }
    }
}

pub(super) unsafe fn put_key(
    v: &SiftBuildViewC,
    k: *const KeyAccC,
    nodes: *const NodeRecC,
    nnodes: u32,
    extra: *const NodeRecC,
    out: *mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `k` and `v.nrings` are valid.
    let kr = unsafe { &*k };
    let total_nodes = nnodes + u32::from(!extra.is_null());
    let rk = RawKey {
        member_total: kr.member_total,
        spill_file: kr.spill_file,
        spill_pad: 0,
        spill_off: kr.spill_off,
        narrivals: kr.narrivals,
        spill_arrival: kr.spill_arrival,
        nnodes: total_nodes,
        has_null_time: kr.has_null_time,
        l2_from_l1: kr.l2_from_l1,
        has_excl: !kr.excl.is_null(),
        pad0: 0,
    };
    // SAFETY: appends `RawKey`, nodes, tables, rings, and monthmap.
    unsafe {
        strinfo_append(
            out,
            ptr::from_ref(&rk).cast::<c_void>(),
            size_of::<RawKey>(),
        );
        if nnodes > 0 {
            strinfo_append(
                out,
                nodes.cast::<c_void>(),
                size_of::<NodeRecC>() * (nnodes as usize),
            );
        }
        if !extra.is_null() {
            strinfo_append(out, extra.cast::<c_void>(), size_of::<NodeRecC>());
        }
    }
    crate::try_status!(
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_rs_f2a_key_tables_put(out, &kr.l2_all, &kr.l2_months, &kr.l2_days, err) }
    );
    if !kr.excl.is_null() {
        // SAFETY: `kr.excl` is non-null.
        let er = unsafe { &*kr.excl };
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe {
            sift_rs_f2a_key_tables_put(out, &er.all, &er.months, &er.days, err)
        });
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        put_rings(out, kr.ring, *v.nrings);
        put_mmap(out, &kr.mmap);
    }
    SiftStatus::Ok
}

pub(super) unsafe fn rd_bytes(
    r: &mut RawRd,
    dst: *mut u8,
    n: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `r.p <= r.end`.
    let rem = unsafe { r.end.offset_from(r.p) } as usize;
    if rem < n {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope build: a damaged run record",
        );
    }
    if n > 0 {
        // SAFETY: `n <= rem`.
        unsafe {
            ptr::copy_nonoverlapping(r.p, dst, n);
            r.p = r.p.add(n);
        }
    }
    SiftStatus::Ok
}

unsafe fn rd_u32(r: &mut RawRd, out: &mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut b = [0u8; 4];
    // SAFETY: reads 4 bytes.
    let st = unsafe { rd_bytes(r, b.as_mut_ptr(), 4, err) };
    if st.is_ok() {
        *out = u32::from_ne_bytes(b);
    }
    st
}

unsafe fn rd_blob(
    r: &mut RawRd,
    ptr_out: &mut *const c_char,
    len_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut len = 0u32;
    // SAFETY: reads length prefix and validates remaining slice.
    crate::try_status!(unsafe { rd_u32(r, &mut len, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rem = unsafe { r.end.offset_from(r.p) } as usize;
    if rem < len as usize {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope build: a damaged run record",
        );
    }
    *ptr_out = r.p.cast::<c_char>();
    *len_out = len;
    // SAFETY: `len <= rem`.
    r.p = unsafe { r.p.add(len as usize) };
    SiftStatus::Ok
}

unsafe fn rd_and_merge_cube(
    r: &mut RawRd,
    err_msg: &str,
    err: *mut SiftErrBuf,
    merge_fn: impl FnOnce(*const SiftScopeCubeAccC) -> SiftStatus,
) -> SiftStatus {
    let mut p: *const c_char = ptr::null();
    let mut len = 0u32;
    // SAFETY: reads cube blob and undumps it.
    crate::try_status!(unsafe { rd_blob(r, &mut p, &mut len, err) });
    let mut c = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
    let mut ok = false;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    crate::try_status!(unsafe { sift_rs_f2a_scube_undump(p, len, c.as_mut_ptr(), &mut ok, err) });
    if !ok {
        return set_err(err, SiftStatus::ErrInvariant, err_msg);
    }
    let st = merge_fn(c.as_ptr());
    // SAFETY: frees temporary cube.
    unsafe { sift_scube_free(c.as_mut_ptr()) };
    st
}

unsafe fn fold_cube(
    r: &mut RawRd,
    dst: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: reads, undumps, and merges cube into `dst`.
    unsafe {
        rd_and_merge_cube(r, "scope build: a damaged cube in a run record", err, |c| {
            // SAFETY: merges temporary cube into `dst`.
            sift_rs_f2a_scube_merge(dst, c, ptr::null(), err)
        })
    }
}

unsafe fn fold_tables(
    shape: SiftScopeShapeC,
    r: &mut RawRd,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: folds `all`, `months`, and `days`.
    crate::try_status!(unsafe { fold_cube(r, all, err) });
    let mut nmonths = 0u32;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { rd_u32(r, &mut nmonths, err) });
    for _ in 0..nmonths {
        let mut mo_u = 0u32;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe { rd_u32(r, &mut mo_u, err) });
        // SAFETY: reads, undumps, and merges month cube into `months`.
        crate::try_status!(unsafe {
            rd_and_merge_cube(
                r,
                "scope build: a damaged month cube in a run record",
                err,
                |c| {
                    // SAFETY: merges month cube into `months`.
                    sift_rs_f2a_smonth_merge_cube(months, shape, mo_u as i32, c, ptr::null(), err)
                },
            )
        });
    }
    let mut p: *const c_char = ptr::null();
    let mut len = 0u32;
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { rd_blob(r, &mut p, &mut len, err) });
    let mut ok = false;
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    crate::try_status!(unsafe { sift_rs_f2a_l1_days_read(p, len, days, &mut ok, err) });
    if !ok {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope build: damaged days in a run record",
        );
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_key_tables_fold`.
///
/// # Safety
/// `p`, `end`, `all`, `months`, `days`, and `next_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_key_tables_fold(
    p: *const c_char,
    end: *const c_char,
    shape: SiftScopeShapeC,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    next_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut r = RawRd {
        p: p.cast::<u8>(),
        end: end.cast::<u8>(),
    };
    // SAFETY: folds key tables and returns updated pointer.
    let st = unsafe { fold_tables(shape, &mut r, all, months, days, err) };
    if st.is_ok() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *next_out = r.p.cast::<c_char>() };
    }
    st
}

unsafe fn fold_rings(
    v: &SiftBuildViewC,
    r: &mut RawRd,
    k: *mut KeyAccC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let nrings = unsafe { *v.nrings } as usize;
    for q in 0..nrings {
        let mut n = 0u32;
        let mut dropped = 0u8;
        let mut excl_bits = 0u64;
        // SAFETY: reads ring header.
        crate::try_status!(unsafe { rd_u32(r, &mut n, err) });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe { rd_bytes(r, &mut dropped, 1, err) });
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            rd_bytes(r, ptr::from_mut(&mut excl_bits).cast::<u8>(), 8, err)
        });
        // SAFETY: `q < nrings`.
        let rq = unsafe { (*k).ring.add(q) };
        for i in 0..n {
            let mut e = MaybeUninit::<SiftScopeNewestC>::zeroed();
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            crate::try_status!(unsafe {
                rd_bytes(
                    r,
                    e.as_mut_ptr().cast::<u8>(),
                    size_of::<SiftScopeNewestC>(),
                    err,
                )
            });
            // SAFETY: initialized above.
            let e = unsafe { e.assume_init() };
            let is_excl = ((excl_bits >> i) & 1) != 0;
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_topk_offer_excl(rq, e.time, e.gidx, e.row_ord, is_excl) };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { (*rq).dropped |= dropped != 0 };
    }
    SiftStatus::Ok
}

unsafe fn rd_u32_val(r: &mut RawRd, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> {
    let mut v = 0u32;
    // SAFETY: reads u32 from `r`.
    let st = unsafe { rd_u32(r, &mut v, err) };
    if st.is_ok() { Ok(v) } else { Err(st) }
}

unsafe fn fold_mmap(r: &mut RawRd, k: *mut KeyAccC, base: u32, err: *mut SiftErrBuf) -> SiftStatus {
    // SAFETY: reads month map entry count.
    let n = match unsafe { rd_u32_val(r, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    for _ in 0..n {
        // SAFETY: reads month id and ordinal count.
        let (mo_u, nord) =
            match unsafe { rd_u32_val(r, err).and_then(|m| Ok((m, rd_u32_val(r, err)?))) } {
                Ok(v) => v,
                Err(st) => return st,
            };
        for _ in 0..nord {
            // SAFETY: reads ordinal offset.
            let o = match unsafe { rd_u32_val(r, err) } {
                Ok(v) => v,
                Err(st) => return st,
            };
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            crate::try_status!(unsafe {
                sift_rs_f2a_mmap_add(&mut (*k).mmap, mo_u as i32, base + o, err)
            });
        }
    }
    SiftStatus::Ok
}

pub(super) unsafe fn fold_key_body(
    b: *mut c_void,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    r: &mut RawRd,
    rk: &RawKey,
    run_nodes_out: &mut SiftScopeSectionC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let rn_len = u64::from(rk.nnodes) * (size_of::<NodeRecC>() as u64);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let rem = unsafe { r.end.offset_from(r.p) } as u64;
    if rn_len > rem {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope build: damaged nodes in run",
        );
    }
    *run_nodes_out = SiftScopeSectionC {
        p: r.p.cast::<c_char>(),
        len: rn_len,
        off: 0,
        read: ptr::null(),
        arg: ptr::null_mut(),
    };
    // SAFETY: `rn_len <= rem`.
    r.p = unsafe { r.p.add(rn_len as usize) };
    // SAFETY: folds included/excluded tables, rings, and monthmap.
    let mut st = unsafe {
        fold_tables(
            sp.shape,
            r,
            &mut (*k).l2_all,
            &mut (*k).l2_months,
            &mut (*k).l2_days,
            err,
        )
    };
    if st.is_ok() && rk.has_excl {
        // SAFETY: ensures excl tables allocated and folds them.
        st = unsafe { sift_rs_f2a_sbld_ensure_excl(b, k, err) };
        if st.is_ok() {
            // SAFETY: `(*k).excl` is initialized by `sift_rs_f2a_sbld_ensure_excl`.
            let ex = unsafe { &mut *(*k).excl };
            // SAFETY: folds excluded tables.
            st =
                unsafe { fold_tables(sp.shape, r, &mut ex.all, &mut ex.months, &mut ex.days, err) };
        }
    }
    crate::try_status!(st);
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { fold_rings(v, r, k, err) });
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let narr = unsafe { (*k).narrivals };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { fold_mmap(r, k, narr, err) });
    if r.p != r.end {
        return set_err(
            err,
            SiftStatus::ErrInvariant,
            "scope build: a run record longer than its key",
        );
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe {
        (*k).member_total += rk.member_total;
        (*k).has_null_time |= rk.has_null_time;
    }
    SiftStatus::Ok
}

pub(super) unsafe fn fold_key(
    b: *mut c_void,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    r: &mut RawRd,
    l1_sec: *const SiftScopeSectionC,
    nodes: *mut SiftScopePoolC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and reads `RawKey`.
    unsafe { sift_f2a_bld_phase_visit(1) };
    let mut rk = MaybeUninit::<RawKey>::zeroed();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe {
        rd_bytes(r, rk.as_mut_ptr().cast::<u8>(), size_of::<RawKey>(), err)
    });
    // SAFETY: initialized above.
    let rk = unsafe { rk.assume_init() };
    let mut run_nodes = crate::f2a_cube_ffi::empty_section();
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    crate::try_status!(unsafe { fold_key_body(b, v, sp, k, r, &rk, &mut run_nodes, err) });
    if rk.spill_file >= 0 {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            (*k).spill_file = rk.spill_file;
            (*k).spill_off = rk.spill_off;
            (*k).spill_arrival = rk.spill_arrival;
        }
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        crate::try_status!(unsafe {
            sift_rs_f2a_sbld_unspill(b, k, l1_sec, &run_nodes, rk.nnodes, err)
        });
    }
    if rk.l2_from_l1 {
        crate::try_status!(
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_rs_f2a_sbld_l2_from_nodes(b, k, l1_sec, &run_nodes, rk.nnodes, err) }
        );
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let narr = unsafe { (*k).narrivals };
    for j in 0..rk.nnodes {
        let mut node = MaybeUninit::<NodeRecC>::zeroed();
        // SAFETY: C-ABI POD struct is valid when zero-initialized or initialized by FFI call.
        crate::try_status!(unsafe { sbld_node_at(&run_nodes, j, node.assume_init_mut(), err) });
        // SAFETY: initialized above.
        let mut node = unsafe { node.assume_init() };
        node.first_arrival += narr;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        crate::try_status!(unsafe {
            sift_rs_f2a_scpool_append(
                nodes,
                ptr::from_ref(&node).cast::<c_void>(),
                size_of::<NodeRecC>() as u64,
                err,
            )
        });
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { (*k).narrivals += rk.narrivals };
    SiftStatus::Ok
}

/* ---- Runs: write, cut, merge, raw iterator ---- */
