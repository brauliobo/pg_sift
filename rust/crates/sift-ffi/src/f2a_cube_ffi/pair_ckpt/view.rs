use super::iter::RouteIterState;
use super::*;

/// FFI callback for `RouteIter.next`.
///
/// # Safety
/// `arg`, `out`, and `has_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_route_iter_next(
    arg: *mut c_void,
    out: *mut SiftPairRunC,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, borrows state, initializes `*has_out`.
    let it = unsafe {
        sift_f2a_phase_visit_pck2(12);
        *has_out = false;
        &mut *arg.cast::<RouteIterState>()
    };
    while it.pos >= it.end {
        if it.m_idx >= it.v.h.nentities {
            return SiftStatus::Ok;
        }
        let idx = u64::from(it.m_idx);
        // SAFETY: reads entity id.
        crate::try_status!(unsafe {
            sift_f2a_bytes_read(
                it.v.s.cast::<c_void>(),
                it.v.ids + idx * 8,
                8,
                ptr::from_mut(&mut it.cur_mem).cast::<c_void>(),
                err,
            )
        });
        // SAFETY: reads ref word.
        let r: u32 = match unsafe {
            crate::f2a_cube_ffi::read_pod(it.v.s.cast::<c_void>(), it.v.refs + idx * 4, err)
        } {
            Ok(v) => v,
            Err(st) => return st,
        };
        let mut count = 1u32;
        let mut first = it.v.refs / 4 + idx;
        if (r & SIFT_ENT_ROUTE_MULTI) != 0 {
            let off = u64::from(r & !SIFT_ENT_ROUTE_MULTI);
            // SAFETY: reads overflow count.
            count = match unsafe {
                crate::f2a_cube_ffi::read_pod(it.v.s.cast::<c_void>(), it.v.over + off * 4, err)
            } {
                Ok(v) => v,
                Err(st) => return st,
            };
            first = it.v.over / 4 + off + 1;
        }
        it.pos = first;
        it.end = first + u64::from(count);
        it.m_idx += 1;
    }

    let read_key_at = |pos: u64| -> Result<i64, SiftStatus> {
        // SAFETY: reads key ordinal and home key from route section.
        let ord: u32 =
            unsafe { crate::f2a_cube_ffi::read_pod(it.v.s.cast::<c_void>(), pos * 4, err)? };
        // SAFETY: reads home key at `ord`.
        unsafe {
            crate::f2a_cube_ffi::read_pod(
                it.v.s.cast::<c_void>(),
                it.v.keys + u64::from(ord) * 8,
                err,
            )
        }
    };
    let p0 = it.pos;
    it.pos += 1;
    let k = match read_key_at(p0) {
        Ok(v) => v,
        Err(st) => return st,
    };
    let mut mult = 1u64;
    while it.pos < it.end {
        let next_k = match read_key_at(it.pos) {
            Ok(v) => v,
            Err(st) => return st,
        };
        if next_k != k {
            break;
        }
        it.pos += 1;
        mult += 1;
    }
    // SAFETY: writes output run.
    unsafe {
        *out = SiftPairRunC {
            member: it.cur_mem,
            key: k,
            mult,
        };
        *has_out = true;
    }
    SiftStatus::Ok
}

/// FFI callback for `RouteIter.close`.
///
/// # Safety
/// `arg` must be a `Box<RouteIterState>` pointer.
pub unsafe extern "C" fn sift_rs_f2a_route_iter_close(arg: *mut c_void) {
    // SAFETY: records phase visit and drops boxed state.
    unsafe {
        sift_f2a_phase_visit_pck2(10);
        drop(Box::from_raw(arg.cast::<RouteIterState>()));
    }
}

