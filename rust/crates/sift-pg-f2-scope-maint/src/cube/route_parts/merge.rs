use super::*;
unsafe fn route_merge_parts(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    raw: bool,
    retired_gens: *const u64,
    nretired: u32,
    max_part_gen: u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        if nsecs == 0 {
            return crate::status_of(err, write_empty_route_parts(out, max_part_gen));
        }
        let mut ret_sorted: Vec<u64> = if nretired == 0 || retired_gens.is_null() {
            Vec::new()
        } else {
            let mut v = slice::from_raw_parts(retired_gens, nretired as usize).to_vec();
            v.sort_unstable();
            v
        };
        let mut curs: Vec<RoutePartCur> = (0..nsecs).map(|_| RoutePartCur::empty()).collect();
        let mut heap: Vec<usize> = Vec::with_capacity(nsecs as usize);
        for i in 0..(nsecs as usize) {
            let sec = secs.add(i);
            let st = if raw {
                curs[i].raw = sec;
                curs[i].rewind(err)
            } else {
                let ret = if i == 0 { ret_sorted.as_slice() } else { &[] };
                curs[i].init_section(sec, ret, max_part_gen, err)
            };
            crate::try_status!(st);
            if curs[i].valid {
                heap.push(i);
                let idx = heap.len() - 1;
                rheap_sift_up(&mut heap, idx, &curs);
            }
        }
        ret_sorted.clear();
        let mut key_set = U64Set::new();
        let mut pgen_set = U64Set::new();
        let mut nent = 0u64;
        let mut words = 0u64;
        let mut nentries = 0u64;
        let mut have_ent = false;
        let mut cur_ent = 0i64;
        let mut last_home = 0i64;
        let mut cur_dhomes = 0u64;
        let mut rec = SiftEntRoutePartRecC::default();
        loop {
            let more =
                sift_pg_base::try_status!(value, kway_next(&mut curs, &mut heap, &mut rec, err));
            if !more {
                break;
            }
            crate::try_status!(sift_host_check_interrupts(err));
            nentries += 1;
            pgen_set.add(rec.part_gen);
            if !have_ent || rec.entity_id != cur_ent {
                if have_ent {
                    nent += 1;
                    if cur_dhomes > 1 {
                        words += 1 + cur_dhomes;
                    }
                }
                have_ent = true;
                cur_ent = rec.entity_id;
                last_home = rec.home;
                cur_dhomes = 1;
                key_set.add(rec.home as u64);
            } else if rec.home != last_home {
                last_home = rec.home;
                cur_dhomes += 1;
                key_set.add(rec.home as u64);
            }
        }
        if have_ent {
            nent += 1;
            if cur_dhomes > 1 {
                words += 1 + cur_dhomes;
            }
        }
        if nentries == 0 {
            return crate::status_of(err, write_empty_route_parts(out, max_part_gen));
        }
        if nentries > u64::from(u32::MAX) {
            return set_err_hint(
                err,
                SiftStatus::ErrLimit,
                "scope entity route part provenance exceeds limit",
                "Use fewer entities or compact parts more frequently.",
            );
        }
        if nent > u64::from(u32::MAX)
            || key_set.vals.len() >= SIFT_ENT_ROUTE_MULTI as usize
            || words >= u64::from(SIFT_ENT_ROUTE_MULTI)
        {
            return set_err_hint(
                err,
                SiftStatus::ErrLimit,
                "scope entity route exceeds limit",
                "Use fewer entities or keys, or disable primary-key clustering.",
            );
        }
        let mut keys: Vec<i64> = key_set.vals.into_iter().map(|v| v as i64).collect();
        keys.sort_unstable();
        let mut pgens = pgen_set.vals;
        pgens.sort_unstable();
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
        crate::try_status!(crate::status_of(
            err,
            crate::f2::cube::write_pod_st(out, &hd)
        ));
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_scope_write(out, keys.as_ptr().cast(), (keys.len() * 8) as u64)
        ));
        let tfl = sift_f2a_temp_file_limit();
        let plim = if tfl == 0 {
            ((PG_MAX_ALLOC_SIZE / 2) - 1) as u64
        } else {
            u64::from(SIFT_SCOPE_SPILL_BLK)
        };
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
            let mut eb = SiftErrBuf::default();
            for p in [ids_p, refs_p, over_p, tr_p]
                .into_iter()
                .take(inited as usize)
            {
                let _ =
                    crate::status_of(&mut eb, sift_f2a_scpool_close(p.as_mut_ptr().cast(), true));
            }
        };
        for idx in 0..4u8 {
            let p_ptr = match idx {
                0 => ids_p.as_mut_ptr().cast(),
                1 => refs_p.as_mut_ptr().cast(),
                2 => over_p.as_mut_ptr().cast(),
                _ => tr_p.as_mut_ptr().cast(),
            };
            let st = crate::status_of(err, sift_f2a_scpool_init(p_ptr, mcxt, plim));
            if !st.is_ok() {
                close_pools(
                    pools_inited,
                    &mut ids_p,
                    &mut refs_p,
                    &mut over_p,
                    &mut tr_p,
                );
                return st;
            }
            pools_inited = idx + 1;
        }
        heap.clear();
        for i in 0..curs.len() {
            let st = curs[i].rewind(err);
            if !st.is_ok() {
                close_pools(
                    pools_inited,
                    &mut ids_p,
                    &mut refs_p,
                    &mut over_p,
                    &mut tr_p,
                );
                return st;
            }
            if curs[i].valid {
                heap.push(i);
                let hi = heap.len() - 1;
                rheap_sift_up(&mut heap, hi, &curs);
            }
        }
        let mut ehomes = vec![0u32; keys.len().max(1)];
        let mut en = 0u32;
        let mut overflow = 0u32;
        let mut e_idx = 0u32;
        have_ent = false;
        let mut status = SiftStatus::Ok;
        loop {
            let more = match kway_next(&mut curs, &mut heap, &mut rec, err) {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            };
            if !more {
                break;
            }
            let st = sift_host_check_interrupts(err);
            if !st.is_ok() {
                status = st;
                break;
            }
            let Ok(hidx) = keys.binary_search(&rec.home) else {
                status = set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope route: home key missing from table",
                );
                break;
            };
            let Ok(pidx) = pgens.binary_search(&rec.part_gen) else {
                status = set_err(
                    err,
                    SiftStatus::ErrInvariant,
                    "scope route: part_gen missing from table",
                );
                break;
            };
            let hidx = hidx as u32;
            let pidx = pidx as u32;
            if !have_ent || rec.entity_id != cur_ent {
                if have_ent {
                    let st = crate::status_of(
                        err,
                        flush_entity_homes(
                            refs_p.as_mut_ptr().cast(),
                            over_p.as_mut_ptr().cast(),
                            &ehomes[..en as usize],
                            &mut overflow,
                        ),
                    );
                    if !st.is_ok() {
                        status = st;
                        break;
                    }
                    e_idx += 1;
                }
                have_ent = true;
                cur_ent = rec.entity_id;
                if e_idx.is_multiple_of(SIFT_ENT_ROUTE_FENCE) {
                    let st = crate::status_of(err, crate::f2::cube::write_pod_st(out, &cur_ent));
                    if !st.is_ok() {
                        status = st;
                        break;
                    }
                }
                let st = crate::status_of(
                    err,
                    sift_f2a_scpool_append(
                        ids_p.as_mut_ptr().cast(),
                        ptr::from_ref(&cur_ent).cast(),
                        8,
                    ),
                );
                if !st.is_ok() {
                    status = st;
                    break;
                }
                ehomes[0] = hidx;
                en = 1;
            } else if ehomes[(en - 1) as usize] != hidx {
                if (en as usize) >= keys.len() {
                    status = set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "scope route: entity home count exceeds distinct keys",
                    );
                    break;
                }
                ehomes[en as usize] = hidx;
                en += 1;
            }
            let tr = SiftEntRoutePartTripleC {
                entity_idx: e_idx,
                home_idx: hidx,
                part_idx: pidx,
            };
            let st = crate::status_of(
                err,
                sift_f2a_scpool_append(
                    tr_p.as_mut_ptr().cast(),
                    ptr::from_ref(&tr).cast(),
                    size_of::<SiftEntRoutePartTripleC>() as u64,
                ),
            );
            if !st.is_ok() {
                status = st;
                break;
            }
        }
        if status.is_ok() && have_ent {
            status = crate::status_of(
                err,
                flush_entity_homes(
                    refs_p.as_mut_ptr().cast(),
                    over_p.as_mut_ptr().cast(),
                    &ehomes[..en as usize],
                    &mut overflow,
                ),
            );
        }
        if !status.is_ok() {
            close_pools(
                pools_inited,
                &mut ids_p,
                &mut refs_p,
                &mut over_p,
                &mut tr_p,
            );
            return status;
        }
        status = crate::status_of(
            err,
            stream_and_close_one_pool(out, ids_p.as_mut_ptr().cast(), false),
        );
        if !status.is_ok() {
            let mut eb = SiftErrBuf::default();
            for p in [refs_p.as_mut_ptr(), over_p.as_mut_ptr(), tr_p.as_mut_ptr()] {
                let _ = crate::status_of(&mut eb, sift_f2a_scpool_close(p.cast(), true));
            }
            return status;
        }
        status = crate::status_of(
            err,
            stream_and_close_one_pool(out, refs_p.as_mut_ptr().cast(), true),
        );
        if !status.is_ok() {
            let mut eb = SiftErrBuf::default();
            for p in [over_p.as_mut_ptr(), tr_p.as_mut_ptr()] {
                let _ = crate::status_of(&mut eb, sift_f2a_scpool_close(p.cast(), true));
            }
            return status;
        }
        status = crate::status_of(
            err,
            stream_and_close_one_pool(out, over_p.as_mut_ptr().cast(), true),
        );
        if status.is_ok() {
            status = crate::status_of(err, crate::f2::cube::write_pod_st(out, &ph));
        }
        if status.is_ok() {
            status = crate::status_of(
                err,
                sift_f2a_scope_write(out, pgens.as_ptr().cast(), (pgens.len() * 8) as u64),
            );
        }
        if !status.is_ok() {
            let mut eb = SiftErrBuf::default();
            let _ = crate::status_of(
                &mut eb,
                sift_f2a_scpool_close(tr_p.as_mut_ptr().cast(), true),
            );
            return status;
        }
        status = crate::status_of(
            err,
            stream_and_close_one_pool(out, tr_p.as_mut_ptr().cast(), true),
        );
        status
    })
}
unsafe fn flush_entity_homes(
    refs_p: *mut crate::cube::abi::SiftScopePoolC,
    over_p: *mut crate::cube::abi::SiftScopePoolC,
    ehomes: &[u32],
    overflow: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let en = ehomes.len() as u32;
        let r = if en == 1 {
            ehomes[0]
        } else {
            *overflow | SIFT_ENT_ROUTE_MULTI
        };
        crate::try_status!(unsafe {
            crate::status_of(
                err,
                sift_f2a_scpool_append(refs_p, ptr::from_ref(&r).cast(), 4),
            )
        });
        if en > 1 {
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_f2a_scpool_append(over_p, ptr::from_ref(&en).cast(), 4),
                )
            });
            crate::try_status!(unsafe {
                crate::status_of(
                    err,
                    sift_f2a_scpool_append(over_p, ehomes.as_ptr().cast(), u64::from(en) * 4),
                )
            });
            *overflow += 1 + en;
        }
        SiftStatus::Ok
    })
}
unsafe fn stream_and_close_one_pool(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    pool: *mut crate::cube::abi::SiftScopePoolC,
    pad: bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut sec = crate::f2::cube::empty_section();
        unsafe {
            sift_f2a_scpool_section(pool, &mut sec);
            let mut st = crate::status_of(
                err,
                sift_f2a_scope_stream_range(out, ptr::from_ref(&sec), 0, sec.len),
            );
            let _ = crate::status_of(err, sift_f2a_scpool_close(pool, false));
            if st.is_ok() && pad {
                st = crate::status_of(err, sift_f2a_scope_write_pad(out));
            }
            st
        }
    })
}
pub unsafe fn sift_rs_f2a_ent_route_delta_merge(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_sec: &SiftScopeSectionC,
    new_sec: &SiftScopeSectionC,
    retired_gens: *const u64,
    nretired: u32,
    max_part_gen: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _empty = crate::f2::cube::empty_section();
        let s0 = *old_sec;
        let s1 = *new_sec;
        let secs = [s0, s1];
        route_merge_parts(
            out,
            secs.as_ptr(),
            2,
            false,
            retired_gens,
            nretired,
            max_part_gen,
        )
    }
}
pub unsafe fn sift_rs_f2a_ent_route_union(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    max_part_gen: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { route_merge_parts(out, secs, nsecs, false, ptr::null(), 0, max_part_gen) }
}
pub unsafe fn sift_rs_f2a_ent_route_write_parts(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    parts: *const SiftScopeSectionC,
    max_part_gen: u64,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let plen = (*parts).len;
        if plen / (size_of::<SiftEntRoutePartRecC>() as u64) > u64::from(u32::MAX) {
            return set_err_hint(
                err,
                SiftStatus::ErrLimit,
                "scope entity route entry count exceeds limit",
                "Split the scope or reduce the number of parts per summary.",
            );
        }
        crate::status_of(
            err,
            route_merge_parts(out, parts, 1, true, ptr::null(), 0, max_part_gen),
        )
    })
}
