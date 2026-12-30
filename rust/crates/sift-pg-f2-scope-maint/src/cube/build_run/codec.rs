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
        sift_pg_base::guard::copy_opt(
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
    unsafe {
        let mut at = 0u32;
        len_open(out, &mut at);
        let st = sift_rs_f2a_scube_dump(out.cast(), c);
        if st.is_ok() {
            len_close(&mut *(out), at);
        }
        st
    }
}
unsafe fn sday_dump(
    out: *mut StringInfoDataC,
    days: *const SiftScopeDayTableC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if days.is_null() {
            return Ok(());
        }
        let dr = &*days;
        if dr.n == 0 {
            return Ok(());
        }
        let n = dr.n as usize;
        let nmeas = usize::from(dr.shape.nmeas);
        strinfo_append(
            out,
            ptr::from_ref(&dr.shape).cast(),
            size_of::<SiftScopeShapeC>(),
        );
        put_u32(out, dr.n);
        let entries = opt_slice(dr.e, n);
        let dense = entries
            .iter()
            .enumerate()
            .all(|(i, e)| e.slot as usize == i);
        if dense {
            strinfo_append(out, dr.e.cast(), n * size_of::<SiftScopeDayEntryC>());
            if nmeas > 0 {
                strinfo_append(
                    out,
                    dr.meas.cast(),
                    n * nmeas * size_of::<SiftScopeLeafAggC>(),
                );
            }
        } else {
            for (i, e) in entries.iter().enumerate() {
                let mut ce = *e;
                ce.slot = i as u32;
                strinfo_append(
                    out,
                    ptr::from_ref(&ce).cast(),
                    size_of::<SiftScopeDayEntryC>(),
                );
            }
            if nmeas > 0 {
                let mstride = nmeas * size_of::<SiftScopeLeafAggC>();
                for e in entries {
                    strinfo_append(out, dr.meas.add((e.slot as usize) * nmeas).cast(), mstride);
                }
            }
        }
        Ok(())
    }
}
unsafe fn sday_undump(
    p: *const c_char,
    len: u32,
    shape: SiftScopeShapeC,
    dst: *mut SiftScopeDayTableC,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if len == 0 {
            *ok_out = true;
            return Ok(());
        }
        let hdr_sz = size_of::<SiftScopeShapeC>() + size_of::<u32>();
        let total = len as usize;
        if total < hdr_sz {
            *ok_out = false;
            return Ok(());
        }
        let base = p.cast::<u8>();
        let mut dshape = SiftScopeShapeC::default();
        sift_pg_base::guard::copy_opt(
            base,
            ptr::from_mut(&mut dshape).cast::<u8>(),
            size_of::<SiftScopeShapeC>(),
        );
        let mut nb = [0u8; 4];
        sift_pg_base::guard::copy_opt(base.add(size_of::<SiftScopeShapeC>()), nb.as_mut_ptr(), 4);
        let n = u32::from_ne_bytes(nb);
        let nmeas = usize::from(dshape.nmeas);
        if u32::from(dshape.nmeas) > crate::f2::cube::abi::SIFT_SCOPE_MEAS_CAP {
            *ok_out = false;
            return Ok(());
        }
        let nu = n as usize;
        let Some(e_bytes) = nu.checked_mul(size_of::<SiftScopeDayEntryC>()) else {
            *ok_out = false;
            return Ok(());
        };
        let Some(nleaves) = nu.checked_mul(nmeas) else {
            *ok_out = false;
            return Ok(());
        };
        let Some(m_bytes) = nleaves.checked_mul(size_of::<SiftScopeLeafAggC>()) else {
            *ok_out = false;
            return Ok(());
        };
        if hdr_sz
            .checked_add(e_bytes)
            .and_then(|v| v.checked_add(m_bytes))
            != Some(total)
        {
            *ok_out = false;
            return Ok(());
        }
        let mut entries = vec![SiftScopeDayEntryC::default(); nu];
        if e_bytes > 0 {
            sift_pg_base::guard::copy_opt(
                base.add(hdr_sz),
                entries.as_mut_ptr().cast::<u8>(),
                e_bytes,
            );
        }
        if entries.iter().any(|e| e.slot >= n) {
            *ok_out = false;
            return Ok(());
        }
        let mut leaves = if nleaves > 0 {
            let mut v = vec![SiftScopeLeafAggC::default(); nleaves];
            sift_pg_base::guard::copy_opt(
                base.add(hdr_sz + e_bytes),
                v.as_mut_ptr().cast::<u8>(),
                m_bytes,
            );
            v
        } else {
            Vec::new()
        };
        let tmp = SiftScopeDayTableC {
            shape: dshape,
            e: if entries.is_empty() {
                ptr::null_mut()
            } else {
                entries.as_mut_ptr()
            },
            meas: if leaves.is_empty() {
                ptr::null_mut()
            } else {
                leaves.as_mut_ptr()
            },
            n,
            cap: n,
            ..SiftScopeDayTableC::default()
        };
        crate::f2::cube::dayblock::sift_rs_f2a_sday_merge(dst, shape, &tmp, ptr::null())?;
        *ok_out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_key_tables_put(
    out: *mut StringInfoDataC,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        put_cube(out, all)?;
        let mr = &*months;
        put_u32(out, mr.n);
        for entry in opt_slice(mr.e, mr.n as usize) {
            put_u32(out, entry.month_id as u32);
            put_cube(out, &entry.cube)?;
        }
        let mut at = 0u32;
        len_open(out, &mut at);
        let st = sday_dump(out, days);
        if st.is_ok() {
            len_close(&mut *(out), at);
        }
        st
    }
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
) -> Result<(), sift_host::SiftError> {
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
        sift_rs_f2a_key_tables_put(out, &kr.l2_all, &kr.l2_months, &kr.l2_days)?;
        if !kr.excl.is_null() {
            let er = &*kr.excl;
            sift_rs_f2a_key_tables_put(out, &er.all, &er.months, &er.days)?;
        }
        put_rings(out, opt_slice(kr.ring, (*v.nrings) as usize));
        put_mmap(out, &kr.mmap);
    }
    Ok(())
}
pub(super) unsafe fn rd_bytes(
    r: &mut RawRd,
    dst: *mut u8,
    n: usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rem = r.end.offset_from(r.p) as usize;
        if rem < n {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope build: a damaged run record",
            ));
        }
        if n > 0 {
            sift_pg_base::guard::copy_opt(r.p, dst, n);
            r.p = r.p.add(n);
        }
        Ok(())
    }
}
unsafe fn rd_u32(r: &mut RawRd, out: &mut u32) -> Result<(), sift_host::SiftError> {
    let mut b = [0u8; 4];
    let st = unsafe { rd_bytes(r, b.as_mut_ptr(), 4) };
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
    unsafe {
        let mut len = 0u32;
        crate::call_host_ptr(|err| crate::status_of(err, rd_u32(r, &mut len)))?;
        let rem = r.end.offset_from(r.p) as usize;
        if rem < len as usize {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope build: a damaged run record",
            ));
        }
        *ptr_out = r.p.cast::<c_char>();
        *len_out = len;
        r.p = r.p.add(len as usize);
        Ok(())
    }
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
        crate::try_status!(crate::status_of(err, rd_u32(r, &mut nmonths)));
        for _ in 0..nmonths {
            let mut mo_u = 0u32;
            crate::try_status!(crate::status_of(err, rd_u32(r, &mut mo_u)));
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
            sday_undump(p, len, shape, days, &mut ok)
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
    unsafe {
        let mut r = RawRd {
            p: p.cast::<u8>(),
            end: end.cast::<u8>(),
        };
        let st = fold_tables(shape, &mut r, all, months, days);
        if st.is_ok() {
            *next_out = r.p.cast::<c_char>();
        }
        st
    }
}
unsafe fn fold_rings(
    v: &SiftBuildViewC,
    r: &mut RawRd,
    k: &mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nrings = (*v.nrings) as usize;
        for q in 0..nrings {
            let (mut n, mut dropped, mut excl_bits) = (0u32, 0u8, 0u64);
            rd_u32(r, &mut n)?;
            rd_bytes(r, &mut dropped, 1)?;
            rd_bytes(r, ptr::from_mut(&mut excl_bits).cast::<u8>(), 8)?;
            let rq = k.ring.add(q);
            for i in 0..n {
                let mut e: SiftScopeNewestC = FromZeros::new_zeroed();
                rd_bytes(r, (&raw mut e).cast::<u8>(), size_of::<SiftScopeNewestC>())?;
                let is_excl = ((excl_bits >> i) & 1) != 0;
                sift_topk_offer_excl(rq, e.time, e.gidx, e.row_ord, is_excl);
            }
            (*rq).dropped |= dropped != 0;
        }
        Ok(())
    }
}
unsafe fn rd_u32_val(r: &mut RawRd) -> Result<u32, sift_host::SiftError> {
    let mut v = 0u32;
    unsafe { rd_u32(r, &mut v) }?;
    Ok(v)
}
unsafe fn fold_mmap(r: &mut RawRd, k: *mut KeyAccC, base: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = rd_u32_val(r)?;
        for _ in 0..n {
            let (mo_u, nord) = rd_u32_val(r).and_then(|m| Ok((m, rd_u32_val(r)?)))?;
            for _ in 0..nord {
                let o = rd_u32_val(r)?;
                sift_rs_f2a_mmap_add(&mut (*k).mmap, mo_u as i32, base + o)?;
            }
        }
        Ok(())
    }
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
    unsafe {
        let rn_len = u64::from(rk.nnodes) * (size_of::<NodeRecC>() as u64);
        let rem = r.end.offset_from(r.p) as u64;
        if rn_len > rem {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope build: damaged nodes in run",
            ));
        }
        *run_nodes_out = SiftScopeSectionC {
            p: r.p.cast::<c_char>(),
            len: rn_len,
            off: 0,
            read: ptr::null(),
            arg: ptr::null_mut(),
        };
        r.p = r.p.add(rn_len as usize);
        let mut st = fold_tables(
            sp.shape,
            r,
            &mut (*k).l2_all,
            &mut (*k).l2_months,
            &mut (*k).l2_days,
        );
        if st.is_ok() && rk.has_excl {
            st = sift_rs_f2a_sbld_ensure_excl(b, k);
            if st.is_ok() {
                let ex = &mut *(*k).excl;
                st = fold_tables(sp.shape, r, &mut ex.all, &mut ex.months, &mut ex.days);
            }
        }
        st?;
        fold_rings(v, r, &mut *(k))?;
        let narr = (*k).narrivals;
        fold_mmap(r, k, narr)?;
        if r.p != r.end {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope build: a run record longer than its key",
            ));
        }
        (*k).member_total += rk.member_total;
        (*k).has_null_time |= rk.has_null_time;
        Ok(())
    }
}
pub(super) unsafe fn fold_key(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    r: &mut RawRd,
    l1_sec: *const SiftScopeSectionC,
    nodes: *mut SiftScopePoolC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_bld_phase_visit(1);
        let mut rk: RawKey = FromZeros::new_zeroed();
        rd_bytes(r, (&raw mut rk).cast::<u8>(), size_of::<RawKey>())?;
        let mut run_nodes = crate::f2::cube::empty_section();
        fold_key_body(b, v, sp, k, r, &rk, &mut run_nodes)?;
        if rk.spill_file >= 0 {
            (*k).spill_file = rk.spill_file;
            (*k).spill_off = rk.spill_off;
            (*k).spill_arrival = rk.spill_arrival;
            sift_rs_f2a_sbld_unspill(b, k, l1_sec, &run_nodes, rk.nnodes)?;
        }
        if rk.l2_from_l1 {
            sift_rs_f2a_sbld_l2_from_nodes(b, k, &*l1_sec, &run_nodes, rk.nnodes)?;
        }
        let narr = (*k).narrivals;
        for j in 0..rk.nnodes {
            let mut node: NodeRecC = FromZeros::new_zeroed();
            sbld_node_at(&run_nodes, j, &mut node)?;
            node.first_arrival += narr;
            sift_rs_f2a_scpool_append(
                nodes,
                ptr::from_ref(&node).cast(),
                size_of::<NodeRecC>() as u64,
            )?;
        }
        (*k).narrivals += rk.narrivals;
        Ok(())
    }
}
/* ---- Runs: write, cut, merge, raw iterator ---- */
