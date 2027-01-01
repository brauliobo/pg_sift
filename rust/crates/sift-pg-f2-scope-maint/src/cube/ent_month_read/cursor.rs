use super::*;
use crate::cube::abi::Section;
use crate::cube::abi::{SIFT_SLA_BINS, SIFT_SLA_FLOAT, SIFT_SLA_SUMSQ_OVF};
use crate::f2::cube::views::MetaView;
use sift_host::SiftError;

fn damaged_cube() -> SiftError {
    SiftError::corrupt_index("damaged entity-month cube")
}

pub(crate) fn cube_offset(hdr: &SiftScopeEntityMonthHeaderC, e: &SiftScopeEntityMonthEntryC) -> Result<u64, SiftError> {
    let at = hdr.cubes_off.checked_add(e.cube_off).ok_or_else(damaged_cube)?;
    if e.cube_len == 0 || at > hdr.fences_off || u64::from(e.cube_len) > hdr.fences_off - at {
        return Err(damaged_cube());
    }
    Ok(at)
}

fn em_next_entry(
    mv: MetaView<'_>,
    hdr: &SiftScopeEntityMonthHeaderC,
    at: &mut u32,
    entity_id: i64,
    include_live: bool,
    include_excl: bool,
    month_lo: i32,
    month_hi: i32,
    e: &mut SiftScopeEntityMonthEntryC,
) -> Result<bool, SiftError> {
    while *at < hdr.nentries {
        *e = mv.raw().entity_month.get().read_nth(hdr.entries_off, *at)?;
        *at += 1;
        if e.entity_id != entity_id {
            return Ok(false);
        }
        if (e.is_excl == 0 && !include_live) || (e.is_excl != 0 && !include_excl) {
            continue;
        }
        if month_lo != SIFT_SCOPE_NO_MONTH && (e.month_id < month_lo || e.month_id > month_hi) {
            continue;
        }
        return Ok(true);
    }
    Ok(false)
}

pub unsafe fn sift_rs_f2a_scope_entity_month_cube(
    m: &SiftScopeMetaC,
    entity_id: i64,
    month_lo: i32,
    month_hi: i32,
    include_live: bool,
    include_excl: bool,
    _shape: SiftScopeShapeC,
    out: *mut SiftScopeCubeAccC,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *ok_out = false;
        let mr = m;
        let mut any = false;
        let res = for_each_em_entry(mr, entity_id, include_live, include_excl, month_lo, month_hi, |hdr, e| {
            let em_sec = &mr.entity_month;
            let cube_off = cube_offset(hdr, e)?;
            let cube_len = u64::from(e.cube_len);
            let mut process_bytes = |bytes: *const c_char| -> Result<(), SiftError> {
                if any {
                    if let Some(folded_ok) = scube_fold_bytes_into(bytes, e.cube_len, &mut *out)? {
                        if !folded_ok {
                            return Err(damaged_cube());
                        }
                        em_clear_leaf_top2(out);
                        return Ok(());
                    }
                }
                let mut c = SiftScopeCubeAccC::default();
                let mut rok = false;
                sift_rs_f2a_scube_read_bytes(bytes, e.cube_len, &raw mut c, true, true, &mut rok)?;
                if !rok {
                    return Err(damaged_cube());
                }
                if !any {
                    *out = c;
                    any = true;
                } else {
                    em_merge_cube(out, &raw mut c)?;
                }
                Ok(())
            };
            if em_sec.get().memory().is_some() {
                process_bytes(em_sec.get().view(cube_off, u64::from(cube_len))?.as_ptr().cast())?;
            } else {
                let mut fallback_buf = Vec::new();
                EM_CUBE_SCRATCH.with(|cell| {
                    let mut guard = cell.try_borrow_mut();
                    let buf: &mut Vec<u8> = match guard.as_deref_mut() {
                        Ok(v) => v,
                        Err(_) => &mut fallback_buf,
                    };
                    buf.resize(e.cube_len as usize, 0);
                    em_sec.get().read_slice(cube_off, &mut buf[..cube_len as usize])?;
                    process_bytes(buf.as_ptr().cast::<c_char>())
                })?;
            }
            Ok(true)
        });
        if let Err(e) = res {
            if any {
                sift_scube_free(out);
            }
            return Err(e);
        }
        if any {
            sift_f2a_scope_meta_fit(m, &mut *out)?;
        }
        *ok_out = any;
        Ok(())
    }
}

