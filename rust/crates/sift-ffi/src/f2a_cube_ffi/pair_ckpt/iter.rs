use super::*;

/// FFI entrypoint for `sift_pck2_lookup`.
///
/// # Safety
/// `s`, `keys` (for `max`), and `n_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_lookup(
    s: *const SiftScopeSectionC,
    member: i64,
    keys: *mut i64,
    max: u32,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and initializes `*n_out`.
    unsafe {
        sift_f2a_phase_visit_pck2(4);
        *n_out = 0;
    }
    let mut h = SiftPairCkptV2HdrC::default();
    let mut hok = false;
    // SAFETY: reads header.
    let st = unsafe { sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut hok, err) };
    if !st.is_ok() || !hok || h.nblocks == 0 {
        return st;
    }
    let mut bidx = 0u64;
    let mut blk = SiftPairBlockV2C::default();
    let mut found = false;
    // SAFETY: finds candidate block.
    let st =
        unsafe { sift_rs_f2a_pck2_find_block(s, &h, member, &mut bidx, &mut blk, &mut found, err) };
    if !st.is_ok() || !found {
        return st;
    }
    // SAFETY: views section bytes.
    let (owned, raw) = match unsafe {
        crate::f2a_cube_ffi::bytes_view(
            s.cast::<c_void>(),
            h.data_off + blk.data_off,
            u64::from(blk.data_len),
            err,
        )
    } {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut cur = WireCurC::from_raw(raw, blk.data_len as usize);
    let mut cur_mem = blk.first_member;
    let singleton = (blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
    let has_mult = (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
    for i in 0..blk.nmembers {
        if cur.bad {
            break;
        }
        if i > 0 {
            cur_mem = (cur_mem as u64).wrapping_add(cur.get_var()) as i64;
        }
        let nd = if singleton { 1 } else { cur.get_var() };
        if cur_mem == member {
            let mut total = 0u64;
            let mut k = 0i64;
            for j in 0..nd {
                if cur.bad {
                    break;
                }
                k = if j == 0 {
                    wire_unzig(cur.get_var())
                } else {
                    (k as u64).wrapping_add(cur.get_var()) as i64
                };
                let mult = if has_mult { cur.get_var() + 1 } else { 1 };
                for _ in 0..mult {
                    if total < u64::from(max) {
                        // SAFETY: `total < max`.
                        unsafe { *keys.add(total as usize) = k };
                    }
                    total += 1;
                }
            }
            // SAFETY: frees view copy and stores output count.
            unsafe {
                pfree(owned.cast::<c_void>());
                *n_out = total.min(u64::from(u32::MAX)) as u32;
            }
            return SiftStatus::Ok;
        }
        if cur_mem > member {
            break;
        }
        for _ in 0..nd {
            if cur.bad {
                break;
            }
            let _ = cur.get_var();
            if has_mult {
                let _ = cur.get_var();
            }
        }
    }
    // SAFETY: frees view copy.
    unsafe { pfree(owned.cast::<c_void>()) };
    SiftStatus::Ok
}

/* ---- Streaming Iterators (Pck2Iter, SpmIter, RouteIter) ---- */

struct Pck2IterState {
    s: *const SiftScopeSectionC,
    h: SiftPairCkptV2HdrC,
    blk_idx: u64,
    blk: SiftPairBlockV2C,
    buf: Vec<u8>,
    cur_off: usize,
    cur_bad: bool,
    mem_idx: u16,
    cur_mem: i64,
    keys_rem: u64,
    key_idx: u64,
    prev_key: i64,
}

impl Pck2IterState {
    unsafe fn fetch_block(&mut self, idx: u64, err: *mut SiftErrBuf) -> SiftStatus {
        // SAFETY: records phase visit.
        unsafe { sift_f2a_phase_visit_pck2(5) };
        // SAFETY: reads block descriptor.
        crate::try_status!(unsafe { pck2_read_block(self.s, &self.h, idx, &mut self.blk, err) });
        let dlen = self.blk.data_len as usize;
        self.buf.resize(dlen, 0);
        if dlen > 0 {
            // SAFETY: reads block bytes.
            crate::try_status!(unsafe {
                sift_f2a_bytes_read(
                    self.s.cast::<c_void>(),
                    self.h.data_off + self.blk.data_off,
                    dlen as u64,
                    self.buf.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            });
        }
        self.cur_off = 0;
        self.cur_bad = false;
        SiftStatus::Ok
    }

    fn cur(&self) -> WireCurC {
        let mut c = WireCurC::from_raw(
            self.buf
                .as_ptr()
                .wrapping_add(self.cur_off)
                .cast::<c_char>(),
            self.buf.len().saturating_sub(self.cur_off),
        );
        c.bad = self.cur_bad;
        c
    }

    fn save_cur(&mut self, c: &WireCurC) {
        self.cur_off = (c.p as usize).saturating_sub(self.buf.as_ptr() as usize);
        self.cur_bad = c.bad;
    }
}

/// FFI callback for `Pck2Iter.next`.
///
/// # Safety
/// `arg`, `out`, and `has_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_iter_next(
    arg: *mut c_void,
    out: *mut SiftPairRunC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, borrows state, initializes `*has_out`.
    let it = unsafe {
        sift_f2a_phase_visit_pck2(6);
        *has_out = false;
        &mut *arg.cast::<Pck2IterState>()
    };
    loop {
        if it.keys_rem > 0 {
            let mut c = it.cur();
            let k = if it.key_idx == 0 {
                wire_unzig(c.get_var())
            } else {
                (it.prev_key as u64).wrapping_add(c.get_var()) as i64
            };
            let mult = if (it.blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0 {
                c.get_var() + 1
            } else {
                1
            };
            it.save_cur(&c);
            if it.cur_bad {
                return SiftStatus::Ok;
            }
            it.prev_key = k;
            it.key_idx += 1;
            it.keys_rem -= 1;
            // SAFETY: writes output run.
            unsafe {
                *out = SiftPairRunC {
                    member: it.cur_mem,
                    key: k,
                    mult,
                };
                *has_out = true;
            }
            return SiftStatus::Ok;
        }
        if it.mem_idx >= it.blk.nmembers {
            if it.blk_idx >= it.h.nblocks {
                return SiftStatus::Ok;
            }
            let bidx = it.blk_idx;
            it.blk_idx += 1;
            // SAFETY: fetches next block.
            crate::try_status!(unsafe { it.fetch_block(bidx, err) });
            it.mem_idx = 0;
            it.cur_mem = it.blk.first_member;
            it.keys_rem = 0;
            it.key_idx = 0;
        }
        let mut c = it.cur();
        if it.mem_idx > 0 {
            it.cur_mem = (it.cur_mem as u64).wrapping_add(c.get_var()) as i64;
        }
        it.keys_rem = if (it.blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0 {
            1
        } else {
            c.get_var()
        };
        it.save_cur(&c);
        it.key_idx = 0;
        it.mem_idx += 1;
        if it.cur_bad {
            return SiftStatus::Ok;
        }
    }
}

/// FFI callback for `Pck2Iter.close`.
///
/// # Safety
/// `arg` must be a `Box<Pck2IterState>` pointer.
pub unsafe extern "C" fn sift_rs_f2a_pck2_iter_close(arg: *mut c_void) {
    // SAFETY: records phase visit and drops boxed state.
    unsafe {
        sift_f2a_phase_visit_pck2(7);
        drop(Box::from_raw(arg.cast::<Pck2IterState>()));
    }
}

unsafe fn pck2_iter_open_opt(
    s: *const SiftScopeSectionC,
    start_member: Option<i64>,
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, zeroes `*out`, and reads header.
    let Some(h) = (match unsafe { pck2_begin_open(s, 8, out, err) } {
        Ok(v) => v,
        Err(st) => return st,
    }) else {
        return SiftStatus::Ok;
    };
    let mut st_box = Box::new(Pck2IterState {
        s,
        h,
        blk_idx: 0,
        blk: SiftPairBlockV2C::default(),
        buf: Vec::new(),
        cur_off: 0,
        cur_bad: false,
        mem_idx: 0,
        cur_mem: 0,
        keys_rem: 0,
        key_idx: 0,
        prev_key: 0,
    });
    if let Some(start_member) = start_member
        && st_box.h.nblocks > 0
    {
        let mut bidx = 0u64;
        let mut found = false;
        // SAFETY: locates starting block.
        crate::try_status!(unsafe {
            sift_rs_f2a_pck2_find_block(
                s,
                &st_box.h,
                start_member,
                &mut bidx,
                ptr::null_mut(),
                &mut found,
                err,
            )
        });
        if found {
            st_box.blk_idx = bidx + 1;
            // SAFETY: fetches starting block.
            crate::try_status!(unsafe { st_box.fetch_block(bidx, err) });
            st_box.cur_mem = st_box.blk.first_member;
            let singleton = (st_box.blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
            let has_mult = (st_box.blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
            let mut c = st_box.cur();
            while st_box.mem_idx < st_box.blk.nmembers && !c.bad {
                if st_box.mem_idx > 0 {
                    st_box.cur_mem = (st_box.cur_mem as u64).wrapping_add(c.get_var()) as i64;
                }
                let nd = if singleton { 1 } else { c.get_var() };
                st_box.mem_idx += 1;
                if st_box.cur_mem >= start_member {
                    st_box.keys_rem = nd;
                    break;
                }
                for _ in 0..nd {
                    if c.bad {
                        break;
                    }
                    let _ = c.get_var();
                    if has_mult {
                        let _ = c.get_var();
                    }
                }
            }
            st_box.save_cur(&c);
        }
    }
    let raw = Box::into_raw(st_box).cast::<c_void>();
    // SAFETY: wraps state in `SiftPairIter` struct in C.
    let st = unsafe { sift_f2a_pck2_make_iter(raw, out, err) };
    if !st.is_ok() {
        // SAFETY: drops leaked box on OOM.
        unsafe { drop(Box::from_raw(raw.cast::<Pck2IterState>())) };
    }
    st
}

/// FFI entrypoint for `sift_pck2_iter_open`.
///
/// # Safety
/// `s` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_iter_open(
    s: *const SiftScopeSectionC,
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `s`, `out`, and `err` are valid.
    unsafe { pck2_iter_open_opt(s, None, out, err) }
}

/// FFI entrypoint for `sift_pck2_iter_open_from`.
///
/// # Safety
/// `s` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_iter_open_from(
    s: *const SiftScopeSectionC,
    start_member: i64,
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller guarantees `s`, `out`, and `err` are valid.
    unsafe { pck2_iter_open_opt(s, Some(start_member), out, err) }
}

struct SpmIterState {
    pm: *const SiftScopePairMapC,
    m_idx: u32,
    span: SiftScopeMemberSpanC,
    pos: u64,
}

/// FFI callback for `SpmIter.next`.
///
/// # Safety
/// `arg`, `out`, and `has_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_spm_iter_next(
    arg: *mut c_void,
    out: *mut SiftPairRunC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, borrows state, initializes `*has_out`.
    let it = unsafe {
        sift_f2a_phase_visit_pck2(9);
        *has_out = false;
        &mut *arg.cast::<SpmIterState>()
    };
    // SAFETY: `it.pm` is valid.
    let pmr = unsafe { &*it.pm };
    while it.pos >= it.span.end {
        if it.m_idx >= pmr.nmembers {
            return SiftStatus::Ok;
        }
        let idx = it.m_idx;
        it.m_idx += 1;
        // SAFETY: reads member span `idx`.
        crate::try_status!(unsafe { spm_member_at_res(pmr, idx, &mut it.span, err) });
        it.pos = it.span.first;
    }
    let p0 = it.pos;
    it.pos += 1;
    let mut ord0 = 0u32;
    // SAFETY: reads ordinal at `p0`.
    crate::try_status!(unsafe { spm_ordinal_at_res(pmr, p0, &mut ord0, err) });
    let mut k = 0i64;
    // SAFETY: reads key of `ord0`.
    crate::try_status!(unsafe { spm_key_of_res(pmr, ord0, &mut k, err) });
    let mut mult = 1u64;
    while it.pos < it.span.end {
        let mut ord = 0u32;
        // SAFETY: reads next ordinal.
        crate::try_status!(unsafe { spm_ordinal_at_res(pmr, it.pos, &mut ord, err) });
        let mut nk = 0i64;
        // SAFETY: reads next key.
        crate::try_status!(unsafe { spm_key_of_res(pmr, ord, &mut nk, err) });
        if nk != k {
            break;
        }
        it.pos += 1;
        mult += 1;
    }
    // SAFETY: writes output run.
    unsafe {
        *out = SiftPairRunC {
            member: it.span.id,
            key: k,
            mult,
        };
        *has_out = true;
    }
    SiftStatus::Ok
}

/// FFI callback for `SpmIter.close`.
///
/// # Safety
/// `arg` must be a `Box<SpmIterState>` pointer.
pub unsafe extern "C" fn sift_rs_f2a_spm_iter_close(arg: *mut c_void) {
    // SAFETY: records phase visit and drops boxed state.
    unsafe {
        sift_f2a_phase_visit_pck2(10);
        drop(Box::from_raw(arg.cast::<SpmIterState>()));
    }
}

/// FFI entrypoint for `sift_spm_iter_open`.
///
/// # Safety
/// `pm` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_spm_iter_open(
    pm: *const SiftScopePairMapC,
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pck2(11) };
    let st_box = Box::new(SpmIterState {
        pm,
        m_idx: 0,
        span: SiftScopeMemberSpanC::default(),
        pos: 0,
    });
    let raw = Box::into_raw(st_box).cast::<c_void>();
    // SAFETY: wraps state in `SiftPairIter`.
    let st = unsafe { sift_f2a_pck2_make_spm_iter(raw, out, err) };
    if !st.is_ok() {
        // SAFETY: drops leaked box on OOM.
        unsafe { drop(Box::from_raw(raw.cast::<SpmIterState>())) };
    }
    st
}

/// FFI entrypoint for `sift_spm_iter_open_from`.
///
/// # Safety
/// `pm` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_spm_iter_open_from(
    pm: *const SiftScopePairMapC,
    start_member: i64,
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pck2(11) };
    let mut lb = 0u32;
    // SAFETY: finds lower bound of `start_member`.
    crate::try_status!(unsafe { spm_member_lower_bound_res(&*pm, start_member, &mut lb, err) });
    let st_box = Box::new(SpmIterState {
        pm,
        m_idx: lb,
        span: SiftScopeMemberSpanC::default(),
        pos: 0,
    });
    let raw = Box::into_raw(st_box).cast::<c_void>();
    // SAFETY: wraps state in `SiftPairIter`.
    let st = unsafe { sift_f2a_pck2_make_spm_iter(raw, out, err) };
    if !st.is_ok() {
        // SAFETY: drops leaked box on OOM.
        unsafe { drop(Box::from_raw(raw.cast::<SpmIterState>())) };
    }
    st
}

pub(super) struct RouteIterState {
    pub(super) v: SiftRouteViewC,
    pub(super) m_idx: u32,
    pub(super) cur_mem: i64,
    pub(super) pos: u64,
    pub(super) end: u64,
}
