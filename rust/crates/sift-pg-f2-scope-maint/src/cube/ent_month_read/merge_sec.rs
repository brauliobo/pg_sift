use super::cursor::{EmSecCur, em_secheap_push, em_secheap_sift_down};
use super::*;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;

#[inline]
unsafe fn advance_secheap(
    heap: &mut Vec<usize>,
    cur: &mut [EmSecCur],
    idx: usize,
) -> Result<(), SiftError> {
    unsafe {
        cur[idx].next()?;
        if cur[idx].valid {
            em_secheap_sift_down(heap, 0, cur);
        } else {
            let last = heap.pop().unwrap_or(0);
            if !heap.is_empty() {
                heap[0] = last;
                em_secheap_sift_down(heap, 0, cur);
            }
        }
        Ok(())
    }
}

pub unsafe fn sift_rs_f2a_em_split(
    job: *const c_void,
    cuts: *mut i64,
    np: u32,
    n_out: *mut u32,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_em_read(0);
        *n_out = 0;
        let mut nsrc = 0u32;
        let mut metas: *const *const SiftScopeMetaC = ptr::null();
        sift_f2a_merge_job_em_metas(job.cast(), &mut nsrc, &mut metas)?;
        let mut largest: *const SiftScopeSectionC = ptr::null();
        let mut hdr = SiftScopeEntityMonthHeaderC::default();
        let mut sources = 0u32;
        let mut total = 0u64;
        let metas_s = sift_pg_base::guard::opt_slice(metas, (nsrc) as usize);
        for s in 0..nsrc {
            let m = &*(metas_s[s as usize]);
            if (m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0 {
                return Ok(());
            }
            let mut h = SiftScopeEntityMonthHeaderC::default();
            let mut ok = false;
            sift_rs_f2a_em_open_sec_hdr(&m.entity_month, &mut h, &mut ok)?;
            if !ok || h.nentries == 0 {
                continue;
            }
            total += u64::from(h.nentries);
            sources += 1;
            if h.nentries > hdr.nentries {
                largest = &m.entity_month;
                hdr = h;
            }
        }
        if sources < 2 || total < u64::from(EM_FENCE) || np == 0 {
            return Ok(());
        }
        let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
        let mut n = 0u32;
        for i in 0..np {
            let mut e = SiftScopeEntityMonthEntryC::default();
            let at = u64::from(i) * u64::from(hdr.nentries) / u64::from(np);
            sift_f2a_bytes_read(
                largest,
                hdr.entries_off + at * esz,
                esz,
                ptr::from_mut(&mut e).cast(),
            )?;
            let dup = n > 0
                && sift_pg_base::guard::opt_slice(cuts, n as usize)[n as usize - 1] == e.entity_id;
            if !dup {
                cuts.add(n as usize).write(e.entity_id);
                n += 1;
            }
        }
        *n_out = if n > 1 { n } else { 0 };
        Ok(())
    }
}

pub unsafe fn sift_rs_f2a_em_stitch(
    eo: *mut EmOutC,
    sec: *const SiftScopeSectionC,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_em_read(1);
        let eor = &mut *eo;
        let base = sift_f2a_write_len(eor.out) - eor.base;
        let mut c = EmSecCur::new(sec);
        let mut ok = false;
        sift_rs_f2a_em_open_sec_hdr(sec, &mut c.hdr, &mut ok)?;
        if !ok {
            return Err(crate::err_of(
                SiftStatus::ErrInvariant,
                "scope merge: invalid entity-month shard",
            ));
        }
        c.load_parts()?;
        c.next()?;
        let mut end_off = 0u64;
        while c.valid {
            let mut dm_bytes = 0u32;
            if !em_dm_wire_len_inner(
                sec,
                c.hdr.cubes_off + c.cur.cube_off + u64::from(c.cur.cube_len),
                c.cur.day_mask_len,
                &mut dm_bytes,
            )? {
                return Err(crate::err_of(
                    SiftStatus::ErrCorruptOtherData,
                    "scope merge: invalid entity-month day mask length",
                ));
            }
            let eend = c.cur.cube_off + u64::from(c.cur.cube_len) + u64::from(dm_bytes);
            if eend > end_off {
                end_off = eend;
            }
            sift_rs_f2a_em_out_push(
                eo,
                &c.k,
                base + c.cur.cube_off,
                c.cur.cube_len,
                c.cur.day_mask_len,
            )?;
            c.next()?;
        }
        sift_f2a_scope_stream_range(eor.out, sec, c.hdr.cubes_off, end_off)
    }
}