/// FFI entrypoint for `sift_ent_route_iter_open`.
///
/// # Safety
/// `s` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_ent_route_iter_open(
    s: *const SiftScopeSectionC,
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and initializes `*out`.
    unsafe {
        sift_f2a_phase_visit_pck2(13);
        *out = ptr::null_mut();
    }
    let mut v = SiftRouteViewC::default();
    // SAFETY: opens route view.
    let ok = match unsafe { ent_route_view_open_inner(s, &mut v, err) } {
        Ok(b) => b,
        Err(st) => return st,
    };
    if !ok {
        return SiftStatus::Ok;
    }
    let st_box = Box::new(RouteIterState {
        v,
        m_idx: 0,
        cur_mem: 0,
        pos: 0,
        end: 0,
    });
    let raw = Box::into_raw(st_box).cast::<c_void>();
    // SAFETY: wraps state in `SiftPairIter`.
    let st = unsafe { sift_f2a_pck2_make_ent_route_iter(raw, out, err) };
    if !st.is_ok() {
        // SAFETY: drops leaked box on OOM.
        unsafe { drop(Box::from_raw(raw.cast::<RouteIterState>())) };
    }
    st
}

/// FFI entrypoint for `sift_scope_member_iter_open`.
///
/// # Safety
/// `m` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_scope_member_iter_open(
    m: *const SiftScopeMetaC,
    out: *mut *mut SiftPairIterC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `m` and `out` are valid.
    let mr = unsafe {
        *out = ptr::null_mut();
        &*m
    };
    if mr.pair_ckpt_v2.len > 0 {
        // SAFETY: opens pck2 iterator.
        return unsafe { sift_rs_f2a_pck2_iter_open(&mr.pair_ckpt_v2, out, err) };
    }
    if mr.member_keys.len > 0 {
        // SAFETY: opens legacy ent_route iterator.
        return unsafe { sift_rs_f2a_ent_route_iter_open(&mr.member_keys, out, err) };
    }
    SiftStatus::Ok
}

/// FFI entrypoint for `sift_pair_iter_diff`.
///
/// # Safety
/// `cb` must be valid; iterators and counters may be null.
pub unsafe extern "C" fn sift_rs_f2a_pair_iter_diff(
    old_it: *mut SiftPairIterC,
    new_it: *mut SiftPairIterC,
    cb: *const c_void,
    cb_arg: *mut c_void,
    old_pairs: *mut u64,
    new_pairs: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_pck2(14) };
    let mut a = SiftPairRunC::default();
    let mut b = SiftPairRunC::default();
    let mut ha = false;
    let mut hb = false;
    if !old_it.is_null() {
        // SAFETY: advances `old_it`.
        crate::try_status!(unsafe { sift_f2a_pair_iter_next(old_it, &mut a, &mut ha, err) });
    }
    if !new_it.is_null() {
        // SAFETY: advances `new_it`.
        crate::try_status!(unsafe { sift_f2a_pair_iter_next(new_it, &mut b, &mut hb, err) });
    }
    let mut op = 0u64;
    let mut np = 0u64;
    while ha || hb {
        let cmp = if !hb {
            core::cmp::Ordering::Less
        } else if !ha {
            core::cmp::Ordering::Greater
        } else {
            a.member.cmp(&b.member).then_with(|| a.key.cmp(&b.key))
        };
        match cmp {
            core::cmp::Ordering::Less => {
                op += a.mult;
                // SAFETY: invokes diff callback.
                crate::try_status!(unsafe {
                    sift_f2a_pair_diff_cb(cb, cb_arg, a.member, a.key, a.mult, 0, err)
                });
                // SAFETY: advances `old_it`.
                crate::try_status!(unsafe {
                    sift_f2a_pair_iter_next(old_it, &mut a, &mut ha, err)
                });
            }
            core::cmp::Ordering::Greater => {
                np += b.mult;
                // SAFETY: invokes diff callback.
                crate::try_status!(unsafe {
                    sift_f2a_pair_diff_cb(cb, cb_arg, b.member, b.key, 0, b.mult, err)
                });
                // SAFETY: advances `new_it`.
                crate::try_status!(unsafe {
                    sift_f2a_pair_iter_next(new_it, &mut b, &mut hb, err)
                });
            }
            core::cmp::Ordering::Equal => {
                op += a.mult;
                np += b.mult;
                if a.mult != b.mult {
                    // SAFETY: invokes diff callback.
                    crate::try_status!(unsafe {
                        sift_f2a_pair_diff_cb(cb, cb_arg, a.member, a.key, a.mult, b.mult, err)
                    });
                }
                // SAFETY: advances both iterators.
                crate::try_status!(unsafe {
                    sift_f2a_pair_iter_next(old_it, &mut a, &mut ha, err)
                });
                // SAFETY: advances `new_it`.
                crate::try_status!(unsafe {
                    sift_f2a_pair_iter_next(new_it, &mut b, &mut hb, err)
                });
            }
        }
    }
    if !old_pairs.is_null() {
        // SAFETY: `old_pairs` is valid.
        unsafe { *old_pairs = op };
    }
    if !new_pairs.is_null() {
        // SAFETY: `new_pairs` is valid.
        unsafe { *new_pairs = np };
    }
    SiftStatus::Ok
}

