use super::*;
pub unsafe fn sift_rs_tid_hash_find(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    nrows: u64,
    tid: u64,
    cached: *mut TidHashHdr,
    hits_out: *mut *mut CTidHashHit,
    n_out: *mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let se = sift_f2d_part_section(part, SEC_TID_HASH);
        let hdr = if let Some(header) = cached
            .as_ref()
            .filter(|h| !se.is_null() && h.magic == SIFT_TID_HASH_MAGIC)
        {
            *header
        } else {
            read_hdr_impl(rel, part, se, nrows)?
        };
        sift_pg_base::guard::write_opt(cached, hdr);
        let slot_bytes = sift_tid_hash_slot_bytes(hdr.version);
        let hdr_sz = core::mem::size_of::<TidHashHdr>() as u64;
        let entries_at = hdr_sz + ((1u64 << hdr.log2_buckets) + 1) * 4;
        let bkt = u64::from(tid_hash_bucket(tid, hdr.log2_buckets));
        let mut span = [0u32; 2];
        crate::f2::storage::part::base::read::part_read_section_bytes_impl(
            rel,
            part,
            se,
            hdr_sz + bkt * 4,
            8,
            span.as_mut_ptr().cast(),
        )?;
        let max_item = slot_bytes.max(core::mem::size_of::<CTidHashHit>() as u64);
        if span[0] > span[1]
            || u64::from(span[1]) > nrows
            || u64::from(span[1] - span[0]) > (PG_MAX_ALLOC_SIZE as u64) / max_item
        {
            return Err(corrupt_err(
                "sift: an address hash directory has a bucket past its entries",
            ));
        }
        let cnt = (span[1] - span[0]) as usize;
        let mut raw = vec![0u8; cnt.max(1) * (slot_bytes as usize)];
        let hits = pg_alloc(
            ptr::null_mut(),
            cnt.max(1) * core::mem::size_of::<CTidHashHit>(),
            false,
        )
        .cast::<CTidHashHit>();
        if hits.is_null() {
            return Err(oom_err());
        }
        if cnt > 0 {
            let rst = sift_pg_base::host_result!(sift_f2d_part_read_sec_bytes_try(
                rel,
                part,
                se,
                entries_at + u64::from(span[0]) * slot_bytes,
                (cnt as u64) * slot_bytes,
                raw.as_mut_ptr().cast()
            ));
            if let Err(error) = rst {
                pg_free(hits.cast::<u8>());
                return Err(error);
            }
        }
        let slots = sift_pg_base::guard::opt_slice_mut(hits, cnt);
        let fp = tid_hash_fp(tid);
        let mut k = 0usize;
        if hdr.version == SIFT_TID_HASH_VER_V3 {
            for i in 0..cnt {
                let sl = ptr::read_unaligned(raw.as_ptr().cast::<TidHashSlotV3>().add(i));
                if sl.fp16 == fp {
                    slots[k] = CTidHashHit {
                        row_idx: sl.row_idx,
                        granule_id: sl.granule_id,
                    };
                    k += 1;
                }
            }
        } else {
            for i in 0..cnt {
                let sl = ptr::read_unaligned(raw.as_ptr().cast::<TidHashSlotV2>().add(i));
                if sl.fp16 == fp {
                    slots[k] = CTidHashHit {
                        row_idx: sl.row_idx,
                        granule_id: u32::from(sl.granule_id),
                    };
                    k += 1;
                }
            }
        }
        let ngranules = crate::f2::storage::granule::part::part_ngranules(part);
        for h in &slots[..k] {
            if h.granule_id >= ngranules || u64::from(h.row_idx) >= nrows {
                pg_free(hits.cast::<u8>());
                return Err(corrupt_data_err(
                    "sift: an address hash directory names a row that its part does not have",
                ));
            }
        }
        TID_HASH_LOOKUPS.fetch_add(1, Ordering::Relaxed);
        TID_HASH_GRANULES.fetch_add(k as u64, Ordering::Relaxed);
        *hits_out = hits;
        *n_out = k as i32;
        Ok(())
    }
}

