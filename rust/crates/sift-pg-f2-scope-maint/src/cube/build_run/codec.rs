use super::*;
use crate::cube::abi::Section;
use crate::cube::out::ScopeOut;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::PgBytes;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::record_bytes;
/// The memory bytes of `values`, which a run file keeps for the same process.
unsafe fn raw_bytes<T>(values: &[T]) -> &[u8] {
    unsafe { opt_slice(values.as_ptr().cast(), size_of_val(values)) }
}
fn put_u32(out: &mut PgBytes<'_>, v: u32) -> Result<(), SiftError> {
    out.append(&v.to_ne_bytes())
}
/// Appends what `body` writes behind its length.
fn put_sized(
    out: &mut PgBytes<'_>,
    body: impl FnOnce(&mut PgBytes<'_>) -> Result<(), SiftError>,
) -> Result<(), SiftError> {
    let at = out.len();
    put_u32(out, 0)?;
    body(out)?;
    let len = (out.len() - at - 4) as u32;
    out.as_mut_slice()[at..at + 4].copy_from_slice(&len.to_ne_bytes());
    Ok(())
}
unsafe fn put_cube(out: &mut PgBytes<'_>, c: *const SiftScopeCubeAccC) -> Result<(), SiftError> {
    put_sized(out, |out| unsafe { sift_rs_f2a_scube_dump(out, c) })
}
unsafe fn sday_dump(out: &mut PgBytes<'_>, days: *const SiftScopeDayTableC) -> Result<(), SiftError> {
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
        out.append(raw_bytes(core::slice::from_ref(&dr.shape)))?;
        put_u32(out, dr.n)?;
        let entries = opt_slice(dr.e, n);
        let dense = entries.iter().enumerate().all(|(i, e)| e.slot as usize == i);
        if dense {
            out.append(raw_bytes(entries))?;
            if nmeas > 0 {
                out.append(raw_bytes(opt_slice(dr.meas, n * nmeas)))?;
            }
        } else {
            for (i, e) in entries.iter().enumerate() {
                let mut ce = *e;
                ce.slot = i as u32;
                out.append(raw_bytes(core::slice::from_ref(&ce)))?;
            }
            if nmeas > 0 {
                for e in entries {
                    out.append(raw_bytes(opt_slice(dr.meas.add((e.slot as usize) * nmeas), nmeas)))?;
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
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if len == 0 {
            return Ok(true);
        }
        let hdr_sz = size_of::<SiftScopeShapeC>() + size_of::<u32>();
        let total = len as usize;
        if total < hdr_sz {
            return Ok(false);
        }
        let base = p.cast::<u8>();
        let mut dshape = SiftScopeShapeC::default();
        sift_pg_base::guard::copy_opt(base, ptr::from_mut(&mut dshape).cast::<u8>(), size_of::<SiftScopeShapeC>());
        let mut nb = [0u8; 4];
        sift_pg_base::guard::copy_opt(base.add(size_of::<SiftScopeShapeC>()), nb.as_mut_ptr(), 4);
        let n = u32::from_ne_bytes(nb);
        let nmeas = usize::from(dshape.nmeas);
        if u32::from(dshape.nmeas) > crate::f2::cube::abi::SIFT_SCOPE_MEAS_CAP {
            return Ok(false);
        }
        let nu = n as usize;
        let Some(e_bytes) = nu.checked_mul(size_of::<SiftScopeDayEntryC>()) else {
            return Ok(false);
        };
        let Some(nleaves) = nu.checked_mul(nmeas) else {
            return Ok(false);
        };
        let Some(m_bytes) = nleaves.checked_mul(size_of::<SiftScopeLeafAggC>()) else {
            return Ok(false);
        };
        if hdr_sz.checked_add(e_bytes).and_then(|v| v.checked_add(m_bytes)) != Some(total) {
            return Ok(false);
        }
        let mut entries = vec![SiftScopeDayEntryC::default(); nu];
        if e_bytes > 0 {
            sift_pg_base::guard::copy_opt(base.add(hdr_sz), entries.as_mut_ptr().cast::<u8>(), e_bytes);
        }
        if entries.iter().any(|e| e.slot >= n) {
            return Ok(false);
        }
        let mut leaves = if nleaves > 0 {
            let mut v = vec![SiftScopeLeafAggC::default(); nleaves];
            sift_pg_base::guard::copy_opt(base.add(hdr_sz + e_bytes), v.as_mut_ptr().cast::<u8>(), m_bytes);
            v
        } else {
            Vec::new()
        };
        let tmp = SiftScopeDayTableC {
            shape: dshape,
            e: if entries.is_empty() { ptr::null_mut() } else { entries.as_mut_ptr() },
            meas: if leaves.is_empty() { ptr::null_mut() } else { leaves.as_mut_ptr() },
            n,
            cap: n,
            ..SiftScopeDayTableC::default()
        };
        crate::f2::cube::dayblock::sift_rs_f2a_sday_merge(dst, shape, &tmp)?;
        Ok(true)
    }
}
pub unsafe fn sift_rs_f2a_key_tables_put(
    out: &mut PgBytes<'_>,
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        put_cube(out, all)?;
        let mr = &*months;
        put_u32(out, mr.n)?;
        for entry in opt_slice(mr.e, mr.n as usize) {
            put_u32(out, entry.month_id as u32)?;
            put_cube(out, &entry.cube)?;
        }
        put_sized(out, |out| sday_dump(out, days))
    }
}
unsafe fn put_rings(out: &mut PgBytes<'_>, ring: &[SiftTopKHeapC]) -> Result<(), SiftError> {
    for rq in ring {
        put_u32(out, rq.n)?;
        out.append(&[u8::from(rq.dropped)])?;
        out.append(&rq.excl_bits.to_ne_bytes())?;
        out.append(unsafe { raw_bytes(opt_slice(rq.e, rq.n as usize)) })?;
    }
    Ok(())
}
unsafe fn put_mmap(out: &mut PgBytes<'_>, mr: &SiftMonthMapAccC) -> Result<(), SiftError> {
    put_u32(out, mr.n)?;
    for entry in unsafe { opt_slice(mr.e, mr.n as usize) } {
        put_u32(out, entry.month_id as u32)?;
        put_u32(out, entry.n)?;
        out.append(record_bytes(unsafe { opt_slice(entry.ord, entry.n as usize) }))?;
    }
    Ok(())
}
/// Writes the record of a key to `pool`: its nodes go there from where they are, `buf` holds only its tables.
pub(super) unsafe fn write_key(
    v: &SiftBuildViewC,
    pool: *mut SiftScopePoolC,
    k: &KeyAccC,
    nodes: &[NodeRecC],
    extra: Option<&NodeRecC>,
    buf: &mut PgBytes<'_>,
) -> Result<(), sift_host::SiftError> {
    let extra = extra.map_or(&[][..], core::slice::from_ref);
    let rk = RawKey {
        member_total: k.member_total,
        spill_file: k.spill_file,
        spill_pad: 0,
        spill_off: k.spill_off,
        narrivals: k.narrivals,
        spill_arrival: k.spill_arrival,
        nnodes: (nodes.len() + extra.len()) as u32,
        has_null_time: k.has_null_time,
        l2_from_l1: k.l2_from_l1,
        has_excl: !k.excl.is_null(),
        pad0: 0,
    };
    unsafe {
        buf.clear();
        sift_rs_f2a_key_tables_put(buf, &k.l2_all, &k.l2_months, &k.l2_days)?;
        if !k.excl.is_null() {
            let er = &*k.excl;
            sift_rs_f2a_key_tables_put(buf, &er.all, &er.months, &er.days)?;
        }
        put_rings(buf, opt_slice(k.ring, (*v.nrings) as usize))?;
        put_mmap(buf, &k.mmap)?;
        let len = size_of::<RawKey>() + size_of_val(nodes) + size_of_val(extra) + buf.len();
        let head = RawHead { ord: k.ord, len: len as u32 };
        sift_rs_f2a_scpool_append(pool, ptr::from_ref(&head).cast(), size_of::<RawHead>() as u64)?;
        sift_rs_f2a_scpool_append(pool, ptr::from_ref(&rk).cast(), size_of::<RawKey>() as u64)?;
        sift_rs_f2a_scpool_append(pool, nodes.as_ptr().cast(), size_of_val(nodes) as u64)?;
        sift_rs_f2a_scpool_append(pool, extra.as_ptr().cast(), size_of_val(extra) as u64)?;
        (*pool).append(buf.as_slice())
    }
}
pub(super) unsafe fn rd_bytes(r: &mut RawRd, dst: *mut u8, n: usize) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rem = r.end.offset_from(r.p) as usize;
        if rem < n {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope build: a damaged run record"));
        }
        if n > 0 {
            sift_pg_base::guard::copy_opt(r.p, dst, n);
            r.p = r.p.add(n);
        }
        Ok(())
    }
}
unsafe fn rd_u32(r: &mut RawRd) -> Result<u32, sift_host::SiftError> {
    let mut b = [0u8; 4];
    unsafe { rd_bytes(r, b.as_mut_ptr(), 4) }?;
    Ok(u32::from_ne_bytes(b))
}
unsafe fn rd_blob(r: &mut RawRd) -> Result<(*const c_char, u32), sift_host::SiftError> {
    unsafe {
        let len = rd_u32(r)?;
        let rem = r.end.offset_from(r.p) as usize;
        if rem < len as usize {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope build: a damaged run record"));
        }
        let p = r.p.cast::<c_char>();
        r.p = r.p.add(len as usize);
        Ok((p, len))
    }
}
unsafe fn rd_and_merge_cube(
    r: &mut RawRd,
    err_msg: &str,
    merge_fn: impl FnOnce(*const SiftScopeCubeAccC) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (p, len) = rd_blob(r)?;
        let mut c = SiftScopeCubeAccC::default();
        let ok = sift_rs_f2a_scube_undump(p, len, &raw mut c)?;
        if !ok {
            return Err(crate::err_of(SiftStatus::ErrInvariant, err_msg));
        }
        let res = merge_fn(&raw const c);
        sift_scube_free(&raw mut c);
        res
    }
}
unsafe fn fold_cube(r: &mut RawRd, dst: *mut SiftScopeCubeAccC) -> Result<(), sift_host::SiftError> {
    unsafe { rd_and_merge_cube(r, "scope build: a damaged cube in a run record", |c| sift_rs_f2a_scube_merge(dst, c)) }
}
unsafe fn fold_tables(
    shape: SiftScopeShapeC,
    r: &mut RawRd,
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        fold_cube(r, all)?;
        let nmonths = rd_u32(r)?;
        for _ in 0..nmonths {
            let mo_u = rd_u32(r)?;
            rd_and_merge_cube(r, "scope build: a damaged month cube in a run record", |c| {
                sift_rs_f2a_smonth_merge_cube(months, shape, mo_u as i32, c)
            })?;
        }
        let (p, len) = rd_blob(r)?;
        let ok = sday_undump(p, len, shape, days)?;
        if !ok {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope build: damaged days in a run record"));
        }
        Ok(())
    }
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
        let mut r = RawRd { p: p.cast::<u8>(), end: end.cast::<u8>() };
        let st = fold_tables(shape, &mut r, all, months, days);
        if st.is_ok() {
            *next_out = r.p.cast::<c_char>();
        }
        st
    }
}
unsafe fn fold_rings(v: &SiftBuildViewC, r: &mut RawRd, k: &mut KeyAccC) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nrings = (*v.nrings) as usize;
        for q in 0..nrings {
            let (mut dropped, mut excl_bits) = (0u8, 0u64);
            let n = rd_u32(r)?;
            rd_bytes(r, &mut dropped, 1)?;
            rd_bytes(r, ptr::from_mut(&mut excl_bits).cast::<u8>(), 8)?;
            let rq = k.ring.add(q);
            for i in 0..n {
                let mut e: SiftScopeNewestC = FromZeros::new_zeroed();
                rd_bytes(r, (&raw mut e).cast::<u8>(), size_of::<SiftScopeNewestC>())?;
                let is_excl = ((excl_bits >> i) & 1) != 0;
                sift_topk_offer_excl(rq, e.time, e.gidx, e.row_ord, is_excl);
            }
            (&mut *rq).dropped |= dropped != 0;
        }
        Ok(())
    }
}