/* ---- Lazy 1-block-cached SiftScopePairMap view over PairCheckpointV2 ---- */

struct Pck2ProbeState {
    mcxt: *mut HostMemCtx,
    s: *const SiftScopeSectionC,
    h: SiftPairCkptV2HdrC,
    keys: Vec<i64>,
    blk_mem_base: Vec<u32>,
    cached_blk: u64,
    cached_nmem: u16,
    cached_mem: [i64; SIFT_PAIR_CKPT_V2_BLOCK as usize],
    cached_off: [u32; (SIFT_PAIR_CKPT_V2_BLOCK as usize) + 1],
    cached_ords: Vec<u32>,
    raw_buf: Vec<u8>,
}

impl Pck2ProbeState {
    unsafe fn load_block(&mut self, blk_idx: u64, err: *mut SiftErrBuf) -> SiftStatus {
        if self.cached_blk == blk_idx {
            return SiftStatus::Ok;
        }
        // SAFETY: records phase visit for fetch + decode.
        unsafe { sift_f2a_phase_visit_pck2(5) };
        let mut blk = SiftPairBlockV2C::default();
        // SAFETY: reads block descriptor.
        crate::try_status!(unsafe { pck2_read_block(self.s, &self.h, blk_idx, &mut blk, err) });
        let dlen = blk.data_len as usize;
        self.raw_buf.resize(dlen, 0);
        if dlen > 0 {
            // SAFETY: reads block payload.
            crate::try_status!(unsafe {
                sift_f2a_bytes_read(
                    self.s.cast::<c_void>(),
                    self.h.data_off + blk.data_off,
                    dlen as u64,
                    self.raw_buf.as_mut_ptr().cast::<c_void>(),
                    err,
                )
            });
        }
        // SAFETY: records decode visit.
        unsafe { sift_f2a_phase_visit_pck2(15) };
        let mut cur = WireCurC::from_raw(self.raw_buf.as_ptr().cast::<c_char>(), dlen);
        let mut cur_mem = blk.first_member;
        let singleton = (blk.flags & SIFT_PCK2_BLK_SINGLETON) != 0;
        let has_mult = (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0;
        self.cached_nmem = blk.nmembers;
        self.cached_off[0] = 0;
        self.cached_ords.clear();
        let max_ords = (PG_MAX_ALLOC_SIZE / size_of::<u32>()) as u64;

        for i in 0..(blk.nmembers as usize) {
            if cur.bad {
                break;
            }
            if i > 0 {
                cur_mem = (cur_mem as u64).wrapping_add(cur.get_var()) as i64;
            }
            self.cached_mem[i] = cur_mem;
            let nd = if singleton { 1 } else { cur.get_var() };
            let mut k = 0i64;
            for j in 0..nd {
                if cur.bad {
                    break;
                }
                let mult = pck2_decode_key_mult(&mut cur, j, has_mult, &mut k);
                let Ok(ord) = self.keys.binary_search(&k) else {
                    return set_err(
                        err,
                        SiftStatus::ErrInvariant,
                        "pair checkpoint v2: key not in dictionary",
                    );
                };
                if mult > max_ords.saturating_sub(self.cached_ords.len() as u64) {
                    return set_err_hint(
                        err,
                        SiftStatus::ErrLimit,
                        "too many pair checkpoint ordinals",
                        "Reduce the number of pairs per member.",
                    );
                }
                for _ in 0..mult {
                    self.cached_ords.push(ord as u32);
                }
            }
            self.cached_off[i + 1] = self.cached_ords.len() as u32;
        }
        if cur.bad || cur.rem() != 0 {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "invalid pair checkpoint block",
            );
        }
        let _ = self.mcxt;
        self.cached_blk = blk_idx;
        SiftStatus::Ok
    }
}