unsafe fn em_merge_sections_impl(
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    drop_ents: *const i64,
    ndrop: u32,
    drop_parts: *const u64,
    ndrop_parts: u32,
    lo: *const i64,
    hi: *const i64,
    out: &mut crate::cube::abi::SiftScopeWriteC,
    pool_limit: u64,
    budget: *mut SiftScopePoolBudgetC,
) -> Result<(), SiftError> {
    unsafe {
        if nsecs == 0 {
            return Ok(());
        }
        let n = nsecs as usize;
        let mut cur: Vec<EmSecCur> = (0..n).map(|s| EmSecCur::new(secs.add(s))).collect();
        let mut heap: Vec<usize> = Vec::with_capacity(n);
        for s in 0..n {
            let sec = secs.add(s);
            if (&*sec).len == 0 {
                continue;
            }
            let mut hok = false;
            sift_rs_f2a_em_open_sec_hdr(sec, &mut cur[s].hdr, &mut hok)?;
            if !hok || cur[s].hdr.nentries == 0 {
                continue;
            }
            cur[s].load_parts()?;
            if !lo.is_null() {
                let mut pos = 0u32;
                sift_rs_f2a_em_find_entity(sec, &cur[s].hdr, *lo, &mut pos)?;
                cur[s].pos = pos;
            }
            if !hi.is_null() {
                let mut end_pos = 0u32;
                sift_rs_f2a_em_find_entity(sec, &cur[s].hdr, *hi, &mut end_pos)?;
                cur[s].hdr.nentries = end_pos;
            }
            if s == 0 && !drop_ents.is_null() && ndrop > 0 {
                cur[s].drop_ents = drop_ents;
                cur[s].ndrop = ndrop;
            }
            if s == 0 && !drop_parts.is_null() && ndrop_parts > 0 {
                cur[s].drop_parts = drop_parts;
                cur[s].ndrop_parts = ndrop_parts;
            }
            cur[s].next()?;
            if cur[s].valid {
                em_secheap_push(&mut heap, s, &cur);
            }
        }
        if heap.is_empty() {
            return Ok(());
        }
        let mut eo: EmOutC = FromZeros::new_zeroed();
        sift_rs_f2a_em_out_init_budget(&raw mut eo, out, pool_limit, budget)?;
        let eo = &mut eo;
        let mut coal = sift_f2_cube::pcontrib_order::EmCopySpanCoalescer::new();
        let read_dm_len =
            |c: &EmSecCur, e: &SiftScopeEntityMonthEntryC| -> Result<u32, SiftError> {
                let mut dm_bytes = 0u32;
                if !em_dm_wire_len_inner(
                    c.sec,
                    c.hdr.cubes_off + e.cube_off + u64::from(e.cube_len),
                    e.day_mask_len,
                    &mut dm_bytes,
                )? {
                    return Err(crate::err_of(
                        SiftStatus::ErrCorruptOtherData,
                        "scope merge: invalid entity-month day mask length",
                    ));
                }
                Ok(dm_bytes)
            };
        let read_cube_and_dm = |c: &EmSecCur,
                                e: &SiftScopeEntityMonthEntryC,
                                dst_cube: *mut SiftScopeCubeAccC,
                                dst_dm: &mut SiftEmDayMasksC|
         -> Result<bool, SiftError> {
            let dm_bytes = read_dm_len(c, e)?;
            let (owned, bytes) = crate::f2::cube::bytes_view(
                c.sec,
                c.hdr.cubes_off + e.cube_off,
                u64::from(e.cube_len) + u64::from(dm_bytes),
            )?;
            let mut have = false;
            let res =
                sift_rs_f2a_scube_read_bytes(bytes, e.cube_len, dst_cube, true, true, &mut have);
            if res.is_ok() && have && dm_bytes > 0 {
                let _ = sift_em_dm_decode(
                    bytes.add(e.cube_len as usize),
                    dm_bytes,
                    e.day_mask_len == SIFT_EM_DM_WIDE_LEN,
                    dst_dm,
                );
            }
            pfree(owned);
            res?;
            Ok(have)
        };
        let run_res = (|| -> Result<(), SiftError> {
            while !heap.is_empty() {
                let s0 = heap[0];
                let best = cur[s0].k;
                let e0 = cur[s0].cur;
                sift_pg_base::pg::error::check_interrupts()?;
                advance_secheap(&mut heap, &mut cur, s0)?;
                if heap.is_empty() || em_key_cmp(&cur[heap[0]].k, &best) != Ordering::Equal {
                    let cur_off = sift_f2a_write_len(eo.out) - eo.base;
                    let dm_bytes = read_dm_len(&cur[s0], &e0)?;
                    let (flush_prev, off) = coal.push(
                        s0,
                        cur[s0].hdr.cubes_off + e0.cube_off,
                        u64::from(e0.cube_len) + u64::from(dm_bytes),
                        cur_off,
                    );
                    if let Some(sp) = flush_prev {
                        sift_f2a_scope_stream_range(
                            eo.out,
                            cur[sp.src_idx].sec,
                            sp.src_off,
                            sp.len,
                        )?;
                    }
                    sift_rs_f2a_em_out_push(eo, &best, off, e0.cube_len, e0.day_mask_len)?;
                } else {
                    if let Some(sp) = coal.flush() {
                        sift_f2a_scope_stream_range(
                            eo.out,
                            cur[sp.src_idx].sec,
                            sp.src_off,
                            sp.len,
                        )?;
                    }
                    let mut acc = SiftScopeCubeAccC::default();
                    let mut dm_acc: SiftEmDayMasksC = FromZeros::new_zeroed();
                    let mut have = read_cube_and_dm(&cur[s0], &e0, &raw mut acc, &mut dm_acc)?;
                    let merge_res = (|| -> Result<(), SiftError> {
                        while !heap.is_empty()
                            && em_key_cmp(&cur[heap[0]].k, &best) == Ordering::Equal
                        {
                            let sr = heap[0];
                            let er = cur[sr].cur;
                            let mut cb = SiftScopeCubeAccC::default();
                            let mut dm_r: SiftEmDayMasksC = FromZeros::new_zeroed();
                            if read_cube_and_dm(&cur[sr], &er, &raw mut cb, &mut dm_r)? {
                                if !have {
                                    acc = cb;
                                    dm_acc = dm_r;
                                    have = true;
                                } else {
                                    em_merge_cube(&raw mut acc, &raw mut cb)?;
                                    sift_em_dm_merge(&mut dm_acc, &dm_r);
                                }
                            }
                            advance_secheap(&mut heap, &mut cur, sr)?;
                        }
                        if have {
                            sift_rs_f2a_em_out_emit_cube(eo, &best, &raw const acc, &dm_acc)?;
                        }
                        Ok(())
                    })();
                    if have {
                        sift_scube_free(&raw mut acc);
                    }
                    merge_res?;
                }
            }
            if let Some(sp) = coal.flush() {
                sift_f2a_scope_stream_range(eo.out, cur[sp.src_idx].sec, sp.src_off, sp.len)?;
            }
            sift_rs_f2a_em_out_finish(eo)
        })();
        let free_res = sift_rs_f2a_em_out_free(eo);
        run_res.and(free_res)
    }
}