pub(crate) unsafe fn sift_rs_f2a_em_read_cube_presence(
    m: &SiftScopeMetaC,
    hdr: &SiftScopeEntityMonthHeaderC,
    e: &SiftScopeEntityMonthEntryC,
    meas_mask: SiftMeasMaskC,
    require_rows: bool,
    any_io: &mut bool,
    present_io: *mut SiftMeasMaskC,
    skip_io: *mut SiftMeasMaskC,
) -> Result<(), SiftError> {
    unsafe {
        let (mr, hr, er) = (m, &*hdr, &*e);
        let mut cbuf = [0u8; 4096];
        let (sec, at, len) = (mr.entity_month.get(), cube_offset(hr, er)?, er.cube_len as usize);
        let view;
        let bytes = if sec.memory().is_none() && len <= cbuf.len() {
            sec.read_into(at, &mut cbuf[..len])?;
            &cbuf[..len]
        } else {
            view = sec.view(at, len as u64)?;
            &*view
        };
        let mut row_count = 0u64;
        let mut nnull = [0u64; SIFT_SCOPE_MEAS_CAP as usize];
        let mut zflags = [0u16; SIFT_SCOPE_MEAS_CAP as usize];
        let mut nmeas = 0u16;
        let mut ok = false;
        let st = sift_rs_f2a_scube_read_leaf_nn(
            bytes.as_ptr().cast(),
            er.cube_len,
            meas_mask,
            &mut row_count,
            &mut nnull,
            &mut zflags,
            &mut nmeas,
            &mut ok,
        );
        st?;
        if !ok {
            return Err(damaged_cube());
        }
        if !require_rows || row_count > 0 {
            let mut mm = meas_mask;
            *any_io = true;
            let (pr, sk) = (&mut *present_io, &mut *skip_io);
            for att in 0..u32::from(nmeas) {
                if !mm_any(mm) {
                    break;
                }
                if !mm_test(mm, att) {
                    continue;
                }
                mm_clear(&mut mm, att);
                let flags = zflags[att as usize];
                if flags & !(SIFT_SLA_FLOAT | SIFT_SLA_BINS | SIFT_SLA_SUMSQ_OVF | SIFT_SLA_SKIP) != 0 {
                    return Err(damaged_cube());
                }
                if (flags & SIFT_SLA_SKIP) != 0 {
                    mm_set(sk, att);
                } else if row_count > nnull[att as usize] {
                    mm_set(pr, att);
                }
            }
            if mm_any(mm) {
                *sk = mm_or(*sk, mm);
            }
        }
        Ok(())
    }
}

pub unsafe fn sift_em_presence_done(
    present: SiftMeasMaskC,
    meas_mask: SiftMeasMaskC,
    grp_masks: *const SiftMeasMaskC,
    ngrps: i32,
) -> bool {
    if ngrps > 0 && !grp_masks.is_null() {
        for &gm in unsafe { sift_pg_base::guard::opt_slice(grp_masks, ngrps.max(0) as usize) } {
            if !mm_any(mm_and(present, gm)) {
                return false;
            }
        }
        return true;
    }
    mm_any(meas_mask) && mm_eq(mm_and(present, meas_mask), meas_mask)
}

fn for_each_em_entry(
    mr: &SiftScopeMetaC,
    entity_id: i64,
    include_live: bool,
    include_excl: bool,
    month_lo: i32,
    month_hi: i32,
    mut on_entry: impl FnMut(&SiftScopeEntityMonthHeaderC, &SiftScopeEntityMonthEntryC) -> Result<bool, SiftError>,
) -> Result<(), SiftError> {
    let Some((hdr, mut at)) = em_seek(mr, entity_id)? else {
        return Ok(());
    };
    let mut e = SiftScopeEntityMonthEntryC::default();
    loop {
        let found = em_next_entry(
            MetaView::new(mr),
            &hdr,
            &mut at,
            entity_id,
            include_live,
            include_excl,
            month_lo,
            month_hi,
            &mut e,
        )?;
        if !found || !on_entry(&hdr, &e)? {
            break;
        }
    }
    Ok(())
}

pub unsafe fn sift_rs_f2a_scope_entity_month_presence(
    m: &SiftScopeMetaC,
    entity_id: i64,
    month_lo: i32,
    month_hi: i32,
    include_live: bool,
    include_excl: bool,
    meas_mask: SiftMeasMaskC,
    grp_masks: &[SiftMeasMaskC],
    present_mask_out: *mut SiftMeasMaskC,
    skip_mask_out: *mut SiftMeasMaskC,
    any_out: &mut bool,
) -> Result<(), SiftError> {
    let ngrps = grp_masks.len() as i32;
    unsafe {
        *present_mask_out = mm_zero();
        *skip_mask_out = mm_zero();
        *any_out = false;
        let mr = m;
        let mut present = mm_zero();
        let mut skip = mm_zero();
        let mut any = false;
        for_each_em_entry(mr, entity_id, include_live, include_excl, month_lo, month_hi, |hdr, e| {
            sift_rs_f2a_em_read_cube_presence(m, hdr, e, meas_mask, false, &mut any, &mut present, &mut skip)?;
            Ok(!mm_any(mm_and(skip, meas_mask))
                && !sift_em_presence_done(present, meas_mask, grp_masks.as_ptr(), ngrps))
        })?;
        *present_mask_out = present;
        *skip_mask_out = skip;
        *any_out = any;
        Ok(())
    }
}

