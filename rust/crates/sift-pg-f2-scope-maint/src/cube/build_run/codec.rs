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
unsafe fn put_cube(out: &mut PgBytes<'_>, c: &SiftScopeCubeAccC) -> Result<(), SiftError> {
    put_sized(out, |out| unsafe { sift_rs_f2a_scube_dump(out, c) })
}
unsafe fn sday_dump(out: &mut PgBytes<'_>, days: Option<&SiftScopeDayTableC>) -> Result<(), SiftError> {
    unsafe {
        let Some(days) = days else {
            return Ok(());
        };
        let dr = &*days;
        if dr.n == 0 {
            return Ok(());
        }
        let nmeas = usize::from(dr.shape.nmeas);
        out.append(raw_bytes(core::slice::from_ref(&dr.shape)))?;
        put_u32(out, dr.n)?;
        let entries = dr.entries();
        let dense = entries.iter().enumerate().all(|(i, e)| e.slot as usize == i);
        if dense {
            out.append(raw_bytes(entries))?;
            if nmeas > 0 {
                out.append(raw_bytes(dr.meas_all()))?;
            }
        } else {
            for (i, e) in entries.iter().enumerate() {
                let mut ce = *e;
                ce.slot = i as u32;
                out.append(raw_bytes(core::slice::from_ref(&ce)))?;
            }
            if nmeas > 0 {
                for e in entries {
                    out.append(raw_bytes(dr.leaf_slice(e.slot)))?;
                }
            }
        }
        Ok(())
    }
}
unsafe fn sday_undump(
    bytes: &[u8],
    shape: SiftScopeShapeC,
    dst: &mut SiftScopeDayTableC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if bytes.is_empty() {
            return Ok(true);
        }
        let hdr_sz = size_of::<SiftScopeShapeC>() + size_of::<u32>();
        let total = bytes.len();
        if total < hdr_sz {
            return Ok(false);
        }
        let base = bytes.as_ptr();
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
        let leaves = if nleaves > 0 {
            let mut v = vec![SiftScopeLeafAggC::default(); nleaves];
            sift_pg_base::guard::copy_opt(base.add(hdr_sz + e_bytes), v.as_mut_ptr().cast::<u8>(), m_bytes);
            v
        } else {
            Vec::new()
        };
        crate::f2::cube::dayblock::sday_merge_slices(&mut *dst, shape, dshape, &entries, &leaves)?;
        Ok(true)
    }
}
pub unsafe fn sift_rs_f2a_key_tables_put(
    out: &mut PgBytes<'_>,
    all: &SiftScopeCubeAccC,
    months: &SiftScopeMonthTableC,
    days: Option<&SiftScopeDayTableC>,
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
    nrings: u32,
    pool: &mut dyn ScopeOut,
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
        has_null_time: u8::from(k.has_null_time),
        l2_from_l1: u8::from(k.l2_from_l1),
        has_excl: u8::from(!k.excl.is_null()),
        pad0: 0,
    };
    unsafe {
        buf.clear();
        sift_rs_f2a_key_tables_put(buf, &k.l2_all, &k.l2_months, Some(&k.l2_days))?;
        if !k.excl.is_null() {
            let er = &*k.excl;
            sift_rs_f2a_key_tables_put(buf, &er.all, &er.months, Some(&er.days))?;
        }
        put_rings(buf, opt_slice(k.ring, (nrings) as usize))?;
        put_mmap(buf, &k.mmap)?;
        let len = size_of::<RawKey>() + size_of_val(nodes) + size_of_val(extra) + buf.len();
        let head = RawHead { ord: k.ord, len: len as u32 };
        pool.put(&head)?;
        pool.put(&rk)?;
        pool.put_all(nodes)?;
        pool.put_all(extra)?;
        pool.append(buf.as_slice())
    }
}
fn rd_bytes<'a>(r: &mut RawRd<'a>, n: usize) -> Result<&'a [u8], SiftError> {
    r.take(n).ok_or_else(|| crate::err_of(SiftStatus::ErrInvariant, "scope build: a damaged run record"))
}
pub(super) fn rd_value<T: crate::cube::abi::Record>(r: &mut RawRd<'_>) -> Result<T, SiftError> {
    Section::from(rd_bytes(r, size_of::<T>())?).read(0)
}
fn rd_blob<'a>(r: &mut RawRd<'a>) -> Result<&'a [u8], SiftError> {
    let len = rd_value::<u32>(r)?;
    rd_bytes(r, len as usize)
}
unsafe fn rd_and_merge_cube(
    r: &mut RawRd<'_>,
    err_msg: &str,
    merge_fn: impl FnOnce(&SiftScopeCubeAccC) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let bytes = rd_blob(r)?;
        let mut c = crate::cube::cube::CubeGuard::default();
        let ok = sift_rs_f2a_scube_undump(bytes, &mut c.0)?;
        if !ok {
            return Err(crate::err_of(SiftStatus::ErrInvariant, err_msg));
        }
        merge_fn(&c.0)
    }
}
unsafe fn fold_cube(r: &mut RawRd<'_>, dst: &mut SiftScopeCubeAccC) -> Result<(), sift_host::SiftError> {
    unsafe { rd_and_merge_cube(r, "scope build: a damaged cube in a run record", |c| sift_rs_f2a_scube_merge(dst, c)) }
}
pub(crate) unsafe fn sift_rs_f2a_key_tables_fold(
    shape: SiftScopeShapeC,
    r: &mut RawRd<'_>,
    all: &mut SiftScopeCubeAccC,
    months: &mut SiftScopeMonthTableC,
    days: &mut SiftScopeDayTableC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        fold_cube(r, all)?;
        let nmonths = rd_value::<u32>(r)?;
        for _ in 0..nmonths {
            let mo_u = rd_value::<u32>(r)?;
            rd_and_merge_cube(r, "scope build: a damaged month cube in a run record", |c| {
                sift_rs_f2a_smonth_merge_cube(months, shape, mo_u as i32, c)
            })?;
        }
        let bytes = rd_blob(r)?;
        let ok = sday_undump(bytes, shape, days)?;
        if !ok {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope build: damaged days in a run record"));
        }
        Ok(())
    }
}
unsafe fn fold_rings(
    v: &mut crate::cube::abi::RustScopeBuild,
    r: &mut RawRd<'_>,
    k: &mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nrings = v.nrings as usize;
        for rq in sift_pg_base::guard::opt_slice_mut(k.ring, nrings) {
            let n = rd_value::<u32>(r)?;
            let dropped = rd_value::<u8>(r)?;
            let excl_bits = rd_value::<u64>(r)?;
            for i in 0..n {
                let e = rd_value::<SiftScopeNewestC>(r)?;
                let is_excl = ((excl_bits >> i) & 1) != 0;
                sift_topk_offer_excl(rq, e.time, e.gidx, e.row_ord, is_excl);
            }
            rq.dropped |= dropped != 0;
        }
        Ok(())
    }
}

