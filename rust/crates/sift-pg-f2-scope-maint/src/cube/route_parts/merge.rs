use super::*;
use crate::cube::abi::Section;
use crate::f2::cube::pool::sift_scpool_close;
use sift_pg_f2_storage::host::record_bytes;
unsafe fn route_merge_parts(
    out: &mut dyn ScopeOut,
    secs: &[Section<'_>],
    raw: bool,
    retired_gens: &[u64],
    max_part_gen: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut ret_sorted = retired_gens.to_vec();
        ret_sorted.sort_unstable();
        let mut curs = Vec::with_capacity(secs.len());
        for (i, &sec) in secs.iter().enumerate() {
            let ret = if i == 0 { ret_sorted.as_slice() } else { &[] };
            curs.push(RoutePartCur::open(sec, raw, ret, max_part_gen)?);
        }
        let mut merge = RouteMerge::new(curs)?;
        let mut stats = RouteStats::default();
        while let Some(rec) = merge.read()? {
            sift_pg_base::pg::error::check_interrupts()?;
            stats.add(rec);
        }
        let (nent, words, nentries) = (stats.entities, stats.words, stats.entries);
        if nentries == 0 {
            return write_empty_route_parts(out, max_part_gen);
        }
        if nentries > u64::from(u32::MAX) {
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                "scope entity route part provenance exceeds limit",
                "Use fewer entities or compact parts more frequently.",
            ));
        }
        if nent > u64::from(u32::MAX)
            || stats.key_count() >= SIFT_ENT_ROUTE_MULTI as usize
            || words >= u64::from(SIFT_ENT_ROUTE_MULTI)
        {
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                "scope entity route exceeds limit",
                "Use fewer entities or keys, or disable primary-key clustering.",
            ));
        }
        let (keys, pgens) = stats.dictionaries();
        let hd = SiftEntRouteHeaderC {
            magic: SIFT_ENT_ROUTE_MAGIC,
            version: SIFT_ENT_ROUTE_VER,
            flags: SIFT_ENT_ROUTE_HAS_PARTS,
            nentities: nent as u32,
            noverflow: words as u32,
            nhome_keys: keys.len() as u32,
            nfences: (nent as u32).div_ceil(SIFT_ENT_ROUTE_FENCE),
            max_part_gen,
        };
        let ph = SiftEntRoutePartsHdrC {
            magic: SIFT_ENT_ROUTE_PARTS_MAGIC,
            nparts: pgens.len() as u32,
            nentries: nentries as u32,
            pad: 0,
        };
        out.put(&hd)?;
        out.put_all(&keys)?;
        let tfl = sift_f2a_temp_file_limit();
        let plim = if tfl == 0 { ((PG_MAX_ALLOC_SIZE / 2) - 1) as u64 } else { u64::from(SIFT_SCOPE_SPILL_BLK) };
        let mcxt = sift_host_current_mcxt();
        let mut ids_p = [0u64; 184];
        let mut refs_p = [0u64; 184];
        let mut over_p = [0u64; 184];
        let mut tr_p = [0u64; 184];
        let mut pools_inited = 0u8;
        let close_pools = |inited: u8,
                           ids_p: &mut [u64; 184],
                           refs_p: &mut [u64; 184],
                           over_p: &mut [u64; 184],
                           tr_p: &mut [u64; 184]| {
            for p in [ids_p, refs_p, over_p, tr_p].into_iter().take(inited as usize) {
                sift_scpool_close(p.as_mut_ptr().cast());
            }
        };
        for idx in 0..4u8 {
            let p_ptr = match idx {
                0 => ids_p.as_mut_ptr().cast(),
                1 => refs_p.as_mut_ptr().cast(),
                2 => over_p.as_mut_ptr().cast(),
                _ => tr_p.as_mut_ptr().cast(),
            };
            if let Err(e) = sift_f2a_scpool_init(p_ptr, sift_pg_base::pg::context(mcxt), plim) {
                close_pools(pools_inited, &mut ids_p, &mut refs_p, &mut over_p, &mut tr_p);
                return Err(e);
            }
            pools_inited = idx + 1;
        }
        if let Err(e) = merge.rewind() {
            close_pools(pools_inited, &mut ids_p, &mut refs_p, &mut over_p, &mut tr_p);
            return Err(e);
        }
        let mut ehomes = vec![0u32; keys.len().max(1)];
        let mut en = 0u32;
        let mut overflow = 0u32;
        let mut e_idx = 0u32;
        let mut have_ent = false;
        let mut cur_ent = 0i64;
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        loop {
            let rec = match merge.read() {
                Ok(Some(rec)) => rec,
                Ok(None) => break,
                Err(e) => {
                    status = Err(e);
                    break;
                }
            };
            if let Err(e) = sift_pg_base::pg::error::check_interrupts() {
                status = Err(e);
                break;
            }
            let Ok(hidx) = keys.binary_search(&rec.home) else {
                status = Err(crate::err_of(SiftStatus::ErrInvariant, "scope route: home key missing from table"));
                break;
            };
            let Ok(pidx) = pgens.binary_search(&rec.part_gen) else {
                status = Err(crate::err_of(SiftStatus::ErrInvariant, "scope route: part_gen missing from table"));
                break;
            };
            let hidx = hidx as u32;
            let pidx = pidx as u32;
            if !have_ent || rec.entity_id != cur_ent {
                if have_ent {
                    if let Err(e) = flush_entity_homes(
                        &mut *refs_p.as_mut_ptr().cast::<crate::cube::abi::SiftScopePoolC>(),
                        &mut *over_p.as_mut_ptr().cast::<crate::cube::abi::SiftScopePoolC>(),
                        &ehomes[..en as usize],
                        &mut overflow,
                    ) {
                        status = Err(e);
                        break;
                    }
                    e_idx += 1;
                }
                have_ent = true;
                cur_ent = rec.entity_id;
                if e_idx.is_multiple_of(SIFT_ENT_ROUTE_FENCE) {
                    if let Err(e) = out.put(&cur_ent) {
                        status = Err(e);
                        break;
                    }
                }
                if let Err(e) =
                    (*ids_p.as_mut_ptr().cast::<crate::cube::abi::SiftScopePoolC>()).append(&cur_ent.to_ne_bytes())
                {
                    status = Err(e);
                    break;
                }
                ehomes[0] = hidx;
                en = 1;
            } else if ehomes[(en - 1) as usize] != hidx {
                if (en as usize) >= keys.len() {
                    status = Err(crate::err_of(
                        SiftStatus::ErrInvariant,
                        "scope route: entity home count exceeds distinct keys",
                    ));
                    break;
                }
                ehomes[en as usize] = hidx;
                en += 1;
            }
            let tr = SiftEntRoutePartTripleC { entity_idx: e_idx, home_idx: hidx, part_idx: pidx };
            if let Err(e) = (*tr_p.as_mut_ptr().cast::<crate::cube::abi::SiftScopePoolC>())
                .append(record_bytes(core::slice::from_ref(&tr)))
            {
                status = Err(e);
                break;
            }
        }
        if status.is_ok() && have_ent {
            status = flush_entity_homes(
                &mut *refs_p.as_mut_ptr().cast::<crate::cube::abi::SiftScopePoolC>(),
                &mut *over_p.as_mut_ptr().cast::<crate::cube::abi::SiftScopePoolC>(),
                &ehomes[..en as usize],
                &mut overflow,
            );
        }
        if status.is_err() {
            close_pools(pools_inited, &mut ids_p, &mut refs_p, &mut over_p, &mut tr_p);
            return status;
        }
        if let Err(e) = stream_and_close_one_pool(out, &mut *ids_p.as_mut_ptr().cast(), false) {
            for p in [refs_p.as_mut_ptr(), over_p.as_mut_ptr(), tr_p.as_mut_ptr()] {
                sift_scpool_close(p.cast());
            }
            return Err(e);
        }
        if let Err(e) = stream_and_close_one_pool(out, &mut *refs_p.as_mut_ptr().cast(), true) {
            for p in [over_p.as_mut_ptr(), tr_p.as_mut_ptr()] {
                sift_scpool_close(p.cast());
            }
            return Err(e);
        }
        status = stream_and_close_one_pool(out, &mut *over_p.as_mut_ptr().cast(), true);
        if status.is_ok() {
            status = out.put(&ph);
        }
        if status.is_ok() {
            status = out.put_all(&pgens);
        }
        if status.is_err() {
            sift_scpool_close(tr_p.as_mut_ptr().cast());
            return status;
        }
        stream_and_close_one_pool(out, &mut *tr_p.as_mut_ptr().cast(), true)
    }
}
fn flush_entity_homes(
    refs_p: &mut dyn ScopeOut,
    over_p: &mut dyn ScopeOut,
    ehomes: &[u32],
    overflow: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let en = ehomes.len() as u32;
    let r = if en == 1 { ehomes[0] } else { *overflow | SIFT_ENT_ROUTE_MULTI };
    refs_p.put(&r)?;
    if en > 1 {
        over_p.put(&en)?;
        over_p.put_all(ehomes)?;
        *overflow += 1 + en;
    }
    Ok(())
}
unsafe fn stream_and_close_one_pool(
    out: &mut dyn ScopeOut,
    pool: &mut crate::cube::abi::SiftScopePoolC,
    pad: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sec = sift_f2a_scpool_section(pool);
        let mut st = sift_f2a_scope_stream_range(out, sec, 0, sec.len());
        sift_scpool_close(pool);
        if st.is_ok() && pad {
            st = out.pad();
        }
        st
    }
}
pub unsafe fn sift_rs_f2a_ent_route_delta_merge(
    out: &mut dyn ScopeOut,
    old_sec: Section<'_>,
    new_sec: Section<'_>,
    retired_gens: *const u64,
    nretired: u32,
    max_part_gen: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        route_merge_parts(
            &mut *out,
            &[old_sec, new_sec],
            false,
            sift_pg_base::guard::opt_slice(retired_gens, nretired as usize),
            max_part_gen,
        )
    }
}
pub unsafe fn sift_rs_f2a_ent_route_union(
    out: &mut dyn ScopeOut,
    secs: &[Section<'_>],
    max_part_gen: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { route_merge_parts(&mut *out, secs, false, &[], max_part_gen) }
}
pub unsafe fn sift_rs_f2a_ent_route_write_parts(
    out: &mut dyn ScopeOut,
    parts: Section<'_>,
    max_part_gen: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let plen = parts.len();
        if plen / (size_of::<SiftEntRoutePartRecC>() as u64) > u64::from(u32::MAX) {
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                "scope entity route entry count exceeds limit",
                "Split the scope or reduce the number of parts per summary.",
            ));
        }
        route_merge_parts(&mut *out, &[parts], true, &[], max_part_gen)
    }
}