pub unsafe fn sift_rs_f2a_scope_entity_months(
    m: &SiftScopeMetaC,
    entity_id: i64,
    include_live: bool,
    include_excl: bool,
    months: *mut i32,
    max: u32,
    n_out: &mut u32,
) -> Result<(), SiftError> {
    unsafe {
        *n_out = 0;
        let mut n = 0u32;
        let mut last_month = SIFT_SCOPE_NO_MONTH;
        for_each_em_entry(
            m,
            entity_id,
            include_live,
            include_excl,
            SIFT_SCOPE_NO_MONTH,
            SIFT_SCOPE_NO_MONTH,
            |_, e| {
                if e.month_id != SIFT_SCOPE_NO_MONTH && (n == 0 || last_month != e.month_id) {
                    if n < max {
                        months.add(n as usize).write(e.month_id);
                    }
                    last_month = e.month_id;
                    n += 1;
                }
                Ok(true)
            },
        )?;
        *n_out = n;
        Ok(())
    }
}

/* ---- Streaming k-way section cursor, split, stitch, and merge ---- */
pub(super) struct EmSecCur<'a> {
    pub(super) sec: Section<'a>,
    pub(super) hdr: SiftScopeEntityMonthHeaderC,
    pub(super) pos: u32,
    pub(super) buf_at: usize,
    pub(super) buf_n: usize,
    pub(super) buf: [SiftScopeEntityMonthEntryC; EM_SEC_BATCH],
    pub(super) drop_ents: &'a [i64],
    pub(super) drop_pos: usize,
    pub(super) drop_parts: &'a [u64],
    pub(super) part_ids: Vec<u64>,
    pub(super) k: EmKeyC,
    pub(super) cur: SiftScopeEntityMonthEntryC,
    pub(super) valid: bool,
}

impl<'a> EmSecCur<'a> {
    pub(super) fn new(sec: Section<'a>) -> Self {
        Self {
            sec,
            hdr: SiftScopeEntityMonthHeaderC::default(),
            pos: 0,
            buf_at: 0,
            buf_n: 0,
            buf: [SiftScopeEntityMonthEntryC::default(); EM_SEC_BATCH],
            drop_ents: &[],
            drop_pos: 0,
            drop_parts: &[],
            part_ids: Vec::new(),
            k: EmKeyC::default(),
            cur: SiftScopeEntityMonthEntryC::default(),
            valid: false,
        }
    }

    pub(super) unsafe fn load_parts(&mut self) -> Result<(), SiftError> {
        if self.hdr.npart_ids > 0 {
            let off =
                self.hdr.entries_off + u64::from(self.hdr.nentries) * (size_of::<SiftScopeEntityMonthEntryC>() as u64);
            self.part_ids.resize(self.hdr.npart_ids as usize, 0);
            {
                self.sec.read_slice(off, &mut self.part_ids[..self.hdr.npart_ids as usize])?;
            }
        }
        Ok(())
    }

    fn dropped(&mut self, pid: u64) -> bool {
        if self.drop_ents.is_empty() && self.drop_parts.is_empty() {
            return false;
        }
        let ents = self.drop_ents;
        while ents.get(self.drop_pos).is_some_and(|&ent| ent < self.cur.entity_id) {
            self.drop_pos += 1;
        }
        (ents.is_empty() || ents.get(self.drop_pos) == Some(&self.cur.entity_id))
            && (self.drop_parts.is_empty() || pid != 0 && self.drop_parts.binary_search(&pid).is_ok())
    }

    pub(super) unsafe fn next(&mut self) -> Result<(), SiftError> {
        self.valid = false;
        let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
        while self.pos < self.hdr.nentries {
            if self.buf_at >= self.buf_n {
                let take = (EM_SEC_BATCH as u32).min(self.hdr.nentries - self.pos);
                self.sec
                    .read_slice(self.hdr.entries_off + u64::from(self.pos) * esz, &mut self.buf[..take as usize])?;
                self.buf_at = 0;
                self.buf_n = take as usize;
            }
            self.cur = self.buf[self.buf_at];
            self.buf_at += 1;
            self.pos += 1;
            let pid = if self.cur.part_slot > 0 && (self.cur.part_slot as usize) <= self.part_ids.len() {
                self.part_ids[(self.cur.part_slot - 1) as usize]
            } else {
                0
            };
            if self.dropped(pid) {
                continue;
            }
            self.k = EmKeyC {
                entity_id: self.cur.entity_id,
                part_id: pid,
                month_id: self.cur.month_id,
                is_excl: self.cur.is_excl,
                pad: [0; 3],
            };
            self.valid = true;
            return Ok(());
        }
        Ok(())
    }
}

#[inline]
pub(super) fn em_secheap_before(cur: &[EmSecCur<'_>], a: usize, b: usize) -> bool {
    em_key_cmp(&cur[a].k, &cur[b].k) == Ordering::Less
}
