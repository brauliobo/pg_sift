use super::*;
use crate::cube::abi::Section;
use crate::cube::object::part_at;
unsafe fn read_gen_run(
    m: &crate::cube::abi::SiftScopeMetaC,
    i: u32,
) -> Result<ScopeGenerationRunV3C, sift_host::SiftError> {
    let run_sz = size_of::<ScopeGenerationRunV3C>() as u64;
    m.part_dir.get().read(runs_base_off(&m.root_v3) + u64::from(i) * run_sz)
}
pub unsafe fn sift_rs_f2a_v3_part_phys_first_at(
    m: &crate::cube::abi::SiftScopeMetaC,
    i: u32,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !m.is_native_v3() || i >= m.hdr.nparts {
            *out = 0;
            return Ok(());
        }
        let run = read_gen_run(m, i)?;
        *out = run.physical_first;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_v3_part_owner_at(
    m: &crate::cube::abi::SiftScopeMetaC,
    i: u32,
    out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(6);
        if i >= m.hdr.nparts || m.root_v3.npartitions == 0 {
            *out = 0;
            return Ok(());
        }
        let run_sz = size_of::<ScopeGenerationRunV3C>() as u64;
        let p_sz = size_of::<ScopePartitionV3C>() as u64;
        let target_off = runs_base_off(&m.root_v3) + u64::from(i) * run_sz;
        *out = 0;
        let _ = sift_host::sort::try_binary_search_u64(0, m.root_v3.npartitions, |mid| {
            let sp: ScopePartitionV3C = m.part_dir.get().read(m.root_v3.directory_off + mid * p_sz)?;
            if target_off < sp.generation_runs_off {
                Ok(Ordering::Greater)
            } else if target_off >= sp.generation_runs_off + sp.generation_runs_count * run_sz {
                Ok(Ordering::Less)
            } else {
                *out = sp.partition_id;
                Ok(Ordering::Equal)
            }
        })?;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_v3_copy_parts(
    m: &crate::cube::abi::SiftScopeMetaC,
    parts: *mut SiftScopePartMapEntryC,
    owners: *mut u64,
    phys_first: *mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::f2::cube::abi::sift_f2a_phase_visit_v3(7);
    if !m.is_native_v3() {
        if m.hdr.nparts > 0 {
            unsafe { m.partmap.get().read_slice(0, sift_pg_base::guard::opt_slice_mut(parts, m.hdr.nparts as usize)) }?;
            let obytes = u64::from(m.hdr.nparts) * 8;
            if !owners.is_null() && m.part_owner.len() == obytes {
                unsafe {
                    m.part_owner.get().read_slice(0, sift_pg_base::guard::opt_slice_mut(owners, m.hdr.nparts as usize))
                }?;
            }
        }
        return Ok(());
    }
    for i in 0..m.hdr.nparts {
        unsafe { *parts.add(i as usize) = part_at(m, i)? };
        if !owners.is_null() {
            unsafe { sift_rs_f2a_v3_part_owner_at(m, i, owners.add(i as usize)) }?;
        }
        if !phys_first.is_null() {
            unsafe { sift_rs_f2a_v3_part_phys_first_at(m, i, &mut *phys_first.add(i as usize)) }?;
        }
    }
    Ok(())
}
unsafe fn v3_find_run_in_part(
    part_dir: Section<'_>,
    sp: &ScopePartitionV3C,
    gidx: u64,
    run_out: &mut ScopeGenerationRunV3C,
) -> Result<bool, sift_host::SiftError> {
    crate::f2::cube::abi::sift_f2a_phase_visit_v3(8);
    let run_sz = size_of::<ScopeGenerationRunV3C>() as u64;
    let lo = sift_host::sort::try_partition_point_u64(0, sp.generation_runs_count, |mid| {
        let run: ScopeGenerationRunV3C = part_dir.read(sp.generation_runs_off + mid * run_sz)?;
        Ok(run.local_base + u64::from(run.granule_count) <= gidx)
    })?;
    if lo < sp.generation_runs_count {
        *run_out = part_dir.read(sp.generation_runs_off + lo * run_sz)?;
        return Ok(gidx >= run_out.local_base && gidx < run_out.local_base + u64::from(run_out.granule_count));
    }
    Ok(false)
}
unsafe fn v3_part_dir_find_at_inner(
    m: &crate::cube::abi::SiftScopeMetaC,
    partition_id: u64,
) -> Result<Option<(u64, ScopePartitionV3C)>, sift_host::SiftError> {
    crate::f2::cube::abi::sift_f2a_phase_visit_v3(9);
    let p_sz = size_of::<ScopePartitionV3C>() as u64;
    let mut out = ScopePartitionV3C::default();
    match sift_host::sort::try_binary_search_u64(0, m.root_v3.npartitions, |mid| {
        out = m.part_dir.get().read(m.root_v3.directory_off + mid * p_sz)?;
        Ok(out.partition_id.cmp(&partition_id))
    })? {
        Ok(mid) => Ok(Some((mid, out))),
        Err(_) => Ok(None),
    }
}
pub unsafe fn sift_rs_f2a_v3_part_dir_find_at(
    m: &crate::cube::abi::SiftScopeMetaC,
    partition_id: u64,
    pidx_out: *mut u64,
    out: *mut ScopePartitionV3C,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let found = v3_part_dir_find_at_inner(m, partition_id)?;
        *ok_out = found.is_some();
        if let Some((index, part)) = found {
            sift_pg_base::guard::write_opt(pidx_out, index);
            *out = part;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_v3_resolve_local(
    m: &crate::cube::abi::SiftScopeMetaC,
    partition_id: u64,
    local_granule: u64,
    part_gen: *mut u64,
    physical_granule: *mut u32,
    ok_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(10);
        let Some((_, sp)) = v3_part_dir_find_at_inner(m, partition_id)? else {
            *ok_out = false;
            return Ok(());
        };
        let mut run = ScopeGenerationRunV3C::default();
        let hit = v3_find_run_in_part(m.part_dir.get(), &sp, local_granule, &mut run)?;
        store_run_hit(hit.then_some(&run), local_granule, part_gen, physical_granule, &mut *(ok_out));
        Ok(())
    }
}
unsafe fn store_run_hit(
    run: Option<&ScopeGenerationRunV3C>,
    local_granule: u64,
    part_gen: *mut u64,
    physical_granule: *mut u32,
    ok_out: &mut bool,
) {
    unsafe {
        let Some(run) = run.filter(|r| r.part_gen != 0) else {
            *ok_out = false;
            return;
        };
        if !part_gen.is_null() {
            *part_gen = run.part_gen;
        }
        if !physical_granule.is_null() {
            *physical_granule = run.physical_first + (local_granule - run.local_base) as u32;
        }
        *ok_out = true;
    }
}
unsafe fn v3_find_gidx_part_run(
    m: &crate::cube::abi::SiftScopeMetaC,
    gidx: u64,
) -> Result<Option<(ScopePartitionV3C, ScopeGenerationRunV3C)>, sift_host::SiftError> {
    unsafe {
        let p_sz = size_of::<ScopePartitionV3C>() as u64;
        for p in 0..m.root_v3.npartitions {
            let sp: ScopePartitionV3C = m.part_dir.get().read(m.root_v3.directory_off + p * p_sz)?;
            let mut run = ScopeGenerationRunV3C::default();
            if v3_find_run_in_part(m.part_dir.get(), &sp, gidx, &mut run)? {
                return Ok(Some((sp, run)));
            }
        }
        Ok(None)
    }
}
pub unsafe fn sift_rs_f2a_v3_gidx_part(
    m: &crate::cube::abi::SiftScopeMetaC,
    gidx: u64,
    part_gen: *mut u64,
    physical_granule: *mut u32,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(11);
        let hit = v3_find_gidx_part_run(m, gidx)?;
        store_run_hit(hit.as_ref().map(|(_, r)| r), gidx, part_gen, physical_granule, &mut *ok_out);
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_v3_granule_part_id(
    m: &crate::cube::abi::SiftScopeMetaC,
    gidx: u64,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(12);
        *out = v3_find_gidx_part_run(m, gidx)?.map_or(0, |(sp, _)| sp.partition_id);
        Ok(())
    }
}
fn sum_entry_cube_lens<T: crate::cube::abi::Record>(
    sec: Section<'_>,
    base_off: u64,
    nentries: u32,
    cube_len_of: fn(&T) -> u32,
) -> Result<u64, sift_host::SiftError> {
    let mut live = 0u64;
    for i in 0..nentries {
        let e: T = sec.read_nth(base_off, i)?;
        live += u64::from(cube_len_of(&e));
    }
    Ok(live)
}
pub unsafe fn sift_rs_f2a_v3_unreachable_bytes(
    m: &crate::cube::abi::SiftScopeMetaC,
    out: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::f2::cube::abi::sift_f2a_phase_visit_v3(14);
        if m.is_native_v3() {
            let cubes_len = m.part_cubes.len();
            let Some(hdr) = v3_route_hdr(m)? else {
                *out = cubes_len;
                return Ok(());
            };
            let live = sum_entry_cube_lens::<ScopeKeyPartEntryC>(
                m.key_part_route.get(),
                hdr.entries_off,
                hdr.nentries,
                |e| e.cube_len,
            )?;
            *out = cubes_len.saturating_sub(live);
            return Ok(());
        }
        let Some(hdr) = pcontrib_hdr(m.part_contrib.get())? else {
            *out = 0;
            return Ok(());
        };
        let live =
            sum_entry_cube_lens::<SiftScopePartContribEntryC>(m.part_contrib.get(), hdr.dir_off, hdr.nentries, |e| {
                e.cube_len
            })?;
        *out = hdr.dir_off.saturating_sub(live);
        Ok(())
    }
}