pub unsafe fn sift_rs_tid_hash_probe(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    dir: *const CGranuleDesc,
    nrows: u64,
    tid: u64,
    probe: *mut CTidHashProbe,
    match_fn: CTidHashMatchFn,
    arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut hits = ptr::null_mut();
        let mut n: c_int = 0;
        let pr = &mut *probe;
        sift_rs_tid_hash_find(
            rel,
            part,
            nrows,
            tid,
            (&raw mut pr.hdr).cast(),
            &mut hits,
            &mut n,
        )?;
        let res = (|| -> Result<(), sift_host::SiftError> {
            for &h in sift_pg_base::guard::opt_slice(hits, n as usize) {
                let g = h.granule_id;
                let gd = &*dir.add(g as usize);
                if pr.tids.is_null() || pr.granule != g {
                    if !pr.tids.is_null() {
                        pg_free(pr.tids.cast::<u8>());
                        pr.tids = ptr::null_mut();
                    }
                    sift_pg_base::host_result!(sift_f2d_part_read_tids_try(
                        rel,
                        part,
                        dir,
                        g,
                        &mut pr.tids
                    ))?;
                    pr.granule = g;
                }
                if u64::from(h.row_idx) < gd.row_base
                    || u64::from(h.row_idx) - gd.row_base >= u64::from(gd.nrows)
                {
                    return Err(corrupt_err(
                        "sift: an address hash entry names a row outside its granule",
                    ));
                }
                let row = (u64::from(h.row_idx) - gd.row_base) as usize;
                if *pr.tids.add(row) == tid {
                    match_fn(arg, g, row as u16);
                }
            }
            Ok(())
        })();
        pg_free(hits.cast::<u8>());
        res
    }
}
pub unsafe fn sift_rs_f2_tid_dir_granules(
    rel: *mut sift_abi::HostRel,
    pin: *mut CSiftF2PartPin,
    tid: u64,
    make: bool,
    gids_out: &mut *mut u32,
    n_out: &mut c_int,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *found_out = false;
        let state = &*pin;
        let (mut d, denied) = (state.tdir.cast::<CTidDir>(), state.tdir_denied);
        if d.is_null() && make && !denied {
            let (part, gdir, uncached) = (state.part, state.gdir.cast_const(), state.uncached);
            let ng = (&*part).hdr.ngranules;
            let rows: u64 = sift_pg_base::guard::opt_slice(gdir, ng as usize)
                .iter()
                .map(|gd| u64::from(gd.nrows))
                .sum();
            if u64::from(ng) <= GRANULE_MASK + 1 && !uncached && sift_f2d_cache_room(rows * 8) {
                let dcx =
                    crate::f2::storage::part::sec_comp::create_mcxt(c"sift f2 tid directory")?;
                let dir_ptr =
                    pg_alloc(dcx, core::mem::size_of::<CTidDir>(), false).cast::<CTidDir>();
                let entries = match sift_f2d_alloc_huge(dcx, (rows.max(1) as usize) * 8, false) {
                    Ok(p) if !dir_ptr.is_null() => p.cast::<u64>(),
                    _ => {
                        sift_f2d_mcxt_delete(dcx);
                        return Err(oom_err());
                    }
                };
                let scratch = match sift_f2d_mcxt_create(
                    ptr::null_mut(),
                    c"sift f2 tid directory scratch".as_ptr(),
                ) {
                    Ok(cx) => cx,
                    Err(e) => {
                        sift_f2d_mcxt_delete(dcx);
                        return Err(e);
                    }
                };
                let mut tids = vec![0u64; SIFT_GRANULE_ROWS];
                let buffer = sift_pg_base::guard::opt_slice_mut(entries, rows as usize);
                let mut filled = 0usize;
                let build_res = (|| -> Result<(), sift_host::SiftError> {
                    for g in 0..ng {
                        {
                            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(scratch);
                            crate::f2::storage::l0::gbuf::gbuf::sift_r3_pin_granule_tids(
                                rel,
                                pin.cast(),
                                g,
                                tids.as_mut_ptr(),
                            )?;
                        }
                        let gnrows = usize::from(
                            sift_pg_base::guard::opt_slice(gdir, ng as usize)[g as usize].nrows,
                        );
                        for &t in &tids[..gnrows] {
                            buffer[filled] = (t << GRANULE_BITS) | u64::from(g);
                            filled += 1;
                        }
                        sift_f2d_mcxt_reset(scratch);
                    }
                    Ok(())
                })();
                sift_f2d_mcxt_delete(scratch);
                if let Err(e) = build_res {
                    sift_f2d_mcxt_delete(dcx);
                    return Err(e);
                }
                buffer[..filled].sort_unstable();
                dir_ptr.write(CTidDir {
                    n: filled as u64,
                    entry: entries,
                });
                let pin_cx = (&*pin).cx;
                if sift_f2d_cache_adopt_and_commit(dcx, pin_cx) {
                    d = dir_ptr;
                } else {
                    d = ptr::null_mut();
                }
            }
            let state = &mut *pin;
            state.tdir = d.cast();
            state.tdir_denied = d.is_null();
        }
        if d.is_null() {
            return Ok(());
        }
        let dr = &*d;
        let entries = sift_pg_base::guard::opt_slice(dr.entry, dr.n as usize);
        let lo = entries.partition_point(|&e| (e >> GRANULE_BITS) < tid);
        let cnt = entries[lo..]
            .iter()
            .take_while(|&&e| (e >> GRANULE_BITS) == tid)
            .count();
        let out = pg_alloc(ptr::null_mut(), cnt.max(1) * 4, false).cast::<u32>();
        if out.is_null() {
            return Err(oom_err());
        }
        for (k, slot) in sift_pg_base::guard::opt_slice_mut(out, cnt)
            .iter_mut()
            .enumerate()
        {
            *slot = (entries[lo + k] & GRANULE_MASK) as u32;
        }
        *n_out = cnt as i32;
        *gids_out = out;
        *found_out = true;
        Ok(())
    }
}