unsafe fn fold_mmap(r: &mut RawRd, k: *mut KeyAccC, base: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = rd_u32(r)?;
        for _ in 0..n {
            let (mo_u, nord) = (rd_u32(r)?, rd_u32(r)?);
            for _ in 0..nord {
                let o = rd_u32(r)?;
                sift_rs_f2a_mmap_add(&mut (&mut *k).mmap, mo_u as i32, base + o)?;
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
    run_nodes_out: &mut Section<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rn_len = u64::from(rk.nnodes) * (size_of::<NodeRecC>() as u64);
        let rem = r.end.offset_from(r.p) as u64;
        if rn_len > rem {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope build: damaged nodes in run"));
        }
        *run_nodes_out = sift_pg_base::guard::opt_slice(r.p.cast::<u8>(), rn_len as usize).into();
        r.p = r.p.add(rn_len as usize);
        let k_ref = &mut *k;
        let mut st = fold_tables(sp.shape, r, &mut k_ref.l2_all, &mut k_ref.l2_months, &mut k_ref.l2_days);
        if st.is_ok() && rk.has_excl {
            st = sift_rs_f2a_sbld_ensure_excl(b, k);
            if st.is_ok() {
                let ex = &mut *(&*k).excl;
                st = fold_tables(sp.shape, r, &mut ex.all, &mut ex.months, &mut ex.days);
            }
        }
        st?;
        fold_rings(v, r, &mut *(k))?;
        let narr = (&*k).narrivals;
        fold_mmap(r, k, narr)?;
        if r.p != r.end {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope build: a run record longer than its key"));
        }
        let k_ref = &mut *k;
        k_ref.member_total += rk.member_total;
        k_ref.has_null_time |= rk.has_null_time;
        Ok(())
    }
}
pub(super) unsafe fn fold_key(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    r: &mut RawRd,
    l1_sec: Section<'_>,
    nodes: *mut SiftScopePoolC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_bld_phase_visit(1);
        let mut rk: RawKey = FromZeros::new_zeroed();
        rd_bytes(r, (&raw mut rk).cast::<u8>(), size_of::<RawKey>())?;
        let mut run_nodes = Section::EMPTY;
        fold_key_body(b, v, sp, k, r, &rk, &mut run_nodes)?;
        if rk.spill_file >= 0 {
            let k_ref = &mut *k;
            k_ref.spill_file = rk.spill_file;
            k_ref.spill_off = rk.spill_off;
            k_ref.spill_arrival = rk.spill_arrival;
            sift_rs_f2a_sbld_unspill(b, k, l1_sec, run_nodes, rk.nnodes)?;
        }
        if rk.l2_from_l1 {
            sift_rs_f2a_sbld_l2_from_nodes(b, k, l1_sec, run_nodes, rk.nnodes)?;
        }
        let k_ref = &mut *k;
        let narr = k_ref.narrivals;
        for j in 0..rk.nnodes {
            let mut node: NodeRecC = FromZeros::new_zeroed();
            sbld_node_at(run_nodes, j, &mut node)?;
            node.first_arrival += narr;
            sift_rs_f2a_scpool_append(nodes, ptr::from_ref(&node).cast(), size_of::<NodeRecC>() as u64)?;
        }
        k_ref.narrivals += rk.narrivals;
        Ok(())
    }
}
/* ---- Runs: write, cut, merge, raw iterator ---- */