#[inline]
pub unsafe fn sift_rs_f2a_em_merge_sections(
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
) -> Result<(), SiftError> {
    unsafe {
        em_merge_sections_impl(
            secs,
            nsecs,
            ptr::null(),
            0,
            ptr::null(),
            0,
            ptr::null(),
            ptr::null(),
            &mut *out,
            0,
            ptr::null_mut(),
        )
    }
}

#[inline]
pub(crate) unsafe fn sift_rs_f2a_em_merge_range_budget(
    secs: *const SiftScopeSectionC,
    nsecs: u32,
    lo: *const i64,
    hi: *const i64,
    out: *mut crate::cube::abi::SiftScopeWriteC,
    pool_limit: u64,
    budget: *mut SiftScopePoolBudgetC,
) -> Result<(), SiftError> {
    unsafe {
        em_merge_sections_impl(
            secs,
            nsecs,
            ptr::null(),
            0,
            ptr::null(),
            0,
            lo,
            hi,
            &mut *out,
            pool_limit,
            budget,
        )
    }
}

pub(crate) unsafe fn sift_rs_f2a_em_merge_filtered_parts(
    old_sec: &SiftScopeSectionC,
    drop_ents: *const i64,
    ndrop: u32,
    drop_parts: *const u64,
    ndrop_parts: u32,
    extras: *const SiftScopeSectionC,
    nextras: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
) -> Result<(), SiftError> {
    unsafe {
        let mut all = Vec::with_capacity((nextras as usize) + 1);
        all.push(*old_sec);
        let extras_s = sift_pg_base::guard::opt_slice(extras, nextras as usize);
        for i in 0..(nextras as usize) {
            all.push(extras_s[i]);
        }
        em_merge_sections_impl(
            all.as_ptr(),
            nextras + 1,
            drop_ents,
            ndrop,
            drop_parts,
            ndrop_parts,
            ptr::null(),
            ptr::null(),
            &mut *out,
            0,
            ptr::null_mut(),
        )
    }
}

#[inline]
pub unsafe fn sift_rs_f2a_em_merge_filtered(
    old_sec: &SiftScopeSectionC,
    drop_ents: *const i64,
    ndrop: u32,
    extras: *const SiftScopeSectionC,
    nextras: u32,
    out: *mut crate::cube::abi::SiftScopeWriteC,
) -> Result<(), SiftError> {
    unsafe {
        sift_rs_f2a_em_merge_filtered_parts(
            old_sec,
            drop_ents,
            ndrop,
            ptr::null(),
            0,
            extras,
            nextras,
            out,
        )
    }
}
