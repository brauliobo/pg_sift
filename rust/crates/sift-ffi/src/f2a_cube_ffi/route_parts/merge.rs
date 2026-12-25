use super::*;

unsafe fn route_merge_parts(
    out: *mut c_void,
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    raw: bool,
    retired_gens: *const u64,
    nretired: u32,
    max_part_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if nsecs == 0 {
        // SAFETY: writes empty route parts.
        return unsafe { write_empty_route_parts(out, max_part_gen, err) };
    }
    let mut ret_sorted: Vec<u64> = if nretired == 0 || retired_gens.is_null() {
        Vec::new()
    } else {
        // SAFETY: `retired_gens` has `nretired` entries.
        let mut v = unsafe { slice::from_raw_parts(retired_gens, nretired as usize) }.to_vec();
        v.sort_unstable();
        v
    };
    let mut curs: Vec<RoutePartCur> = (0..nsecs).map(|_| RoutePartCur::empty()).collect();
    let mut heap: Vec<usize> = Vec::with_capacity(nsecs as usize);
    for i in 0..(nsecs as usize) {
        // SAFETY: `i < nsecs`.
        let sec = unsafe { secs.add(i) };
        let st = if raw {
            curs[i].raw = sec;
            // SAFETY: rewinds raw cursor.
            unsafe { curs[i].rewind(err) }
        } else {
            let ret = if i == 0 { ret_sorted.as_slice() } else { &[] };
            // SAFETY: initializes section cursor.
            unsafe { curs[i].init_section(sec, ret, max_part_gen, err) }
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
        // SAFETY: advances k-way merge.
        let more = match unsafe { kway_next(&mut curs, &mut heap, &mut rec, err) } {
            Ok(v) => v,
            Err(st) => return st,
        };
        if !more {
            break;
        }
        // SAFETY: checks PG interrupts safely.
        crate::try_status!(unsafe { sift_host_check_interrupts(err) });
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
        // SAFETY: writes empty route parts.
        return unsafe { write_empty_route_parts(out, max_part_gen, err) };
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
    // SAFETY: writes header and home keys.
    crate::try_status!(unsafe { crate::f2a_cube_ffi::write_pod_st(out, &hd, err) });
    // SAFETY: writes sorted keys.
    crate::try_status!(unsafe {
        sift_f2a_scope_write(
            out,
            keys.as_ptr().cast::<c_void>(),
            (keys.len() * 8) as u64,
            err,
        )
    });

    // SAFETY: queries temp_file_limit and current MemoryContext.
    let tfl = unsafe { sift_f2a_temp_file_limit() };
    let plim = if tfl == 0 {
        ((PG_MAX_ALLOC_SIZE / 2) - 1) as u64
    } else {
        u64::from(SIFT_SCOPE_SPILL_BLK)
    };
    // SAFETY: queries `CurrentMemoryContext`.
    let mcxt = unsafe { sift_host_current_mcxt() };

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
        let mut eb = SiftErrBuf::zeroed();
        for p in [ids_p, refs_p, over_p, tr_p]
            .into_iter()
            .take(inited as usize)
        {
            // SAFETY: closes initialized pool during cleanup.
            let _ =
                unsafe { sift_f2a_scpool_close(p.as_mut_ptr().cast::<c_void>(), true, &mut eb) };
        }
    };

    for idx in 0..4u8 {
        let p_ptr = match idx {
            0 => ids_p.as_mut_ptr().cast::<c_void>(),
            1 => refs_p.as_mut_ptr().cast::<c_void>(),
            2 => over_p.as_mut_ptr().cast::<c_void>(),
            _ => tr_p.as_mut_ptr().cast::<c_void>(),
        };
        // SAFETY: initializes pool `idx`.
        let st = unsafe { sift_f2a_scpool_init(p_ptr, mcxt, plim, err) };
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
        // SAFETY: rewinds cursor `i` for pass 2.
        let st = unsafe { curs[i].rewind(err) };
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
        // SAFETY: advances pass 2 k-way merge.
        let more = match unsafe { kway_next(&mut curs, &mut heap, &mut rec, err) } {
            Ok(v) => v,
            Err(st) => {
                status = st;
                break;
            }
        };
        if !more {
            break;
        }
        // SAFETY: checks interrupts.
        let st = unsafe { sift_host_check_interrupts(err) };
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
                // SAFETY: flushes previous entity home list into `refs_p` / `over_p`.
                let st = unsafe {
                    flush_entity_homes(
                        refs_p.as_mut_ptr().cast::<c_void>(),
                        over_p.as_mut_ptr().cast::<c_void>(),
                        &ehomes[..en as usize],
                        &mut overflow,
                        err,
                    )
                };
                if !st.is_ok() {
                    status = st;
                    break;
                }
                e_idx += 1;
            }
            have_ent = true;
            cur_ent = rec.entity_id;
            if e_idx.is_multiple_of(SIFT_ENT_ROUTE_FENCE) {
                // SAFETY: writes fence entity id.
                let st = unsafe { crate::f2a_cube_ffi::write_pod_st(out, &cur_ent, err) };
                if !st.is_ok() {
                    status = st;
                    break;
                }
            }
            // SAFETY: appends entity id to `ids_p`.
            let st = unsafe {
                sift_f2a_scpool_append(
                    ids_p.as_mut_ptr().cast::<c_void>(),
                    ptr::from_ref(&cur_ent).cast::<c_void>(),
                    8,
                    err,
                )
            };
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
        // SAFETY: appends triple to `tr_p`.
        let st = unsafe {
            sift_f2a_scpool_append(
                tr_p.as_mut_ptr().cast::<c_void>(),
                ptr::from_ref(&tr).cast::<c_void>(),
                size_of::<SiftEntRoutePartTripleC>() as u64,
                err,
            )
        };
        if !st.is_ok() {
            status = st;
            break;
        }
    }
    if status.is_ok() && have_ent {
        // SAFETY: flushes final entity home list into `refs_p` / `over_p`.
        status = unsafe {
            flush_entity_homes(
                refs_p.as_mut_ptr().cast::<c_void>(),
                over_p.as_mut_ptr().cast::<c_void>(),
                &ehomes[..en as usize],
                &mut overflow,
                err,
            )
        };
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

    // SAFETY: streams and closes each pool in order matching C layout.
    unsafe {
        status = stream_and_close_one_pool(out, ids_p.as_mut_ptr().cast::<c_void>(), false, err);
        if !status.is_ok() {
            let mut eb = SiftErrBuf::zeroed();
            for p in [refs_p.as_mut_ptr(), over_p.as_mut_ptr(), tr_p.as_mut_ptr()] {
                let _ = sift_f2a_scpool_close(p.cast::<c_void>(), true, &mut eb);
            }
            return status;
        }
        status = stream_and_close_one_pool(out, refs_p.as_mut_ptr().cast::<c_void>(), true, err);
        if !status.is_ok() {
            let mut eb = SiftErrBuf::zeroed();
            for p in [over_p.as_mut_ptr(), tr_p.as_mut_ptr()] {
                let _ = sift_f2a_scpool_close(p.cast::<c_void>(), true, &mut eb);
            }
            return status;
        }
        status = stream_and_close_one_pool(out, over_p.as_mut_ptr().cast::<c_void>(), true, err);
        if status.is_ok() {
            status = crate::f2a_cube_ffi::write_pod_st(out, &ph, err);
        }
        if status.is_ok() {
            status = sift_f2a_scope_write(
                out,
                pgens.as_ptr().cast::<c_void>(),
                (pgens.len() * 8) as u64,
                err,
            );
        }
        if !status.is_ok() {
            let mut eb = SiftErrBuf::zeroed();
            let _ = sift_f2a_scpool_close(tr_p.as_mut_ptr().cast::<c_void>(), true, &mut eb);
            return status;
        }
        status = stream_and_close_one_pool(out, tr_p.as_mut_ptr().cast::<c_void>(), true, err);
    }
    status
}

unsafe fn flush_entity_homes(
    refs_p: *mut c_void,
    over_p: *mut c_void,
    ehomes: &[u32],
    overflow: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let en = ehomes.len() as u32;
    let r = if en == 1 {
        ehomes[0]
    } else {
        *overflow | SIFT_ENT_ROUTE_MULTI
    };
    // SAFETY: appends ref word to `refs_p`.
    crate::try_status!(unsafe {
        sift_f2a_scpool_append(refs_p, ptr::from_ref(&r).cast::<c_void>(), 4, err)
    });
    if en > 1 {
        // SAFETY: appends overflow count and home ordinals.
        crate::try_status!(unsafe {
            sift_f2a_scpool_append(over_p, ptr::from_ref(&en).cast::<c_void>(), 4, err)
        });
        // SAFETY: appends `en` u32 ordinals.
        crate::try_status!(unsafe {
            sift_f2a_scpool_append(
                over_p,
                ehomes.as_ptr().cast::<c_void>(),
                u64::from(en) * 4,
                err,
            )
        });
        *overflow += 1 + en;
    }
    SiftStatus::Ok
}

unsafe fn stream_and_close_one_pool(
    out: *mut c_void,
    pool: *mut c_void,
    pad: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut sec = crate::f2a_cube_ffi::empty_section();
    // SAFETY: captures pool section, streams it to `out`, and closes it.
    unsafe {
        sift_f2a_scpool_section(pool, &mut sec);
        let mut st =
            sift_f2a_scope_stream_range(out, ptr::from_ref(&sec).cast::<c_void>(), 0, sec.len, err);
        let _ = sift_f2a_scpool_close(pool, false, err);
        if st.is_ok() && pad {
            st = sift_f2a_scope_write_pad(out, err);
        }
        st
    }
}

/// FFI entrypoint for `sift_ent_route_delta_merge`.
///
/// # Safety
/// `out` must be valid; `old_sec`, `new_sec`, and `retired_gens` may be null.
pub unsafe extern "C" fn sift_rs_f2a_ent_route_delta_merge(
    out: *mut c_void,
    old_sec: *const SiftScopeSectionC,
    new_sec: *const SiftScopeSectionC,
    retired_gens: *const u64,
    nretired: u32,
    max_part_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let empty = crate::f2a_cube_ffi::empty_section();
    let s0 = if old_sec.is_null() {
        empty
    } else {
        // SAFETY: `old_sec` is non-null and valid.
        unsafe { *old_sec }
    };
    let s1 = if new_sec.is_null() {
        empty
    } else {
        // SAFETY: `new_sec` is non-null and valid.
        unsafe { *new_sec }
    };
    let secs = [s0, s1];
    // SAFETY: merges two sections.
    unsafe {
        route_merge_parts(
            out,
            secs.as_ptr(),
            2,
            false,
            retired_gens,
            nretired,
            max_part_gen,
            err,
        )
    }
}

/// FFI entrypoint for `sift_ent_route_union`.
///
/// # Safety
/// `out` and `secs` (for `nsecs` entries) must be valid.
pub unsafe extern "C" fn sift_rs_f2a_ent_route_union(
    out: *mut c_void,
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    max_part_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: merges `nsecs` sections.
    unsafe { route_merge_parts(out, secs, nsecs, false, ptr::null(), 0, max_part_gen, err) }
}

/// FFI entrypoint for `sift_ent_route_write_parts`.
///
/// # Safety
/// `out` and `parts` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_ent_route_write_parts(
    out: *mut c_void,
    parts: *const SiftScopeSectionC,
    max_part_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `parts` is valid.
    let plen = unsafe { (*parts).len };
    if plen / (size_of::<SiftEntRoutePartRecC>() as u64) > u64::from(u32::MAX) {
        return set_err_hint(
            err,
            SiftStatus::ErrLimit,
            "scope entity route entry count exceeds limit",
            "Split the scope or reduce the number of parts per summary.",
        );
    }
    // SAFETY: writes raw sorted parts section.
    unsafe { route_merge_parts(out, parts, 1, true, ptr::null(), 0, max_part_gen, err) }
}
