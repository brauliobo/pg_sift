use super::cursor::{EmSecCur, em_secheap_before};
use super::*;
use crate::cube::abi::Section;
use sift_abi::heap::{sift_down, sift_up};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;

#[inline]
fn advance_secheap(heap: &mut Vec<usize>, cur: &mut [EmSecCur<'_>], idx: usize) -> Result<(), SiftError> {
    cur[idx].next()?;
    if !cur[idx].valid {
        heap.swap_remove(0);
    }
    sift_down(heap, 0, |&a, &b| em_secheap_before(cur, a, b));
    Ok(())
}

pub unsafe fn sift_rs_f2a_em_split(
    job: &crate::cube::abi::SiftScopeMergeJobC,
    cuts: &mut [i64],
    np: u32,
    n_out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        sift_f2a_phase_visit_em_read(0);
        *n_out = 0;
        let mut largest = Section::EMPTY;
        let mut hdr = SiftScopeEntityMonthHeaderC::default();
        let mut sources = 0u32;
        let mut total = 0u64;
        for source in sift_pg_base::guard::opt_slice(job.src, job.nsrc as usize) {
            let m = &*source.meta;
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
            let dup = n > 0 && cuts[..n as usize][n as usize - 1] == e.entity_id;
            if !dup {
                cuts.as_mut_ptr().add(n as usize).write(e.entity_id);
                n += 1;
            }
        }
        *n_out = if n > 1 { n } else { 0 };
        Ok(())
    }
}

pub fn sift_rs_f2a_em_stitch(eo: &mut EmOut<'_>, sec: Section<'_>) -> Result<(), SiftError> {
    sift_f2a_phase_visit_em_read(1);
    let base = eo.len();
    let mut c = EmSecCur::new(sec);
    c.hdr = em_read_header(sec)?
        .ok_or_else(|| crate::err_of(SiftStatus::ErrInvariant, "scope merge: invalid entity-month shard"))?;
    c.load_parts()?;
    c.next()?;
    let mut end_off = 0u64;
    while c.valid {
        let (_, len) = em_record_span(sec, &c.hdr, &c.cur)?;
        end_off = end_off.max(c.cur.cube_off + len);
        eo.push(&c.k, base + c.cur.cube_off, c.cur.cube_len, c.cur.day_mask_len)?;
        c.next()?;
    }
    sift_f2a_scope_stream_range(eo.out, sec, c.hdr.cubes_off, end_off)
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
    pub(crate) budget: Option<core::ptr::NonNull<SiftScopePoolBudgetC>>,
}

struct EmRecord {
    cube: crate::cube::cube::CubeGuard,
    days: SiftEmDayMasksC,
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
        let read_record = |c: &EmSecCur<'_>, e: &SiftScopeEntityMonthEntryC| -> Result<EmRecord, SiftError> {
            let (off, len) = em_record_span(c.sec, &c.hdr, e)?;
            let bytes = c.sec.view(off, len)?;
            let (cube, masks) = bytes.split_at(e.cube_len as usize);
            let mut days = SiftEmDayMasksC::new_zeroed();
            if !masks.is_empty() && !sift_em_dm_decode(masks, e.day_mask_len == SIFT_EM_DM_WIDE_LEN, &mut days) {
                return Err(SiftError::corrupt_index("damaged entity-month day mask"));
            }
            Ok(EmRecord { cube: read_entity_cube(cube)?, days })
        };
        while !heap.is_empty() {
            let s0 = heap[0];
            let best = cur[s0].k;
            let e0 = cur[s0].cur;
            sift_pg_base::pg::error::check_interrupts()?;
            advance_secheap(&mut heap, &mut cur, s0)?;
            if heap.is_empty() || em_key_cmp(&cur[heap[0]].k, &best) != Ordering::Equal {
                let (src, len) = em_record_span(cur[s0].sec, &cur[s0].hdr, &e0)?;
                let (flush_prev, off) = coal.push(s0, src, len, eo.len());
                if let Some(sp) = flush_prev {
                    sift_f2a_scope_stream_range(eo.out, cur[sp.src_idx].sec, sp.src_off, sp.len)?;
                }
                eo.push(&best, off, e0.cube_len, e0.day_mask_len)?;
            } else {
                if let Some(sp) = coal.flush() {
                    sift_f2a_scope_stream_range(eo.out, cur[sp.src_idx].sec, sp.src_off, sp.len)?;
                }
                let mut acc = read_record(&cur[s0], &e0)?;
                while !heap.is_empty() && em_key_cmp(&cur[heap[0]].k, &best) == Ordering::Equal {
                    let sr = heap[0];
                    let next = read_record(&cur[sr], &cur[sr].cur)?;
                    em_merge_cube(&mut acc.cube.0, &next.cube.0)?;
                    sift_em_dm_merge(&mut acc.days, &next.days);
                    advance_secheap(&mut heap, &mut cur, sr)?;
                }
                eo.emit_cube(&best, &acc.cube.0, &acc.days)?;
            }
        }
        if let Some(sp) = coal.flush() {
            sift_f2a_scope_stream_range(eo.out, cur[sp.src_idx].sec, sp.src_off, sp.len)?;
        }
        eo.finish()
    }
}
