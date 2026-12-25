use super::*;

#[allow(clippy::too_many_arguments)]
unsafe fn em_next_entry(
    m: &SiftScopeMetaC,
    hdr: &SiftScopeEntityMonthHeaderC,
    at: &mut u32,
    entity_id: i64,
    include_live: bool,
    include_excl: bool,
    month_lo: i32,
    month_hi: i32,
    e: &mut SiftScopeEntityMonthEntryC,
    found_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *found_out = false;
    let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
    while *at < hdr.nentries {
        // SAFETY: reads entry `*at`.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(&m.entity_month).cast::<c_void>(),
                hdr.entries_off + u64::from(*at) * esz,
                esz,
                ptr::from_mut(e).cast::<c_void>(),
                err,
            )
        });
        *at += 1;
        if e.entity_id != entity_id {
            return SiftStatus::Ok;
        }
        if (e.is_excl == 0 && !include_live) || (e.is_excl != 0 && !include_excl) {
            continue;
        }
        if month_lo != SIFT_SCOPE_NO_MONTH && (e.month_id < month_lo || e.month_id > month_hi) {
            continue;
        }
        *found_out = true;
        return SiftStatus::Ok;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_entity_month_cube`.
///
/// # Safety
/// `m`, `out`, and `ok_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_entity_month_cube(
    m: *const SiftScopeMetaC,
    entity_id: i64,
    month_lo: i32,
    month_hi: i32,
    include_live: bool,
    include_excl: bool,
    _shape: SiftScopeShapeC,
    out: *mut SiftScopeCubeAccC,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` and `ok_out` are valid.
    let mr = unsafe {
        *ok_out = false;
        &*m
    };
    let mut any = false;
    // SAFETY: iterates matching entity-month entries and merges decoded cubes.
    let st = unsafe {
        for_each_em_entry(
            mr,
            entity_id,
            include_live,
            include_excl,
            month_lo,
            month_hi,
            err,
            |hdr, e| {
                if !bytes_fit(
                    &mr.entity_month,
                    hdr.cubes_off + e.cube_off,
                    u64::from(e.cube_len),
                ) {
                    return Ok(true);
                }
                let (owned, bytes) = crate::f2a_cube_ffi::bytes_view(
                    ptr::from_ref(&mr.entity_month).cast::<c_void>(),
                    hdr.cubes_off + e.cube_off,
                    u64::from(e.cube_len),
                    err,
                )?;
                let mut c = MaybeUninit::<SiftScopeCubeAccC>::zeroed();
                let mut rok = false;
                let st = sift_rs_f2a_scube_read_bytes(
                    bytes,
                    e.cube_len,
                    c.as_mut_ptr(),
                    true,
                    true,
                    &mut rok,
                    err,
                );
                pfree(owned.cast::<c_void>());
                if !st.is_ok() {
                    return Err(st);
                }
                if rok {
                    if !any {
                        *out = c.assume_init();
                        any = true;
                    } else {
                        let st = em_merge_cube(out, c.as_mut_ptr(), err);
                        if !st.is_ok() {
                            return Err(st);
                        }
                    }
                }
                Ok(true)
            },
        )
    };
    if !st.is_ok() {
        if any {
            // SAFETY: frees partially merged cube.
            unsafe { sift_scube_free(out) };
        }
        return st;
    }
    if any {
        // SAFETY: fits cube to metadata.
        crate::try_status!(unsafe { sift_f2a_scope_meta_fit(m, out, err) });
    }
    // SAFETY: `ok_out` is valid.
    unsafe { *ok_out = any };
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_em_read_cube_presence`.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_em_read_cube_presence(
    m: *const SiftScopeMetaC,
    hdr: *const SiftScopeEntityMonthHeaderC,
    e: *const SiftScopeEntityMonthEntryC,
    meas_mask: SiftMeasMaskC,
    require_rows: bool,
    any_io: *mut bool,
    present_io: *mut SiftMeasMaskC,
    skip_io: *mut SiftMeasMaskC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m`, `hdr`, `e` are valid.
    let (mr, hr, er) = unsafe { (&*m, &*hdr, &*e) };
    if !bytes_fit(
        &mr.entity_month,
        hr.cubes_off + er.cube_off,
        u64::from(er.cube_len),
    ) {
        return SiftStatus::Ok;
    }
    let mut cbuf = [0u8; 4096];
    let mut owned: *mut c_char = ptr::null_mut();
    let bytes: *const c_char = if !mr.entity_month.p.is_null() {
        // SAFETY: `bytes_fit` verified offset + length <= section length.
        unsafe { mr.entity_month.p.add((hr.cubes_off + er.cube_off) as usize) }
    } else if (er.cube_len as usize) <= cbuf.len() {
        // SAFETY: reads small cube into stack buffer.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                ptr::from_ref(&mr.entity_month).cast::<c_void>(),
                hr.cubes_off + er.cube_off,
                u64::from(er.cube_len),
                cbuf.as_mut_ptr().cast::<c_void>(),
                err,
            )
        });
        cbuf.as_ptr().cast::<c_char>()
    } else {
        let mut p: *const c_char = ptr::null();
        // SAFETY: views larger cube via `sift_scope_bytes_view`.
        crate::try_status!(unsafe {
            sift_f2a_bytes_view(
                ptr::from_ref(&mr.entity_month).cast::<c_void>(),
                hr.cubes_off + er.cube_off,
                u64::from(er.cube_len),
                &mut owned,
                &mut p,
                err,
            )
        });
        p
    };

    let mut row_count = 0u64;
    let mut nnull = [0u64; SIFT_SCOPE_MEAS_CAP as usize];
    let mut zflags = [0u16; SIFT_SCOPE_MEAS_CAP as usize];
    let mut nmeas = 0u16;
    let mut ok = false;
    // SAFETY: reads leaf null counts and flags.
    let st = unsafe {
        sift_rs_f2a_scube_read_leaf_nn(
            bytes,
            er.cube_len,
            meas_mask,
            &mut row_count,
            nnull.as_mut_ptr(),
            zflags.as_mut_ptr(),
            &mut nmeas,
            &mut ok,
            err,
        )
    };
    // SAFETY: frees temporary view copy if any.
    unsafe { pfree(owned.cast::<c_void>()) };
    crate::try_status!(st);
    if ok && (!require_rows || row_count > 0) {
        let mut mm = meas_mask;
        // SAFETY: updates caller output flags.
        let (pr, sk) = unsafe {
            *any_io = true;
            (&mut *present_io, &mut *skip_io)
        };
        for att in 0..u32::from(nmeas) {
            if !mm_any(mm) {
                break;
            }
            if !mm_test(mm, att) {
                continue;
            }
            mm_clear(&mut mm, att);
            if (zflags[att as usize] & SIFT_SLA_SKIP) != 0 {
                mm_set(sk, att);
            } else if row_count > nnull[att as usize] {
                mm_set(pr, att);
            }
        }
        if mm_any(mm) {
            *sk = mm_or(*sk, mm);
        }
    }
    SiftStatus::Ok
}

/// C-ABI export for `sift_em_presence_done`.
///
/// # Safety
/// `grp_masks` must be valid for `ngrps` entries when `ngrps > 0` and non-null.
pub unsafe extern "C" fn sift_em_presence_done(
    present: SiftMeasMaskC,
    meas_mask: SiftMeasMaskC,
    grp_masks: *const SiftMeasMaskC,
    ngrps: i32,
) -> bool {
    if ngrps > 0 && !grp_masks.is_null() {
        for g in 0..(ngrps as usize) {
            // SAFETY: `g < ngrps`.
            let gm = unsafe { *grp_masks.add(g) };
            if !mm_any(mm_and(present, gm)) {
                return false;
            }
        }
        return true;
    }
    mm_any(meas_mask) && mm_eq(mm_and(present, meas_mask), meas_mask)
}

#[allow(clippy::too_many_arguments)]
unsafe fn for_each_em_entry(
    mr: &SiftScopeMetaC,
    entity_id: i64,
    include_live: bool,
    include_excl: bool,
    month_lo: i32,
    month_hi: i32,
    err: *mut SiftErrBuf,
    mut on_entry: impl FnMut(
        &SiftScopeEntityMonthHeaderC,
        &SiftScopeEntityMonthEntryC,
    ) -> Result<bool, SiftStatus>,
) -> SiftStatus {
    let mut hdr = SiftScopeEntityMonthHeaderC::default();
    let mut hok = false;
    // SAFETY: opens entity_month header.
    let st = unsafe { sift_rs_f2a_em_open_sec_hdr(&mr.entity_month, &mut hdr, &mut hok, err) };
    if !st.is_ok() || !hok {
        return st;
    }
    let mut at = 0u32;
    // SAFETY: seeks to first entry for `entity_id`.
    crate::try_status!(unsafe {
        sift_rs_f2a_em_find_entity(&mr.entity_month, &hdr, entity_id, &mut at, err)
    });
    let mut e = SiftScopeEntityMonthEntryC::default();
    loop {
        let mut found = false;
        // SAFETY: reads next matching entry.
        crate::try_status!(unsafe {
            em_next_entry(
                mr,
                &hdr,
                &mut at,
                entity_id,
                include_live,
                include_excl,
                month_lo,
                month_hi,
                &mut e,
                &mut found,
                err,
            )
        });
        if !found {
            break;
        }
        match on_entry(&hdr, &e) {
            Ok(true) => {}
            Ok(false) => break,
            Err(st) => return st,
        }
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_entity_month_presence`.
///
/// # Safety
/// `m`, `present_mask_out`, `skip_mask_out`, and `any_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_entity_month_presence(
    m: *const SiftScopeMetaC,
    entity_id: i64,
    month_lo: i32,
    month_hi: i32,
    include_live: bool,
    include_excl: bool,
    meas_mask: SiftMeasMaskC,
    grp_masks: *const SiftMeasMaskC,
    ngrps: i32,
    present_mask_out: *mut SiftMeasMaskC,
    skip_mask_out: *mut SiftMeasMaskC,
    any_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes outputs and borrows `m`.
    let mr = unsafe {
        *present_mask_out = mm_zero();
        *skip_mask_out = mm_zero();
        *any_out = false;
        &*m
    };
    let mut present = mm_zero();
    let mut skip = mm_zero();
    let mut any = false;
    // SAFETY: scans matching entries for presence.
    let st = unsafe {
        for_each_em_entry(
            mr,
            entity_id,
            include_live,
            include_excl,
            month_lo,
            month_hi,
            err,
            |hdr, e| {
                let st = sift_rs_f2a_em_read_cube_presence(
                    m,
                    hdr,
                    e,
                    meas_mask,
                    false,
                    &mut any,
                    &mut present,
                    &mut skip,
                    err,
                );
                if !st.is_ok() {
                    return Err(st);
                }
                if mm_any(mm_and(skip, meas_mask))
                    || sift_em_presence_done(present, meas_mask, grp_masks, ngrps)
                {
                    return Ok(false);
                }
                Ok(true)
            },
        )
    };
    crate::try_status!(st);
    // SAFETY: writes outputs.
    unsafe {
        *present_mask_out = present;
        *skip_mask_out = skip;
        *any_out = any;
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_scope_entity_months`.
///
/// # Safety
/// `m`, `months` (for `max`), and `n_out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_scope_entity_months(
    m: *const SiftScopeMetaC,
    entity_id: i64,
    include_live: bool,
    include_excl: bool,
    months: *mut i32,
    max: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: initializes `*n_out` and borrows `m`.
    let mr = unsafe {
        *n_out = 0;
        &*m
    };
    let mut n = 0u32;
    let mut last_month = SIFT_SCOPE_NO_MONTH;
    // SAFETY: collects distinct months for `entity_id`.
    let st = unsafe {
        for_each_em_entry(
            mr,
            entity_id,
            include_live,
            include_excl,
            SIFT_SCOPE_NO_MONTH,
            SIFT_SCOPE_NO_MONTH,
            err,
            |_, e| {
                if e.month_id != SIFT_SCOPE_NO_MONTH && (n == 0 || last_month != e.month_id) {
                    if n < max {
                        *months.add(n as usize) = e.month_id;
                    }
                    last_month = e.month_id;
                    n += 1;
                }
                Ok(true)
            },
        )
    };
    crate::try_status!(st);
    // SAFETY: `n_out` is valid.
    unsafe { *n_out = n };
    SiftStatus::Ok
}

/* ---- Streaming k-way section cursor, split, stitch, and merge ---- */

pub(super) struct EmSecCur {
    pub(super) sec: *const SiftScopeSectionC,
    pub(super) hdr: SiftScopeEntityMonthHeaderC,
    pub(super) pos: u32,
    pub(super) buf_at: usize,
    pub(super) buf_n: usize,
    pub(super) buf: [SiftScopeEntityMonthEntryC; EM_SEC_BATCH],
    pub(super) drop_ents: *const i64,
    pub(super) ndrop: u32,
    pub(super) drop_pos: u32,
    pub(super) drop_parts: *const u64,
    pub(super) ndrop_parts: u32,
    pub(super) part_ids: Vec<u64>,
    pub(super) k: EmKeyC,
    pub(super) cur: SiftScopeEntityMonthEntryC,
    pub(super) valid: bool,
}

impl EmSecCur {
    pub(super) fn new(sec: *const SiftScopeSectionC) -> Self {
        Self {
            sec,
            hdr: SiftScopeEntityMonthHeaderC::default(),
            pos: 0,
            buf_at: 0,
            buf_n: 0,
            buf: [SiftScopeEntityMonthEntryC::default(); EM_SEC_BATCH],
            drop_ents: ptr::null(),
            ndrop: 0,
            drop_pos: 0,
            drop_parts: ptr::null(),
            ndrop_parts: 0,
            part_ids: Vec::new(),
            k: EmKeyC::default(),
            cur: SiftScopeEntityMonthEntryC::default(),
            valid: false,
        }
    }

    pub(super) unsafe fn load_parts(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        if self.hdr.npart_ids > 0 {
            let off = self.hdr.entries_off
                + u64::from(self.hdr.nentries) * (size_of::<SiftScopeEntityMonthEntryC>() as u64);
            self.part_ids.resize(self.hdr.npart_ids as usize, 0);
            // SAFETY: reads `part_ids` table.
            return unsafe {
                sift_f2a_bytes_read(
                    self.sec.cast::<c_void>(),
                    off,
                    u64::from(self.hdr.npart_ids) * (size_of::<u64>() as u64),
                    self.part_ids.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            };
        }
        SiftStatus::Ok
    }

    pub(super) unsafe fn next(&mut self, err: *mut SiftErrBuf) -> SiftStatus {
        self.valid = false;
        let esz = size_of::<SiftScopeEntityMonthEntryC>() as u64;
        while self.pos < self.hdr.nentries {
            if self.buf_at >= self.buf_n {
                let take = (EM_SEC_BATCH as u32).min(self.hdr.nentries - self.pos);
                // SAFETY: reads batch of entries.
                crate::try_status!(unsafe {
                    sift_f2a_bytes_read(
                        self.sec.cast::<c_void>(),
                        self.hdr.entries_off + u64::from(self.pos) * esz,
                        u64::from(take) * esz,
                        self.buf.as_mut_ptr().cast::<c_void>(),
                        err,
                    )
                });
                self.buf_at = 0;
                self.buf_n = take as usize;
            }
            self.cur = self.buf[self.buf_at];
            self.buf_at += 1;
            self.pos += 1;
            let pid =
                if self.cur.part_slot > 0 && (self.cur.part_slot as usize) <= self.part_ids.len() {
                    self.part_ids[(self.cur.part_slot - 1) as usize]
                } else {
                    0
                };
            if !self.drop_parts.is_null() && self.ndrop_parts > 0 {
                // SAFETY: `drop_parts` is sorted with `ndrop_parts` entries.
                let dp = unsafe {
                    core::slice::from_raw_parts(self.drop_parts, self.ndrop_parts as usize)
                };
                let part_hit = pid != 0 && dp.binary_search(&pid).is_ok();
                if self.drop_ents.is_null() {
                    if part_hit {
                        continue;
                    }
                } else {
                    while self.drop_pos < self.ndrop {
                        // SAFETY: `drop_pos < ndrop`.
                        let de = unsafe { *self.drop_ents.add(self.drop_pos as usize) };
                        if de < self.cur.entity_id {
                            self.drop_pos += 1;
                        } else {
                            break;
                        }
                    }
                    if part_hit && self.drop_pos < self.ndrop {
                        // SAFETY: `drop_pos < ndrop`.
                        if unsafe { *self.drop_ents.add(self.drop_pos as usize) }
                            == self.cur.entity_id
                        {
                            continue;
                        }
                    }
                }
            } else if !self.drop_ents.is_null() {
                while self.drop_pos < self.ndrop {
                    // SAFETY: `drop_pos < ndrop`.
                    let de = unsafe { *self.drop_ents.add(self.drop_pos as usize) };
                    if de < self.cur.entity_id {
                        self.drop_pos += 1;
                    } else {
                        break;
                    }
                }
                if self.drop_pos < self.ndrop {
                    // SAFETY: `drop_pos < ndrop`.
                    if unsafe { *self.drop_ents.add(self.drop_pos as usize) } == self.cur.entity_id
                    {
                        continue;
                    }
                }
            }
            self.k = EmKeyC {
                entity_id: self.cur.entity_id,
                part_id: pid,
                month_id: self.cur.month_id,
                is_excl: self.cur.is_excl,
                pad: [0; 3],
            };
            self.valid = true;
            return SiftStatus::Ok;
        }
        SiftStatus::Ok
    }
}

#[inline]
fn em_secheap_before(cur: &[EmSecCur], a: usize, b: usize) -> bool {
    em_key_cmp(&cur[a].k, &cur[b].k) == Ordering::Less
}

pub(super) fn em_secheap_push(heap: &mut Vec<usize>, val: usize, cur: &[EmSecCur]) {
    let mut i = heap.len();
    heap.push(val);
    while i > 0 {
        let p = (i - 1) / 2;
        if em_secheap_before(cur, heap[i], heap[p]) {
            heap.swap(i, p);
            i = p;
        } else {
            break;
        }
    }
}

pub(super) fn em_secheap_sift_down(heap: &mut [usize], mut i: usize, cur: &[EmSecCur]) {
    let n = heap.len();
    loop {
        let l = 2 * i + 1;
        if l >= n {
            break;
        }
        let r = l + 1;
        let mut best = l;
        if r < n && em_secheap_before(cur, heap[r], heap[l]) {
            best = r;
        }
        if em_secheap_before(cur, heap[best], heap[i]) {
            heap.swap(i, best);
            i = best;
        } else {
            break;
        }
    }
}