unsafe fn fold_mmap(r: &mut RawRd<'_>, k: &mut KeyAccC, base: u32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = rd_value::<u32>(r)?;
        for _ in 0..n {
            let (mo_u, nord) = (rd_value::<u32>(r)?, rd_value::<u32>(r)?);
            for _ in 0..nord {
                let o = rd_value::<u32>(r)?;
                sift_rs_f2a_mmap_add(&mut k.mmap, mo_u as i32, base + o)?;
            }
        }
        Ok(())
    }
}
pub(super) unsafe fn fold_key_body<'a>(
    b: &mut crate::cube::abi::RustScopeBuild,
    sp: &SiftBuildSpecSnapC,
    k: &mut KeyAccC,
    r: &mut RawRd<'a>,
    rk: &RawKey,
    run_nodes_out: &mut Section<'a>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let rn_len = u64::from(rk.nnodes) * (size_of::<NodeRecC>() as u64);
        *run_nodes_out = rd_bytes(r, rn_len as usize)?.into();
        let mut st = sift_rs_f2a_key_tables_fold(sp.shape, r, &mut k.l2_all, &mut k.l2_months, &mut k.l2_days);
        if st.is_ok() && rk.has_excl != 0 {
            st = sift_rs_f2a_sbld_ensure_excl(&*b, k);
            if st.is_ok() {
                let ex = &mut *k.excl;
                st = sift_rs_f2a_key_tables_fold(sp.shape, r, &mut ex.all, &mut ex.months, &mut ex.days);
            }
        }
        st?;
        fold_rings(b, r, k)?;
        let narr = k.narrivals;
        fold_mmap(r, k, narr)?;
        if r.avail() != 0 {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope build: a run record longer than its key"));
        }
        k.member_total += rk.member_total;
        k.has_null_time |= rk.has_null_time != 0;
        Ok(())
    }
}
pub(super) unsafe fn fold_key(
    b: &mut crate::cube::abi::RustScopeBuild,
    sp: &SiftBuildSpecSnapC,
    k: &mut KeyAccC,
    r: &mut RawRd<'_>,
    l1_sec: Section<'_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_bld_phase_visit(1);
        let rk = rd_value::<RawKey>(r)?;
        let mut run_nodes = Section::EMPTY;
        fold_key_body(b, sp, k, r, &rk, &mut run_nodes)?;
        if rk.spill_file >= 0 {
            k.spill_file = rk.spill_file;
            k.spill_off = rk.spill_off;
            k.spill_arrival = rk.spill_arrival;
            sift_rs_f2a_sbld_unspill(b, k, l1_sec, run_nodes, rk.nnodes)?;
        }
        if rk.l2_from_l1 != 0 {
            sift_rs_f2a_sbld_l2_from_nodes(b, k, l1_sec, run_nodes, rk.nnodes)?;
        }
        let narr = k.narrivals;
        for j in 0..rk.nnodes {
            let mut node: NodeRecC = FromZeros::new_zeroed();
            sbld_node_at(run_nodes, j, &mut node)?;
            node.first_arrival += narr;
            b.end_work.as_mut().nodes.append(record_bytes(core::slice::from_ref(&node)))?;
        }
        k.narrivals += rk.narrivals;
        Ok(())
    }
}
/* ---- Runs: write, cut, merge, raw iterator ---- */
