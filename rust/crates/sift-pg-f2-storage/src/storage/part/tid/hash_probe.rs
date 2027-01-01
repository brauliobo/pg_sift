use super::*;
pub unsafe fn sift_rs_tid_hash_find<'a>(
    rel: &'a HostRel,
    part: PartViewRef<'_>,
    nrows: u64,
    tid: u64,
    cached: Option<&mut TidHashHdr>,
) -> Result<PgBox<'a, [CTidHashHit]>, sift_host::SiftError> {
    let section = hash_section(part)?;
    let hdr = match cached {
        Some(h) if h.magic == SIFT_TID_HASH_MAGIC => *h,
        Some(h) => {
            *h = sift_rs_tid_hash_read_header(rel, section, nrows)?;
            *h
        }
        None => sift_rs_tid_hash_read_header(rel, section, nrows)?,
    };
    let slot_bytes = sift_tid_hash_slot_bytes(hdr.version);
    let hdr_sz = core::mem::size_of::<TidHashHdr>() as u64;
    let entries_at = hdr_sz + ((1u64 << hdr.log2_buckets) + 1) * 4;
    let bkt = u64::from(tid_hash_bucket(tid, hdr.log2_buckets));
    let mut span = [0u32; 2];
    section.read_at(rel, hdr_sz + bkt * 4, records_as_bytes_mut(&mut span))?;
    let max_item = slot_bytes.max(core::mem::size_of::<CTidHashHit>() as u64);
    if span[0] > span[1]
        || u64::from(span[1]) > nrows
        || u64::from(span[1] - span[0]) > (PG_MAX_ALLOC_SIZE as u64) / max_item
    {
        return Err(corrupt_err("sift: an address hash directory has a bucket past its entries"));
    }
    let cnt = (span[1] - span[0]) as usize;
    let mut raw = vec![0u8; cnt * slot_bytes as usize];
    if cnt != 0 {
        section.read_at(rel, entries_at + u64::from(span[0]) * slot_bytes, &mut raw)?;
    }
    let fp = tid_hash_fp(tid);
    let cx = unsafe { &*sift_pg_base::pg::mcxt_current() };
    let mut hits = sift_pg_base::pg::PgVec::with_capacity_in(cx, cnt)?;
    for sl in raw.chunks_exact(slot_bytes as usize).map(decode_slot).filter(|s| s.fp16 == fp) {
        if sl.granule_id >= part.ngranules() || u64::from(sl.row_idx) >= nrows {
            return Err(corrupt_data_err("sift: an address hash directory names a row that its part does not have"));
        }
        hits.push(CTidHashHit { row_idx: sl.row_idx, granule_id: sl.granule_id })?;
    }
    TID_HASH_LOOKUPS.fetch_add(1, Ordering::Relaxed);
    TID_HASH_GRANULES.fetch_add(hits.len() as u64, Ordering::Relaxed);
    hits.into_slice()
}

pub unsafe fn sift_rs_tid_hash_probe(
    rel: &HostRel,
    part: PartViewRef<'_>,
    dir: &[CGranuleDesc],
    nrows: u64,
    tid: u64,
    pr: &mut CTidHashProbe,
    mut matched: impl FnMut(u32, u16),
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let hits = sift_rs_tid_hash_find(rel, part, nrows, tid, Some(&mut *(&raw mut pr.hdr).cast()))?;
        for h in hits.iter() {
            let g = h.granule_id;
            let gd = &dir[g as usize];
            if pr.tids.is_null() || pr.granule != g {
                if !pr.tids.is_null() {
                    pg_free(pr.tids.cast::<u8>());
                    pr.tids = ptr::null_mut();
                }
                let reader = sift_pg_col::host::types::PartReader::borrow(rel, part.as_ptr())?;
                pr.tids = sift_f2d_part_read_tids_try(sift_pg_col::host::types::GranuleReader { reader, dir }, g)?
                    .into_raw()
                    .cast();
                pr.granule = g;
            }
            if u64::from(h.row_idx) < gd.row_base || u64::from(h.row_idx) - gd.row_base >= u64::from(gd.nrows) {
                return Err(corrupt_err("sift: an address hash entry names a row outside its granule"));
            }
            let row = (u64::from(h.row_idx) - gd.row_base) as usize;
            if *pr.tids.add(row) == tid {
                matched(g, row as u16);
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2_tid_dir_granules(
    rel: &HostRel,
    pin: &mut CSiftF2PartPin,
    tid: u64,
    make: bool,
) -> Result<Option<Vec<u32>>, sift_host::SiftError> {
    unsafe {
        let state = &*pin;
        let (mut d, denied) = (state.tdir.cast::<CTidDir>(), state.tdir_denied);
        if d.is_null() && make && !denied {
            let (part, gdir, uncached) = (state.part_ptr(), state.granules(), state.uncached.get());
            let ng = (&*part).hdr().ngranules;
            let gnrows_all: Vec<u16> = gdir.iter().map(|gd| gd.nrows).collect();
            let rows: u64 = gnrows_all.iter().map(|&n| u64::from(n)).sum();
            if u64::from(ng) <= GRANULE_MASK + 1 && !uncached && sift_f2d_cache_room(rows * 8) {
                let dcx = crate::f2::storage::part::sec_comp::create_mcxt(c"sift f2 tid directory")?;
                let dir_ptr = pg_alloc(dcx.as_ref(), core::mem::size_of::<CTidDir>(), false).cast::<CTidDir>();
                let entries = match sift_f2d_alloc_huge(dcx.as_ref(), (rows.max(1) as usize) * 8, false) {
                    Ok(p) if !dir_ptr.is_null() => p.cast::<u64>(),
                    _ => {
                        sift_f2d_mcxt_delete(dcx);
                        return Err(oom_err());
                    }
                };
                let scratch = match sift_f2d_mcxt_create(None, c"sift f2 tid directory scratch") {
                    Ok(cx) => cx.into_raw(),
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
                                rel.as_ptr(),
                                ptr::from_mut(pin).cast(),
                                g,
                                tids.as_mut_ptr(),
                            )?;
                        }
                        let gnrows = usize::from(gnrows_all[g as usize]);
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
                dir_ptr.write(CTidDir { n: filled as u64, entry: entries });
                let pin_cx = (&*pin).cx;
                if sift_f2d_cache_adopt_and_commit(dcx, pin_cx)? {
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
            return Ok(None);
        }
        let dr = &*d;
        let entries = sift_pg_base::guard::opt_slice(dr.entry, dr.n as usize);
        let lo = entries.partition_point(|&e| (e >> GRANULE_BITS) < tid);
        let matches = entries[lo..].iter().take_while(|&&e| (e >> GRANULE_BITS) == tid);
        Ok(Some(matches.map(|&e| (e & GRANULE_MASK) as u32).collect()))
    }
}
