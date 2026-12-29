use super::*;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
unsafe fn len_open(out: *mut StringInfoDataC, at_out: &mut u32) {
    let at = unsafe { (*out).len } as u32;
    *at_out = at;
    unsafe { strinfo_append(out, ptr::from_ref(&at).cast(), 4) };
}
fn len_close(out: &mut StringInfoDataC, at: u32) {
    unsafe {
        let len = (out.len as u32) - at - 4;
        ptr::copy_nonoverlapping(
            ptr::from_ref(&len).cast::<u8>(),
            out.data.cast::<u8>().add(at as usize),
            4,
        );
    }
}
unsafe fn put_u32(out: *mut StringInfoDataC, v: u32) {
    unsafe { strinfo_append(out, ptr::from_ref(&v).cast(), 4) };
}
unsafe fn put_cube(
    out: *mut StringInfoDataC,
    c: *const SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut at = 0u32;
        len_open(out, &mut at);
        let st = crate::status_of(err, sift_rs_f2a_scube_dump(out.cast(), c));
        if st.is_ok() {
            len_close(&mut *(out), at);
        }
        st
    })
}
pub unsafe fn sift_rs_f2a_key_tables_put(
    out: *mut StringInfoDataC,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::try_status!(crate::status_of(err, put_cube(out, all)));
        let mr = &*months;
        put_u32(out, mr.n);
        for entry in opt_slice(mr.e, mr.n as usize) {
            put_u32(out, entry.month_id as u32);
            crate::try_status!(crate::status_of(err, put_cube(out, &entry.cube)));
        }
        let mut at = 0u32;
        len_open(out, &mut at);
        let st = crate::status_of(err, sift_rs_f2a_l1_days_write(days, out.cast()));
        if st.is_ok() {
            len_close(&mut *(out), at);
        }
        st
    })
}
unsafe fn put_rings(out: *mut StringInfoDataC, ring: &[SiftTopKHeapC]) {
    unsafe {
        for rq in ring {
            let dropped = u8::from(rq.dropped);
            put_u32(out, rq.n);
            strinfo_append(out, ptr::from_ref(&dropped).cast(), 1);
            strinfo_append(out, ptr::from_ref(&rq.excl_bits).cast(), 8);
            if rq.n > 0 {
                strinfo_append(
                    out,
                    rq.e.cast(),
                    size_of::<SiftScopeNewestC>() * (rq.n as usize),
                );
            }
        }
    }
}
unsafe fn put_mmap(out: *mut StringInfoDataC, mr: &SiftMonthMapAccC) {
    unsafe {
        put_u32(out, mr.n);
        for entry in opt_slice(mr.e, mr.n as usize) {
            put_u32(out, entry.month_id as u32);
            put_u32(out, entry.n);
            if entry.n > 0 {
                strinfo_append(out, entry.ord.cast(), 4 * (entry.n as usize));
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
    out: &mut StringInfoDataC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
    unsafe {
        strinfo_append(out, ptr::from_ref(&rk).cast(), size_of::<RawKey>());
        if nnodes > 0 {
            strinfo_append(out, nodes.cast(), size_of::<NodeRecC>() * (nnodes as usize));
        }
        if !extra.is_null() {
            strinfo_append(out, extra.cast(), size_of::<NodeRecC>());
        }
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_key_tables_put(out, &kr.l2_all, &kr.l2_months, &kr.l2_days)
        ));
        if !kr.excl.is_null() {
            let er = &*kr.excl;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_key_tables_put(out, &er.all, &er.months, &er.days)
            ));
        }
        put_rings(out, opt_slice(kr.ring, (*v.nrings) as usize));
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
    unsafe {
        let rem = r.end.offset_from(r.p) as usize;
        if rem < n {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope build: a damaged run record",
            );
        }
        if n > 0 {
            ptr::copy_nonoverlapping(r.p, dst, n);
            r.p = r.p.add(n);
        }
        SiftStatus::Ok
    }
}
unsafe fn rd_u32(r: &mut RawRd, out: &mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut b = [0u8; 4];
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
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut len = 0u32;
        crate::try_status!(rd_u32(r, &mut len, err));
        let rem = r.end.offset_from(r.p) as usize;
        if rem < len as usize {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope build: a damaged run record",
            );
        }
        *ptr_out = r.p.cast::<c_char>();
        *len_out = len;
        r.p = r.p.add(len as usize);
        SiftStatus::Ok
    })
}
unsafe fn rd_and_merge_cube(
    r: &mut RawRd,
    err_msg: &str,
    err: *mut SiftErrBuf,
    merge_fn: impl FnOnce(*const SiftScopeCubeAccC) -> SiftStatus,
) -> SiftStatus {
    unsafe {
        let (mut p, mut len) = (ptr::null(), 0u32);
        crate::try_status!(crate::status_of(err, rd_blob(r, &mut p, &mut len)));
        let mut c = SiftScopeCubeAccC::default();
        let mut ok = false;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_scube_undump(p, len, &raw mut c, &mut ok)
        ));
        if !ok {
            return set_err(err, SiftStatus::ErrInvariant, err_msg);
        }
        let st = merge_fn(&raw const c);
        sift_scube_free(&raw mut c);
        st
    }
}
unsafe fn fold_cube(
    r: &mut RawRd,
    dst: *mut SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        rd_and_merge_cube(r, "scope build: a damaged cube in a run record", err, |c| {
            crate::status_of(err, sift_rs_f2a_scube_merge(dst, c, ptr::null()))
        })
    })
}
unsafe fn fold_tables(
    shape: SiftScopeShapeC,
    r: &mut RawRd,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        crate::try_status!(crate::status_of(err, fold_cube(r, all)));
        let mut nmonths = 0u32;
        crate::try_status!(rd_u32(r, &mut nmonths, err));
        for _ in 0..nmonths {
            let mut mo_u = 0u32;
            crate::try_status!(rd_u32(r, &mut mo_u, err));
            crate::try_status!(rd_and_merge_cube(
                r,
                "scope build: a damaged month cube in a run record",
                err,
                |c| {
                    crate::status_of(
                        err,
                        sift_rs_f2a_smonth_merge_cube(months, shape, mo_u as i32, c, ptr::null()),
                    )
                },
            ));
        }
        let (mut p, mut len) = (ptr::null(), 0u32);
        crate::try_status!(crate::status_of(err, rd_blob(r, &mut p, &mut len)));
        let mut ok = false;
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_l1_days_read(p, len, days, &mut ok)
        ));
        if !ok {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope build: damaged days in a run record",
            );
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_key_tables_fold(
    p: *const c_char,
    end: *const c_char,
    shape: SiftScopeShapeC,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    next_out: &mut *const c_char,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let mut r = RawRd {
            p: p.cast::<u8>(),
            end: end.cast::<u8>(),
        };
        let st = crate::status_of(err, fold_tables(shape, &mut r, all, months, days));
        if st.is_ok() {
            *next_out = r.p.cast::<c_char>();
        }
        st
    })
}
unsafe fn fold_rings(
    v: &SiftBuildViewC,
    r: &mut RawRd,
    k: &mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let nrings = (*v.nrings) as usize;
        for q in 0..nrings {
            let (mut n, mut dropped, mut excl_bits) = (0u32, 0u8, 0u64);
            crate::try_status!(rd_u32(r, &mut n, err));
            crate::try_status!(rd_bytes(r, &mut dropped, 1, err));
            crate::try_status!(rd_bytes(
                r,
                ptr::from_mut(&mut excl_bits).cast::<u8>(),
                8,
                err
            ));
            let rq = k.ring.add(q);
            for i in 0..n {
                let mut e: SiftScopeNewestC = FromZeros::new_zeroed();
                crate::try_status!(rd_bytes(
                    r,
                    (&raw mut e).cast::<u8>(),
                    size_of::<SiftScopeNewestC>(),
                    err,
                ));
                let is_excl = ((excl_bits >> i) & 1) != 0;
                sift_topk_offer_excl(rq, e.time, e.gidx, e.row_ord, is_excl);
            }
            (*rq).dropped |= dropped != 0;
        }
        SiftStatus::Ok
    })
}
unsafe fn rd_u32_val(r: &mut RawRd, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> {
    let mut v = 0u32;
    let st = unsafe { rd_u32(r, &mut v, err) };
    if st.is_ok() { Ok(v) } else { Err(st) }
}
unsafe fn fold_mmap(r: &mut RawRd, k: *mut KeyAccC, base: u32) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let n = sift_pg_base::try_status!(value, rd_u32_val(r, err));
        for _ in 0..n {
            let (mo_u, nord) = sift_pg_base::try_status!(
                value,
                rd_u32_val(r, err).and_then(|m| Ok((m, rd_u32_val(r, err)?)))
            );
            for _ in 0..nord {
                let o = sift_pg_base::try_status!(value, rd_u32_val(r, err));
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_mmap_add(&mut (*k).mmap, mo_u as i32, base + o)
                ));
            }
        }
        SiftStatus::Ok
    })
}
pub(super) unsafe fn fold_key_body(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    r: &mut RawRd,
    rk: &RawKey,
    run_nodes_out: &mut SiftScopeSectionC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let rn_len = u64::from(rk.nnodes) * (size_of::<NodeRecC>() as u64);
        let rem = r.end.offset_from(r.p) as u64;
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
        r.p = r.p.add(rn_len as usize);
        let mut st = crate::status_of(
            err,
            fold_tables(
                sp.shape,
                r,
                &mut (*k).l2_all,
                &mut (*k).l2_months,
                &mut (*k).l2_days,
            ),
        );
        if st.is_ok() && rk.has_excl {
            st = crate::status_of(err, sift_rs_f2a_sbld_ensure_excl(b, k));
            if st.is_ok() {
                let ex = &mut *(*k).excl;
                st = crate::status_of(
                    err,
                    fold_tables(sp.shape, r, &mut ex.all, &mut ex.months, &mut ex.days),
                );
            }
        }
        crate::try_status!(st);
        crate::try_status!(crate::status_of(err, fold_rings(v, r, &mut *(k))));
        let narr = (*k).narrivals;
        crate::try_status!(crate::status_of(err, fold_mmap(r, k, narr)));
        if r.p != r.end {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope build: a run record longer than its key",
            );
        }
        (*k).member_total += rk.member_total;
        (*k).has_null_time |= rk.has_null_time;
        SiftStatus::Ok
    })
}
pub(super) unsafe fn fold_key(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    r: &mut RawRd,
    l1_sec: *const SiftScopeSectionC,
    nodes: *mut SiftScopePoolC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2a_bld_phase_visit(1);
        let mut rk: RawKey = FromZeros::new_zeroed();
        crate::try_status!(rd_bytes(
            r,
            (&raw mut rk).cast::<u8>(),
            size_of::<RawKey>(),
            err
        ));
        let mut run_nodes = crate::f2::cube::empty_section();
        crate::try_status!(crate::status_of(
            err,
            fold_key_body(b, v, sp, k, r, &rk, &mut run_nodes)
        ));
        if rk.spill_file >= 0 {
            (*k).spill_file = rk.spill_file;
            (*k).spill_off = rk.spill_off;
            (*k).spill_arrival = rk.spill_arrival;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_sbld_unspill(b, k, l1_sec, &run_nodes, rk.nnodes)
            ));
        }
        if rk.l2_from_l1 {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_sbld_l2_from_nodes(b, k, &*l1_sec, &run_nodes, rk.nnodes)
            ));
        }
        let narr = (*k).narrivals;
        for j in 0..rk.nnodes {
            let mut node: NodeRecC = FromZeros::new_zeroed();
            crate::try_status!(crate::status_of(
                err,
                sbld_node_at(&run_nodes, j, &mut node)
            ));
            node.first_arrival += narr;
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_scpool_append(
                    nodes,
                    ptr::from_ref(&node).cast(),
                    size_of::<NodeRecC>() as u64
                )
            ));
        }
        (*k).narrivals += rk.narrivals;
        SiftStatus::Ok
    }
}
/* ---- Runs: write, cut, merge, raw iterator ---- */