/// Probe callback for `Pck2Probe.lower_bound`.
///
/// # Safety
/// `arg` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_probe_lower_bound(
    arg: *mut c_void,
    member: i64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, borrows state, initializes `*out`.
    let p = unsafe {
        sift_f2a_phase_visit_pck2(16);
        *out = 0;
        &mut *arg.cast::<Pck2ProbeState>()
    };
    // SAFETY: locates block containing `member`.
    let Some(bidx) = (match unsafe { pck2_find_block_opt(p.s, &p.h, member, err) } {
        Ok(v) => v,
        Err(st) => return st,
    }) else {
        return SiftStatus::Ok;
    };
    // SAFETY: loads block `bidx`.
    crate::try_status!(unsafe { p.load_block(bidx, err) });
    let mlo = p.cached_mem[..p.cached_nmem as usize].partition_point(|&m| m < member);
    // SAFETY: `out` is valid.
    unsafe { *out = p.blk_mem_base[bidx as usize] + (mlo as u32) };
    SiftStatus::Ok
}

/// Probe callback for `Pck2Probe.member_at`.
///
/// # Safety
/// `arg` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_probe_member_at(
    arg: *mut c_void,
    pos: u32,
    out: *mut SiftScopeMemberSpanC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows state.
    let p = unsafe {
        sift_f2a_phase_visit_pck2(17);
        &mut *arg.cast::<Pck2ProbeState>()
    };
    let mut lo = 0usize;
    let mut hi = p.h.nblocks as usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if p.blk_mem_base[mid + 1] <= pos {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let bidx = lo as u64;
    // SAFETY: loads block `bidx`.
    crate::try_status!(unsafe { p.load_block(bidx, err) });
    let local = (pos - p.blk_mem_base[lo]) as usize;
    // SAFETY: `out` is valid.
    unsafe {
        *out = SiftScopeMemberSpanC {
            id: p.cached_mem[local],
            first: (bidx << 32) | u64::from(p.cached_off[local]),
            end: (bidx << 32) | u64::from(p.cached_off[local + 1]),
        };
    }
    SiftStatus::Ok
}

/// Probe callback for `Pck2Probe.ordinal_at`.
///
/// # Safety
/// `arg` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_probe_ordinal_at(
    arg: *mut c_void,
    pos: u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows state.
    let p = unsafe {
        sift_f2a_phase_visit_pck2(18);
        &mut *arg.cast::<Pck2ProbeState>()
    };
    let bidx = pos >> 32;
    let off = (pos as u32) as usize;
    // SAFETY: loads block `bidx`.
    crate::try_status!(unsafe { p.load_block(bidx, err) });
    // SAFETY: `out` is valid.
    unsafe { *out = p.cached_ords[off] };
    SiftStatus::Ok
}

/// Probe callback for `Pck2Probe.key_at`.
///
/// # Safety
/// `arg` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_probe_key_at(arg: *mut c_void, pos: u32) -> i64 {
    // SAFETY: records phase visit and borrows state.
    let p = unsafe {
        sift_f2a_phase_visit_pck2(19);
        &*arg.cast::<Pck2ProbeState>()
    };
    p.keys[pos as usize]
}

/// Probe callback for `Pck2Probe.close`.
///
/// # Safety
/// `arg` must be a `Box<Pck2ProbeState>` pointer.
pub unsafe extern "C" fn sift_rs_f2a_pck2_probe_close(arg: *mut c_void) {
    // SAFETY: records phase visit and drops boxed state.
    unsafe {
        sift_f2a_phase_visit_pck2(20);
        drop(Box::from_raw(arg.cast::<Pck2ProbeState>()));
    }
}

