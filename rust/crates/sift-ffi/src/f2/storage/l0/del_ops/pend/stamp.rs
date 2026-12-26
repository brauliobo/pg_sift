//! Split submodule of `pend`.

use super::*;

pub(crate) fn pend_del_stamp_impl(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    scope: c_int,
) -> Result<CChainStamp, SiftError> {
    let mut st = CChainStamp::default();
    let mut blk = head;
    let mut page_buf = [0u8; BLCKSZ];
    let mut steps = 0u32;
    while blk != INVALID_BLOCK_NUMBER {
        steps += 1;
        if steps > WALK_MAX {
            return Err(corrupt_err("the pending deletes chain loops".to_string()));
        }
        let mut eb = SiftErrBuf::zeroed();
        crate::guard::host_try(|eb| {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let sr = unsafe {
            sift_r3_del_pd_read_page_try(rel, blk, part_id as u32, page_buf.as_mut_ptr(), &mut eb)
        };
        if sr != SiftStatus::Ok {
            return Err(err_from_buf(sr, &eb));
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pd = unsafe { &*page_buf.as_ptr().add(24).cast::<CPendDelPageData>() };
        if scope == SIFT_PD_CHAIN_UNSETTLED && (pd.flags & SIFT_PEND_DEL_SETTLED) != 0 {
            break;
        }
        st.lsn = st
            .lsn
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            .wrapping_add(unsafe { sift_r3_pend_page_lsn(page_buf.as_ptr()) });
        st.count += pd.nrecs as u64;
        st.pages += 1;
        if !fxid_is_valid(st.max_xid) || fxid_follows(pd.max_xid, st.max_xid) {
            st.max_xid = pd.max_xid;
        }
        blk = pd.next_or_prev_blk;
    }
    Ok(st)
}

// ---- Non-throwing direct C exports ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pdel_idx_free(px: *mut CPendDelIndex) {
    if px.is_null() {
        return;
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let htab = unsafe { (*px).htab };
    if !htab.is_null() {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { scope_free(htab.cast()) };
    }
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    unsafe { scope_free(px.cast()) };
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pdel_idx_release(
    px: *mut CPendDelIndex,
    parent: *const CPendDelIndex,
) {
    if !core::ptr::eq(px.cast_const(), parent) {
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        unsafe { sift_pdel_idx_free(px) };
    }
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_release_until(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    stop: u32,
) {
    if head == INVALID_BLOCK_NUMBER || head == stop {
        return;
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    unsafe { sift_r3_pend_release_until_quiet(rel, part_id, head, stop) };
}

// ---- Throwing C entrypoints ----

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pdel_idx_build`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pdel_idx_build(p_0: *const u64, p_1: c_int) -> *mut CPendDelIndex {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            |out, eb| sift_r3_pdel_idx_build(p_0, p_1, out, eb),
        )
    }
}

pub unsafe extern "C" fn sift_r3_pdel_idx_build(
    tids: *const u64,
    n: c_int,
    out: *mut *mut CPendDelIndex,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let px = pdel_idx_build_impl(tids, n)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = px };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pdel_idx_chain`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pdel_idx_chain(
    p_0: *const u64,
    p_1: c_int,
    p_2: *const CPendDelIndex,
) -> *mut CPendDelIndex {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(
            core::ptr::null_mut(),
            core::ptr::null_mut(),
            |out, eb| sift_r3_pdel_idx_chain(p_0, p_1, p_2, out, eb),
        )
    }
}

pub unsafe extern "C" fn sift_r3_pdel_idx_chain(
    disk: *const u64,
    ndisk: c_int,
    parent: *const CPendDelIndex,
    out: *mut *mut CPendDelIndex,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        if ndisk == 0 {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out = parent.cast_mut() };
            return Ok(());
        }
        let px = pdel_idx_build_impl(disk, ndisk)?;
        if !parent.is_null() {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                let p = &*parent;
                (*px).parent = parent;
                (*px).tid_min = (*px).tid_min.min(p.tid_min);
                (*px).tid_max = (*px).tid_max.max(p.tid_max);
                (*px).blk_bloom |= p.blk_bloom;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = px };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pend_del_unpair`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_unpair(
    p_0: *mut CPendDelRec,
    p_1: c_int,
    p_2: c_int,
    p_3: *mut *mut CPendDelRec,
    p_4: *mut c_int,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(core::ptr::null_mut(), 0, |out, eb| {
            sift_r3_pend_del_unpair(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_pend_del_unpair(
    recs: *mut CPendDelRec,
    n: c_int,
    spare: c_int,
    keep: *mut *mut CPendDelRec,
    nkeep: *mut c_int,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let nu = n.max(0) as usize;
        let mut nk = 0usize;
        for i in 0..nu {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if (unsafe { (*recs.add(i)).tid } & SIFT_PD_TID_SUCC) == 0 && pair_kept(recs, i, nu) {
                nk += 2;
            }
        }
        let kbuf = alloc_huge(
            (nk + spare.max(0) as usize).max(1) * core::mem::size_of::<CPendDelRec>(),
            false,
        )?
        .cast::<CPendDelRec>();
        let mut kpos = 0usize;
        let mut out = 0usize;
        for i in 0..nu {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let r = unsafe { *recs.add(i) };
            if (r.tid & SIFT_PD_TID_SUCC) != 0 {
                continue;
            }
            if pair_kept(recs, i, nu) {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    *kbuf.add(kpos) = r;
                    *kbuf.add(kpos + 1) = *recs.add(i + 1);
                }
                kpos += 2;
            }
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *recs.add(out) = CPendDelRec {
                    tid: r.tid & SIFT_PD_TID_MASK,
                    xmax: r.xmax,
                    cmax: r.cmax,
                };
            }
            out += 1;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *keep = kbuf;
            *nkeep = kpos as c_int;
            *out_n = out as c_int;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pend_del_read`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_read(
    p_0: *mut c_void,
    p_1: u64,
    p_2: u32,
    p_3: *mut c_int,
    p_4: *mut *mut u32,
    p_5: *mut c_int,
) -> *mut CPendDelRec {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_r3_pend_del_read_chain(
                p_0,
                p_1,
                p_2,
                core::ptr::null_mut(),
                p_3,
                p_4,
                p_5,
                core::ptr::null_mut(),
                false,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                out,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_pend_del_read_unsettled`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_read_unsettled(
    p_0: *mut c_void,
    p_1: u64,
    p_2: u32,
    p_3: *mut u32,
    p_4: *mut c_int,
    p_5: *mut *mut u32,
    p_6: *mut c_int,
    p_7: *mut *mut u32,
    p_8: *mut c_int,
) -> *mut CPendDelRec {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_r3_pend_del_read_chain(
                p_0,
                p_1,
                p_2,
                p_3,
                p_4,
                p_5,
                p_6,
                core::ptr::null_mut(),
                true,
                p_7,
                p_8,
                out,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_pend_del_read_unsettled_ro`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_read_unsettled_ro(
    p_0: *mut c_void,
    p_1: u64,
    p_2: u32,
    p_3: *mut u32,
    p_4: *mut c_int,
    p_5: *mut *mut u32,
    p_6: *mut c_int,
    p_7: *mut CPendDelSnap,
) -> *mut CPendDelRec {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, core::ptr::null_mut(), |out, eb| {
            sift_r3_pend_del_read_chain(
                p_0,
                p_1,
                p_2,
                p_3,
                p_4,
                p_5,
                p_6,
                p_7,
                false,
                core::ptr::null_mut(),
                core::ptr::null_mut(),
                out,
                eb,
            )
        })
    }
}

pub unsafe extern "C" fn sift_r3_pend_del_read_chain(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    settled: *mut u32,
    n_out: *mut c_int,
    pages_out: *mut *mut u32,
    npages_out: *mut c_int,
    snap: *mut CPendDelSnap,
    do_trim: bool,
    released: *mut *mut u32,
    nreleased: *mut c_int,
    out: *mut *mut CPendDelRec,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let recs = read_chain_impl(
            rel, part_id, head, settled, n_out, pages_out, npages_out, snap, false,
        )?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        if do_trim && !settled.is_null() && unsafe { *settled } != INVALID_BLOCK_NUMBER {
            let new_s = trim_settled_impl(
                rel,
                part_id as u32,
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *settled },
                released,
                nreleased,
            )?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *settled = new_s };
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = recs };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pend_del_trim_settled`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_trim_settled(
    p_0: *mut c_void,
    p_1: u32,
    p_2: u32,
    p_3: *mut *mut u32,
    p_4: *mut c_int,
) -> u32 {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, sift_abi::pg::INVALID_BLOCK_NUMBER, |out, eb| {
            sift_r3_pend_del_trim_settled(p_0, p_1, p_2, p_3, p_4, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_pend_del_trim_settled(
    rel: *mut c_void,
    part_id: u32,
    head: u32,
    released: *mut *mut u32,
    nreleased: *mut c_int,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let b = trim_settled_impl(rel, part_id, head, released, nreleased)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_blk = b };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pend_del_tail_suffix`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_tail_suffix(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const CPendDelSnap,
    p_3: *const CPendDelRec,
    p_4: c_int,
    p_5: *mut *mut CPendDelRec,
    p_6: *mut c_int,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, false, |out, eb| {
            sift_r3_pend_del_tail_suffix(p_0, p_1, p_2, p_3, p_4, p_5, p_6, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_pend_del_tail_suffix(
    rel: *mut c_void,
    part_id: u64,
    snap: *const CPendDelSnap,
    prefix: *const CPendDelRec,
    nprefix: c_int,
    suffix: *mut *mut CPendDelRec,
    nsuffix: *mut c_int,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *suffix = ptr::null_mut();
            *nsuffix = 0;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let s = unsafe { &*snap };
        if s.tail_blk == INVALID_BLOCK_NUMBER {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = true };
            return Ok(());
        }
        let mut page_buf = [0u8; BLCKSZ];
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                sift_r3_del_pd_read_page_try(
                    rel,
                    s.tail_blk,
                    part_id as u32,
                    page_buf.as_mut_ptr(),
                    eb,
                )
            }
        })?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pd = unsafe { &*page_buf.as_ptr().add(24).cast::<CPendDelPageData>() };
        let nrecs = pd.nrecs;
        let held = pd_held(page_buf.as_ptr()) as u16;
        let wait = pd.flags & SIFT_PEND_DEL_WAIT_MASK;
        let next_blk = pd.next_or_prev_blk;
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let lsn = unsafe { sift_r3_pend_page_lsn(page_buf.as_ptr()) };
        if lsn == s.tail_lsn
            && nrecs == s.tail_nrecs
            && held == s.tail_held
            && next_blk == s.tail_next_blk
            && wait == s.tail_wait
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = true };
            return Ok(());
        }
        if (pd.flags & SIFT_PEND_DEL_SETTLED) != 0
            || wait != s.tail_wait
            || next_blk != s.tail_next_blk
            || nrecs < s.tail_nrecs
            || held < s.tail_held
            || nprefix < s.tail_nrecs as c_int
        {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = false };
            return Ok(());
        }
        let mut decoded = 0;
        let tmp = read_chain_impl(
            rel,
            part_id,
            s.tail_blk,
            ptr::null_mut(),
            &mut decoded,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            true,
        )?;
        if decoded != nrecs as c_int {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { *out_ok = false };
            return Ok(());
        }
        if s.tail_nrecs > 0 {
            let tn = s.tail_nrecs as usize;
            let p_off = (nprefix as usize) - tn;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let a = unsafe {
                slice::from_raw_parts(tmp.cast::<u8>(), tn * core::mem::size_of::<CPendDelRec>())
            };
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let b = unsafe {
                slice::from_raw_parts(
                    prefix.add(p_off).cast::<u8>(),
                    tn * core::mem::size_of::<CPendDelRec>(),
                )
            };
            if a != b {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { *out_ok = false };
                return Ok(());
            }
        }
        if nrecs > s.tail_nrecs {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe {
                *suffix = tmp.add(s.tail_nrecs as usize);
                *nsuffix = (nrecs - s.tail_nrecs) as c_int;
            }
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out_ok = true };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_pend_del_stamp(
    rel: *mut c_void,
    part_id: u64,
    head: u32,
    scope: c_int,
    out: *mut CChainStamp,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let st = pend_del_stamp_impl(rel, part_id, head, scope)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { *out = st };
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
/// # Safety
/// Caller upholds C-ABI invariants for `sift_pend_del_settleable`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_pend_del_settleable(
    p_0: *mut c_void,
    p_1: u64,
    p_2: *const u32,
    p_3: c_int,
    p_4: c_int,
    p_5: *mut c_int,
) -> c_int {
    // SAFETY: `pg_rs_call_out` drops Rust locals before any PG error raise.
    unsafe {
        crate::r3_f2_pc_ffi::pg_rs_call_out(p_0, 0, |out, eb| {
            sift_r3_pend_del_settleable(p_0, p_1, p_2, p_3, p_4, p_5, out, eb)
        })
    }
}

pub unsafe extern "C" fn sift_r3_pend_del_settleable(
    rel: *mut c_void,
    part_id: u64,
    pages: *const u32,
    npages: c_int,
    nsettle: c_int,
    nrecs_out: *mut c_int,
    out_k: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut nrecs: c_int = 0;
        let mut k: c_int = 0;
        let mut page_buf = [0u8; BLCKSZ];
        let hdr_sz = core::mem::size_of::<CPendDelPageData>();
        while k < npages {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let blk = unsafe { *pages.add(k as usize) };
            crate::guard::host_try(|eb| {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe {
                    sift_r3_del_pd_read_page_try(
                        rel,
                        blk,
                        part_id as u32,
                        page_buf.as_mut_ptr(),
                        eb,
                    )
                }
            })?;
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let pd = unsafe { &*page_buf.as_ptr().add(24).cast::<CPendDelPageData>() };
            let held = pd_held(page_buf.as_ptr());
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            let recs = unsafe { page_buf.as_ptr().add(24 + hdr_sz).cast::<CPendDelRec>() };
            let mut all_kept = true;
            for i in 0..held {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                if (unsafe { (*recs.add(i)).tid } & SIFT_PD_TID_SUCC) == 0
                    && !pair_kept(recs, i, held)
                {
                    all_kept = false;
                    break;
                }
            }
            let ok = (pd.flags & (SIFT_PEND_DEL_REV | SIFT_PEND_DEL_WAIT_MASK))
                == SIFT_PEND_DEL_REV
                && nrecs + (pd.nrecs as c_int) < nsettle
                && all_kept;
            if !ok {
                break;
            }
            nrecs += pd.nrecs as c_int;
            k += 1;
        }
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            *nrecs_out = nrecs;
            *out_k = k;
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_pend_del_passthrough(
    op: c_int,
    rel: *mut c_void,
    a0: u64,
    a1: *const c_void,
    a2: *const c_void,
    a3: *mut c_void,
    a4: c_int,
    a5: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        let st = match op {
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            0 => unsafe { sift_r3_pend_meta_new_try(rel, a1.cast_mut(), a3.cast(), &mut eb) },
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            1 => unsafe { sift_r3_pend_meta_release_try(rel, a5, &mut eb) },
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            2 => unsafe {
                sift_r3_pend_can_place_try(
                    rel,
                    a1.cast(),
                    a2.cast(),
                    a3.cast(),
                    a4,
                    a3.cast(),
                    &mut eb,
                )
            },
            _ => SiftStatus::Ok,
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        let _ = a0;
        Ok(())
    })
}
