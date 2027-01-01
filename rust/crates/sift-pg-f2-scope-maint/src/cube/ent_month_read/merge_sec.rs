use super::cursor::{EmSecCur, em_secheap_before};
use super::*;
use crate::cube::abi::Section;
use sift_abi::heap::{sift_down, sift_up};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;

#[inline]
unsafe fn advance_secheap(heap: &mut Vec<usize>, cur: &mut [EmSecCur<'_>], idx: usize) -> Result<(), SiftError> {
    unsafe {
        cur[idx].next()?;
        if !cur[idx].valid {
            heap.swap_remove(0);
        }
        sift_down(heap, 0, |&a, &b| em_secheap_before(cur, a, b));
        Ok(())
    }
}

pub unsafe fn sift_rs_f2a_em_split(
    job: *const c_void,
    cuts: *mut i64,
    np: u32,
    n_out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_em_read(0);
        *n_out = 0;
        let mut nsrc = 0u32;
        let mut metas: *const *const SiftScopeMetaC = ptr::null();
        sift_f2a_merge_job_em_metas(&*job.cast(), &mut nsrc, &mut metas)?;
        let mut largest = Section::EMPTY;
        let mut hdr = SiftScopeEntityMonthHeaderC::default();
        let mut sources = 0u32;
        let mut total = 0u64;
        let metas_s = sift_pg_base::guard::opt_slice(metas, (nsrc) as usize);
        for s in 0..nsrc {
            let m = &*(metas_s[s as usize]);
            if (m.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0 {
                return Ok(());
            }
            let Some(h) = em_read_header(m.entity_month.get())?.filter(|h| h.nentries > 0) else {
                continue;
            };
            total += u64::from(h.nentries);
            sources += 1;
            if h.nentries > hdr.nentries {
                largest = m.entity_month.get();
                hdr = h;
            }
        }
        if sources < 2 || total < u64::from(EM_FENCE) || np == 0 {
            return Ok(());
        }
        let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
        let mut n = 0u32;
        for i in 0..np {
            let at = u64::from(i) * u64::from(hdr.nentries) / u64::from(np);
            let e: SiftScopeEntityMonthEntryC = largest.read(hdr.entries_off + at * esz)?;
            let dup = n > 0 && sift_pg_base::guard::opt_slice(cuts, n as usize)[n as usize - 1] == e.entity_id;
            if !dup {
                cuts.add(n as usize).write(e.entity_id);
                n += 1;
            }
        }
        *n_out = if n > 1 { n } else { 0 };
        Ok(())
    }
}

pub unsafe fn sift_rs_f2a_em_stitch(eo: &mut EmOut<'_>, sec: Section<'_>) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_em_read(1);
        let base = eo.len();
        let mut c = EmSecCur::new(sec);
        c.hdr = em_read_header(sec)?
            .ok_or_else(|| crate::err_of(SiftStatus::ErrInvariant, "scope merge: invalid entity-month shard"))?;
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
            eo.push(&c.k, base + c.cur.cube_off, c.cur.cube_len, c.cur.day_mask_len)?;
            c.next()?;
        }
        sift_f2a_scope_stream_range(eo.out, sec, c.hdr.cubes_off, end_off)
    }
}

/// What a merge of entity-month sections leaves out, and the memory its output may hold.
#[derive(Default)]
pub(crate) struct EmMerge<'a> {
    /// Entities and parts that the first section loses. When both are set, an entry must match both.
    pub(crate) drop_ents: &'a [i64],
    pub(crate) drop_parts: &'a [u64],
    pub(crate) lo: Option<i64>,
    pub(crate) hi: Option<i64>,
    pub(crate) pool_limit: u64,
    pub(crate) budget: *mut SiftScopePoolBudgetC,
}

