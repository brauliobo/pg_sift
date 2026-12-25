use super::*;

unsafe fn read_gen_run(
    info: &V3MetaInfo,
    i: u32,
    err: *mut SiftErrBuf,
) -> Result<ScopeGenerationRunV3C, SiftStatus> {
    let run_sz = size_of::<ScopeGenerationRunV3C>() as u64;
    // SAFETY: reads generation run `i` from `info.part_dir`.
    unsafe {
        crate::f2a_cube_ffi::read_pod(
            info.part_dir,
            runs_base_off(&info.root_v3) + u64::from(i) * run_sz,
            err,
        )
    }
}

/// FFI entrypoint for `sift_v3_part_at`.
///
/// # Safety
/// `m` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_part_at(
    m: *const c_void,
    i: u32,
    out: *mut SiftScopePartMapEntryC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries v3 info.
    let info = unsafe { query_v3_info(m) };
    // SAFETY: checks index bounds via `SIFT_HOST_TRY`.
    crate::try_status!(unsafe { sift_f2a_scope_index_check(i, info.nparts, err) });
    // SAFETY: reads generation run `i`.
    let run = match unsafe { read_gen_run(&info, i, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: `out` is valid.
    unsafe {
        *out = SiftScopePartMapEntryC {
            part_gen: run.part_gen,
            base_granule_idx: run.local_base as u32,
            ngranules: run.granule_count,
        };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_v3_part_phys_first_at`.
///
/// # Safety
/// `m` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_part_phys_first_at(
    m: *const c_void,
    i: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: queries v3 info.
    let info = unsafe { query_v3_info(m) };
    if !info.is_v3 || i >= info.nparts {
        // SAFETY: `out` is valid.
        unsafe { *out = 0 };
        return SiftStatus::Ok;
    }
    // SAFETY: reads generation run `i`.
    let run = match unsafe { read_gen_run(&info, i, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: `out` is valid.
    unsafe { *out = run.physical_first };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_v3_part_owner_at`.
///
/// # Safety
/// `m` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_part_owner_at(
    m: *const c_void,
    i: u32,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(6) };
    // SAFETY: queries v3 info.
    let info = unsafe { query_v3_info(m) };
    if i >= info.nparts || info.root_v3.npartitions == 0 {
        // SAFETY: `out` is valid.
        unsafe { *out = 0 };
        return SiftStatus::Ok;
    }
    let run_sz = size_of::<ScopeGenerationRunV3C>() as u64;
    let p_sz = size_of::<ScopePartitionV3C>() as u64;
    let target_off = runs_base_off(&info.root_v3) + u64::from(i) * run_sz;
    let mut lo = 0u64;
    let mut hi = info.root_v3.npartitions;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads partition entry `mid`.
        let sp: ScopePartitionV3C = match unsafe {
            crate::f2a_cube_ffi::read_pod(
                info.part_dir,
                info.root_v3.directory_off + mid * p_sz,
                err,
            )
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if target_off < sp.generation_runs_off {
            hi = mid;
        } else if target_off >= sp.generation_runs_off + sp.generation_runs_count * run_sz {
            lo = mid + 1;
        } else {
            // SAFETY: `out` is valid.
            unsafe { *out = sp.partition_id };
            return SiftStatus::Ok;
        }
    }
    // SAFETY: `out` is valid.
    unsafe { *out = 0 };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_v3_copy_parts`.
///
/// # Safety
/// `m` and `parts` must be valid; `owners` and `phys_first` may be null.
pub unsafe extern "C" fn sift_rs_f2a_v3_copy_parts(
    m: *const c_void,
    parts: *mut SiftScopePartMapEntryC,
    owners: *mut u64,
    phys_first: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(7) };
    // SAFETY: queries v3 info.
    let info = unsafe { query_v3_info(m) };
    if !info.is_v3 {
        if info.nparts > 0 {
            let pbytes = u64::from(info.nparts) * (size_of::<SiftScopePartMapEntryC>() as u64);
            // SAFETY: reads partmap entries.
            crate::try_status!(unsafe {
                sift_f2a_bytes_read(info.partmap, 0, pbytes, parts.cast::<c_void>(), err)
            });
            let obytes = u64::from(info.nparts) * 8;
            // SAFETY: `info.part_owner` is valid.
            if !owners.is_null() && unsafe { sift_f2a_section_len(info.part_owner) } == obytes {
                // SAFETY: reads owner ids.
                crate::try_status!(unsafe {
                    sift_f2a_bytes_read(info.part_owner, 0, obytes, owners.cast::<c_void>(), err)
                });
            }
        }
        return SiftStatus::Ok;
    }
    for i in 0..info.nparts {
        // SAFETY: reads part `i`.
        crate::try_status!(unsafe { sift_rs_f2a_v3_part_at(m, i, parts.add(i as usize), err) });
        if !owners.is_null() {
            // SAFETY: reads owner `i`.
            crate::try_status!(unsafe {
                sift_rs_f2a_v3_part_owner_at(m, i, owners.add(i as usize), err)
            });
        }
        if !phys_first.is_null() {
            // SAFETY: reads phys_first `i`.
            crate::try_status!(unsafe {
                sift_rs_f2a_v3_part_phys_first_at(m, i, phys_first.add(i as usize), err)
            });
        }
    }
    SiftStatus::Ok
}

unsafe fn v3_find_run_in_part(
    part_dir: *const c_void,
    sp: &ScopePartitionV3C,
    gidx: u64,
    run_out: &mut ScopeGenerationRunV3C,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(8) };
    let run_sz = size_of::<ScopeGenerationRunV3C>() as u64;
    let mut lo = 0u64;
    let mut hi = sp.generation_runs_count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads run `mid`.
        let run: ScopeGenerationRunV3C = unsafe {
            crate::f2a_cube_ffi::read_pod(part_dir, sp.generation_runs_off + mid * run_sz, err)?
        };
        if run.local_base + u64::from(run.granule_count) <= gidx {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo < sp.generation_runs_count {
        // SAFETY: reads run `lo`.
        *run_out = unsafe {
            crate::f2a_cube_ffi::read_pod(part_dir, sp.generation_runs_off + lo * run_sz, err)?
        };
        return Ok(gidx >= run_out.local_base
            && gidx < run_out.local_base + u64::from(run_out.granule_count));
    }
    Ok(false)
}

unsafe fn v3_part_dir_find_at_inner(
    m: *const c_void,
    partition_id: u64,
    pidx_out: *mut u64,
    out: &mut ScopePartitionV3C,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(9) };
    // SAFETY: queries v3 info.
    let info = unsafe { query_v3_info(m) };
    let p_sz = size_of::<ScopePartitionV3C>() as u64;
    let mut lo = 0u64;
    let mut hi = info.root_v3.npartitions;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        // SAFETY: reads partition entry `mid`.
        let st = unsafe {
            sift_f2a_bytes_read(
                info.part_dir,
                info.root_v3.directory_off + mid * p_sz,
                p_sz,
                ptr::from_mut(out).cast::<c_void>(),
                err,
            )
        };
        if !st.is_ok() {
            return Err(st);
        }
        match out.partition_id.cmp(&partition_id) {
            Ordering::Equal => {
                if !pidx_out.is_null() {
                    // SAFETY: `pidx_out` is non-null.
                    unsafe { *pidx_out = mid };
                }
                return Ok(true);
            }
            Ordering::Less => lo = mid + 1,
            Ordering::Greater => hi = mid,
        }
    }
    Ok(false)
}

/// FFI entrypoint for `sift_v3_part_dir_find_at`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid; `pidx_out` may be null.
pub unsafe extern "C" fn sift_rs_f2a_v3_part_dir_find_at(
    m: *const c_void,
    partition_id: u64,
    pidx_out: *mut u64,
    out: *mut ScopePartitionV3C,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` is valid.
    match unsafe { v3_part_dir_find_at_inner(m, partition_id, pidx_out, &mut *out, err) } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// FFI entrypoint for `sift_v3_resolve_local`.
///
/// # Safety
/// `m` and `ok_out` must be valid; `part_gen` and `physical_granule` may be null.
pub unsafe extern "C" fn sift_rs_f2a_v3_resolve_local(
    m: *const c_void,
    partition_id: u64,
    local_granule: u64,
    part_gen: *mut u64,
    physical_granule: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(10) };
    let mut sp = ScopePartitionV3C::default();
    // SAFETY: finds partition directory entry.
    let found = match unsafe {
        v3_part_dir_find_at_inner(m, partition_id, ptr::null_mut(), &mut sp, err)
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if !found {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    }
    // SAFETY: queries `part_dir`.
    let info = unsafe { query_v3_info(m) };
    let mut run = ScopeGenerationRunV3C::default();
    // SAFETY: finds generation run in partition.
    let hit = match unsafe { v3_find_run_in_part(info.part_dir, &sp, local_granule, &mut run, err) }
    {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: stores resolved generation run into output pointers.
    unsafe {
        store_run_hit(
            hit.then_some(&run),
            local_granule,
            part_gen,
            physical_granule,
            ok_out,
        )
    }
}

unsafe fn store_run_hit(
    run: Option<&ScopeGenerationRunV3C>,
    local_granule: u64,
    part_gen: *mut u64,
    physical_granule: *mut u32,
    ok_out: *mut bool,
) -> SiftStatus {
    let Some(run) = run.filter(|r| r.part_gen != 0) else {
        // SAFETY: `ok_out` is valid.
        unsafe { *ok_out = false };
        return SiftStatus::Ok;
    };
    if !part_gen.is_null() {
        // SAFETY: `part_gen` is non-null.
        unsafe { *part_gen = run.part_gen };
    }
    if !physical_granule.is_null() {
        // SAFETY: `physical_granule` is non-null.
        unsafe { *physical_granule = run.physical_first + (local_granule - run.local_base) as u32 };
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = true };
    SiftStatus::Ok
}

unsafe fn v3_find_gidx_part_run(
    m: *const c_void,
    gidx: u64,
    err: *mut SiftErrBuf,
) -> Result<Option<(ScopePartitionV3C, ScopeGenerationRunV3C)>, SiftStatus> {
    // SAFETY: queries v3 info.
    let info = unsafe { query_v3_info(m) };
    let p_sz = size_of::<ScopePartitionV3C>() as u64;
    for p in 0..info.root_v3.npartitions {
        // SAFETY: reads partition entry `p`.
        let sp: ScopePartitionV3C = unsafe {
            crate::f2a_cube_ffi::read_pod(
                info.part_dir,
                info.root_v3.directory_off + p * p_sz,
                err,
            )?
        };
        let mut run = ScopeGenerationRunV3C::default();
        // SAFETY: searches generation runs of partition `p`.
        if unsafe { v3_find_run_in_part(info.part_dir, &sp, gidx, &mut run, err)? } {
            return Ok(Some((sp, run)));
        }
    }
    Ok(None)
}

/// FFI entrypoint for `sift_v3_gidx_part`.
///
/// # Safety
/// `m` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_gidx_part(
    m: *const c_void,
    gidx: u64,
    part_gen: *mut u64,
    physical_granule: *mut u32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(11) };
    // SAFETY: searches v3 partitions for `gidx`.
    let hit = match unsafe { v3_find_gidx_part_run(m, gidx, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    // SAFETY: stores resolved generation run into output pointers.
    unsafe {
        store_run_hit(
            hit.as_ref().map(|(_, r)| r),
            gidx,
            part_gen,
            physical_granule,
            ok_out,
        )
    }
}

/// FFI entrypoint for `sift_v3_granule_part_id`.
///
/// # Safety
/// `m` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_granule_part_id(
    m: *const c_void,
    gidx: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(12) };
    // SAFETY: searches v3 partitions for `gidx`.
    let pid = match unsafe { v3_find_gidx_part_run(m, gidx, err) } {
        Ok(Some((sp, _))) => sp.partition_id,
        Ok(None) => 0,
        Err(st) => return st,
    };
    // SAFETY: `out` is valid.
    unsafe { *out = pid };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_v3_route_read_hdr`.
///
/// # Safety
/// `hdr` and `ok_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_route_read_hdr(
    m: *const c_void,
    hdr: *mut ScopeKeyPartRouteHdrC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `hdr` is valid.
    match unsafe { v3_route_read_hdr_inner(m, &mut *hdr, err) } {
        Ok(ok) => {
            // SAFETY: `ok_out` is valid.
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn v3_route_key_range_inner(
    m: *const c_void,
    hdr: &ScopeKeyPartRouteHdrC,
    key_ord: u32,
    lo_out: &mut u32,
    hi_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(13) };
    // SAFETY: queries v3 info.
    let info = unsafe { query_v3_info(m) };
    let e_sz = size_of::<ScopeKeyPartEntryC>() as u64;
    let read_entry = |idx: u32| -> Result<ScopeKeyPartEntryC, SiftStatus> {
        // SAFETY: reads route entry `idx`.
        unsafe {
            crate::f2a_cube_ffi::read_pod(
                info.key_part_route,
                hdr.entries_off + u64::from(idx) * e_sz,
                err,
            )
        }
    };
    let mut lo = 0u32;
    let mut span = hdr.nentries;
    while span > 0 {
        let half = span >> 1;
        let mid = lo + half;
        let e = match read_entry(mid) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if e.key_ord < key_ord {
            lo = mid + 1;
            span -= half + 1;
        } else {
            span = half;
        }
    }
    *lo_out = lo;
    while lo < hdr.nentries {
        let e = match read_entry(lo) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if e.key_ord != key_ord {
            break;
        }
        lo += 1;
    }
    *hi_out = lo;
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_v3_route_key_range`.
///
/// # Safety
/// `m`, `hdr`, `lo_out`, and `hi_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_route_key_range(
    m: *const c_void,
    hdr: *const ScopeKeyPartRouteHdrC,
    key_ord: u32,
    lo_out: *mut u32,
    hi_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: pointers are valid.
    unsafe { v3_route_key_range_inner(m, &*hdr, key_ord, &mut *lo_out, &mut *hi_out, err) }
}

unsafe fn sum_entry_cube_lens<T: Default>(
    sec: *const c_void,
    base_off: u64,
    nentries: u32,
    cube_len_of: fn(&T) -> u32,
    err: *mut SiftErrBuf,
) -> Result<u64, SiftStatus> {
    let e_sz = size_of::<T>() as u64;
    let mut live = 0u64;
    for i in 0..nentries {
        // SAFETY: reads entry `i`.
        let e: T =
            unsafe { crate::f2a_cube_ffi::read_pod(sec, base_off + u64::from(i) * e_sz, err)? };
        live += u64::from(cube_len_of(&e));
    }
    Ok(live)
}

/// FFI entrypoint for `sift_v3_unreachable_bytes`.
///
/// # Safety
/// `m` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_v3_unreachable_bytes(
    m: *const c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { crate::f2a_cube_ffi::abi::sift_f2a_phase_visit_v3(14) };
    // SAFETY: queries v3 info.
    let info = unsafe { query_v3_info(m) };
    if info.is_v3 {
        // SAFETY: `info.part_cubes` is valid.
        let cubes_len = unsafe { sift_f2a_section_len(info.part_cubes) };
        let mut hdr = ScopeKeyPartRouteHdrC::default();
        // SAFETY: reads route header.
        let ok = match unsafe { v3_route_read_hdr_inner(m, &mut hdr, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !ok {
            // SAFETY: `out` is valid.
            unsafe { *out = cubes_len };
            return SiftStatus::Ok;
        }
        // SAFETY: sums live cube lengths in `key_part_route`.
        let res = unsafe {
            sum_entry_cube_lens::<ScopeKeyPartEntryC>(
                info.key_part_route,
                hdr.entries_off,
                hdr.nentries,
                |e| e.cube_len,
                err,
            )
        };
        return match res {
            Ok(live) => {
                // SAFETY: `out` is valid.
                unsafe { *out = cubes_len.saturating_sub(live) };
                SiftStatus::Ok
            }
            Err(st) => st,
        };
    }
    let mut hdr = SiftScopePartContribHdrC::default();
    // SAFETY: reads part_contrib header.
    let ok = match unsafe { pcontrib_read_hdr_inner(info.part_contrib, &mut hdr, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    if !ok || hdr.magic != SIFT_PART_CONTRIB_MAGIC {
        // SAFETY: `out` is valid.
        unsafe { *out = 0 };
        return SiftStatus::Ok;
    }
    // SAFETY: sums live cube lengths in `part_contrib`.
    match unsafe {
        sum_entry_cube_lens::<SiftScopePartContribEntryC>(
            info.part_contrib,
            hdr.dir_off,
            hdr.nentries,
            |e| e.cube_len,
            err,
        )
    } {
        Ok(live) => {
            // SAFETY: `out` is valid.
            unsafe { *out = hdr.dir_off.saturating_sub(live) };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