/// FFI entrypoint for `sift_pck2_pairmap`.
///
/// # Safety
/// `s` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_pairmap(
    s: *const SiftScopeSectionC,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit, zeroes `*out`, and reads header.
    let Some(h) = (match unsafe { pck2_begin_open(s, 21, out, err) } {
        Ok(v) => v,
        Err(st) => return st,
    }) else {
        return SiftStatus::Ok;
    };

    let mut blk_mem_base = Vec::with_capacity((h.nblocks as usize) + 1);
    let mut mem_base = 0u32;
    for i in 0..h.nblocks {
        let mut blk = SiftPairBlockV2C::default();
        // SAFETY: reads block `i`.
        crate::try_status!(unsafe { pck2_read_block(s, &h, i, &mut blk, err) });
        blk_mem_base.push(mem_base);
        mem_base += u32::from(blk.nmembers);
    }
    blk_mem_base.push(mem_base);

    let mut it: *mut SiftPairIterC = ptr::null_mut();
    // SAFETY: opens iterator over `s`.
    crate::try_status!(unsafe { sift_rs_f2a_pck2_iter_open(s, &mut it, err) });

    let mut seen: HashSet<i64> = HashSet::with_capacity(64);
    let mut nsingle = 0u32;
    let mut has_multi = false;
    let mut first_multi = 0i64;
    let mut has_cur = false;
    let mut cur_mem = 0i64;
    let mut cur_cnt = 0u64;
    let mut status = SiftStatus::Ok;
    loop {
        // SAFETY: advances iterator.
        let run = match unsafe { pck2_iter_next_opt(it, err) } {
            Ok(Some(r)) => r,
            Ok(None) => break,
            Err(st) => {
                status = st;
                break;
            }
        };
        seen.insert(run.key);
        if has_cur && run.member != cur_mem {
            if cur_cnt == 1 {
                nsingle += 1;
            } else if !has_multi {
                has_multi = true;
                first_multi = cur_mem;
            }
            cur_cnt = 0;
        }
        has_cur = true;
        cur_mem = run.member;
        cur_cnt += run.mult;
    }
    if status.is_ok() && has_cur {
        if cur_cnt == 1 {
            nsingle += 1;
        } else if !has_multi {
            has_multi = true;
            first_multi = cur_mem;
        }
    }
    let mut eb_c = SiftErrBuf::zeroed();
    // SAFETY: closes iterator.
    let _ = unsafe { sift_f2a_pair_iter_close(it, &mut eb_c) };
    crate::try_status!(status);

    let mut keys: Vec<i64> = seen.into_iter().collect();
    keys.sort_unstable();
    let nk = keys.len() as u32;
    // SAFETY: gets current memory context.
    let mcxt = unsafe { sift_host_current_mcxt() };
    let state = Box::new(Pck2ProbeState {
        mcxt,
        s,
        h,
        keys,
        blk_mem_base,
        cached_blk: u64::MAX,
        cached_nmem: 0,
        cached_mem: [0; SIFT_PAIR_CKPT_V2_BLOCK as usize],
        cached_off: [0; (SIFT_PAIR_CKPT_V2_BLOCK as usize) + 1],
        cached_ords: Vec::new(),
        raw_buf: Vec::new(),
    });
    let raw = Box::into_raw(state).cast::<c_void>();
    // SAFETY: constructs `SiftScopePairMap` + `SiftScopePairProbe` in PG context.
    let st = unsafe {
        sift_f2a_pck2_init_probe(
            raw,
            h.nmembers as u32,
            nk,
            h.npairs,
            nsingle,
            (h.flags & SIFT_PCK2_MULT) != 0,
            has_multi,
            first_multi,
            out,
            err,
        )
    };
    if !st.is_ok() {
        // SAFETY: drops leaked box on OOM.
        unsafe { drop(Box::from_raw(raw.cast::<Pck2ProbeState>())) };
    }
    let _ = sift_f2a_mcxt_switch;
    let _ = palloc;
    st
}