pub(crate) unsafe fn em_merge_sections(
    secs: &[Section<'_>],
    opts: &EmMerge<'_>,
    out: &mut dyn ScopeOut,
) -> Result<(), SiftError> {
    unsafe {
        let mut cur: Vec<EmSecCur<'_>> = secs.iter().map(|&sec| EmSecCur::new(sec)).collect();
        let mut heap: Vec<usize> = Vec::with_capacity(secs.len());
        for (s, &sec) in secs.iter().enumerate() {
            if sec.is_empty() {
                continue;
            }
            let Some(hdr) = em_read_header(sec)?.filter(|hdr| hdr.nentries > 0) else {
                continue;
            };
            cur[s].hdr = hdr;
            cur[s].load_parts()?;
            if let Some(lo) = opts.lo {
                cur[s].pos = em_lower_bound(sec, &hdr, lo)?;
            }
            if let Some(hi) = opts.hi {
                cur[s].hdr.nentries = em_lower_bound(sec, &hdr, hi)?;
            }
            if s == 0 {
                cur[s].drop_ents = opts.drop_ents;
                cur[s].drop_parts = opts.drop_parts;
            }
            cur[s].next()?;
            if cur[s].valid {
                heap.push(s);
                sift_up(&mut heap, |&a, &b| em_secheap_before(&cur, a, b));
            }
        }
        if heap.is_empty() {
            return Ok(());
        }
        let mut eo = EmOut::new(out, opts.pool_limit, opts.budget)?;
        let mut coal = sift_f2_cube::pcontrib_order::EmCopySpanCoalescer::new();
        let read_dm_len = |c: &EmSecCur<'_>, e: &SiftScopeEntityMonthEntryC| -> Result<u32, SiftError> {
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
        let read_cube_and_dm = |c: &EmSecCur<'_>,
                                e: &SiftScopeEntityMonthEntryC,
                                dst_cube: *mut SiftScopeCubeAccC,
                                dst_dm: &mut SiftEmDayMasksC|
         -> Result<bool, SiftError> {
            let dm_bytes = read_dm_len(c, e)?;
            let bytes = c.sec.view(c.hdr.cubes_off + e.cube_off, u64::from(e.cube_len) + u64::from(dm_bytes))?;
            let mut have = false;
            let res = sift_rs_f2a_scube_read_bytes(bytes.as_ptr().cast(), e.cube_len, dst_cube, true, true, &mut have);
            if res.is_ok() && have && dm_bytes > 0 {
                let _ = sift_em_dm_decode(
                    bytes.as_ptr().cast::<c_char>().add(e.cube_len as usize),
                    dm_bytes,
                    e.day_mask_len == SIFT_EM_DM_WIDE_LEN,
                    dst_dm,
                );
            }
            res?;
            Ok(have)
        };
        while !heap.is_empty() {
            let s0 = heap[0];
            let best = cur[s0].k;
            let e0 = cur[s0].cur;
            sift_pg_base::pg::error::check_interrupts()?;
            advance_secheap(&mut heap, &mut cur, s0)?;
            if heap.is_empty() || em_key_cmp(&cur[heap[0]].k, &best) != Ordering::Equal {
                let cur_off = eo.len();
                let dm_bytes = read_dm_len(&cur[s0], &e0)?;
                let (flush_prev, off) = coal.push(
                    s0,
                    cur[s0].hdr.cubes_off + e0.cube_off,
                    u64::from(e0.cube_len) + u64::from(dm_bytes),
                    cur_off,
                );
                if let Some(sp) = flush_prev {
                    sift_f2a_scope_stream_range(eo.out, cur[sp.src_idx].sec, sp.src_off, sp.len)?;
                }
                eo.push(&best, off, e0.cube_len, e0.day_mask_len)?;
            } else {
                if let Some(sp) = coal.flush() {
                    sift_f2a_scope_stream_range(eo.out, cur[sp.src_idx].sec, sp.src_off, sp.len)?;
                }
                let mut acc = SiftScopeCubeAccC::default();
                let mut dm_acc: SiftEmDayMasksC = FromZeros::new_zeroed();
                let mut have = read_cube_and_dm(&cur[s0], &e0, &raw mut acc, &mut dm_acc)?;
                let merge_res = (|| -> Result<(), SiftError> {
                    while !heap.is_empty() && em_key_cmp(&cur[heap[0]].k, &best) == Ordering::Equal {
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
                        eo.emit_cube(&best, &acc, &dm_acc)?;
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
        eo.finish()
    }
}
