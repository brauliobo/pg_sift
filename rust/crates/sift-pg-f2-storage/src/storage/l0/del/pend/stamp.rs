use crate::storage::l0::del::pend::*;
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) fn pend_del_stamp_impl(
    rel: &sift_abi::HostRel,
    part_id: u64,
    head: u32,
    scope: c_int,
) -> Result<CChainStamp, SiftError> {
    unsafe {
        let (mut st, mut blk) = (CChainStamp::default(), head);
        let mut page_buf = [0u64; BLCKSZ / 8];
        let page_ptr = page_buf.as_mut_ptr().cast::<u8>();
        let mut steps = 0u32;
        while blk != INVALID_BLOCK_NUMBER {
            steps += 1;
            if steps > WALK_MAX {
                return Err(corrupt_err("the pending deletes chain loops".to_string()));
            }
            sift_pg_base::pg::check_interrupts()?;
            sift_r3_del_pd_read_page_try(rel, blk, part_id as u32, page_ptr)?;
            let pd = &*page_ptr.add(24).cast::<CPendDelPageData>();
            if scope == SIFT_PD_CHAIN_UNSETTLED && (pd.flags & SIFT_PEND_DEL_SETTLED) != 0 {
                break;
            }
            st.lsn = st.lsn.wrapping_add(sift_r3_pend_page_lsn(page_ptr));
            st.count += pd.nrecs as u64;
            st.pages += 1;
            if !fxid_is_valid(st.max_xid) || fxid_follows(pd.max_xid, st.max_xid) {
                st.max_xid = pd.max_xid;
            }
            blk = pd.next_or_prev_blk;
        }
        Ok(st)
    }
}
pub unsafe fn sift_pdel_idx_free(px: *mut CPendDelIndex) {
    unsafe {
        if px.is_null() {
            return;
        }
        let htab = (*px).htab;
        if !htab.is_null() {
            scope_free(htab);
        }
        scope_free(px);
    }
}
pub unsafe fn sift_pdel_idx_release(px: *mut CPendDelIndex, parent: *const CPendDelIndex) {
    if !core::ptr::eq(px.cast_const(), parent) {
        unsafe { sift_pdel_idx_free(px) };
    }
}
pub unsafe fn sift_pdel_idx_build(p_0: *const u64, p_1: c_int) -> *mut CPendDelIndex {
    unsafe { pg_global::result_out(core::ptr::null_mut(), |out| sift_r3_pdel_idx_build(p_0, p_1, out)) }
}
pub unsafe fn sift_r3_pdel_idx_build(
    tids: *const u64,
    n: c_int,
    out: *mut *mut CPendDelIndex,
) -> Result<(), sift_host::SiftError> {
    let px = pdel_idx_build_impl(unsafe { sift_pg_base::guard::opt_slice(tids, n.max(0) as usize) })?;
    unsafe { *out = px };
    Ok(())
}
pub unsafe fn sift_pdel_idx_chain(p_0: *const u64, p_1: c_int, p_2: *const CPendDelIndex) -> *mut CPendDelIndex {
    unsafe { pg_global::result_out(core::ptr::null_mut(), |out| sift_r3_pdel_idx_chain(p_0, p_1, p_2, out)) }
}
pub unsafe fn sift_r3_pdel_idx_chain(
    disk: *const u64,
    ndisk: c_int,
    parent: *const CPendDelIndex,
    out: *mut *mut CPendDelIndex,
) -> Result<(), SiftError> {
    unsafe {
        if ndisk == 0 {
            *out = parent.cast_mut();
            return Ok(());
        }
        let px = pdel_idx_build_impl(sift_pg_base::guard::opt_slice(disk, ndisk.max(0) as usize))?;
        if !parent.is_null() {
            let p = &*parent;
            (*px).parent = parent;
            (*px).tid_min = (*px).tid_min.min(p.tid_min);
            (*px).tid_max = (*px).tid_max.max(p.tid_max);
            (*px).blk_bloom |= p.blk_bloom;
        }
        *out = px;
        Ok(())
    }
}
pub(crate) fn sift_r3_pend_del_unpair(recs: &mut [CPendDelRec]) -> Result<(*mut CPendDelRec, usize, usize), SiftError> {
    let pairs = (0..recs.len()).filter(|&i| recs[i].tid & SIFT_PD_TID_SUCC == 0 && pair_kept(recs, i)).count();
    let keep = alloc_huge((pairs * 2).max(1) * size_of::<CPendDelRec>(), false)?.cast::<CPendDelRec>();
    let slots =
        unsafe { sift_pg_base::guard::opt_slice_mut(keep.cast::<core::mem::MaybeUninit<CPendDelRec>>(), pairs * 2) };
    let (mut kept, mut out) = (0, 0);
    for i in 0..recs.len() {
        let r = recs[i];
        if r.tid & SIFT_PD_TID_SUCC != 0 {
            continue;
        }
        if pair_kept(recs, i) {
            slots[kept].write(r);
            slots[kept + 1].write(recs[i + 1]);
            kept += 2;
        }
        recs[out] = CPendDelRec { tid: r.tid & SIFT_PD_TID_MASK, ..r };
        out += 1;
    }
    Ok((keep, kept, out))
}
pub unsafe fn sift_pend_del_read(
    p_0: &sift_abi::HostRel,
    p_1: u64,
    p_2: u32,
    p_3: *mut c_int,
    p_4: *mut *mut u32,
    p_5: *mut c_int,
) -> *mut CPendDelRec {
    unsafe {
        crate::f2::storage::common::pg_rs_call_out(p_0.as_ptr(), core::ptr::null_mut(), |out, eb| {
            sift_r3_pend_del_read_chain(
                p_0.as_ptr(),
                p_1,
                p_2,
                core::ptr::null_mut(),
                p_3,
                p_4,
                SiftR3PendDelReadChainArgs {
                    npages_out: p_5,
                    snap: core::ptr::null_mut(),
                    do_trim: false,
                    released: core::ptr::null_mut(),
                    nreleased: core::ptr::null_mut(),
                    out,
                    err: eb,
                },
            )
        })
    }
}
#[derive(Debug)]
pub struct SiftR3PendDelReadChainArgs {
    pub npages_out: *mut c_int,
    pub snap: *mut CPendDelSnap,
    pub do_trim: bool,
    pub released: *mut *mut u32,
    pub nreleased: *mut c_int,
    pub out: *mut *mut CPendDelRec,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_r3_pend_del_read_chain(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    head: u32,
    settled: *mut u32,
    n_out: *mut c_int,
    pages_out: *mut *mut u32,
    SiftR3PendDelReadChainArgs { npages_out, snap, do_trim, released, nreleased, out, err }: SiftR3PendDelReadChainArgs,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            let recs = read_chain_impl(rel, part_id, head, settled, n_out, pages_out, npages_out, snap, false)?;
            if do_trim && !settled.is_null() && *settled != INVALID_BLOCK_NUMBER {
                let new_s = trim_settled_impl(rel, part_id as u32, *settled, released, nreleased)?;
                *settled = new_s;
            }
            *out = recs;
            Ok(())
        })
    }
}
pub fn sift_r3_pend_del_trim_settled(
    rel: &sift_abi::HostRel,
    part_id: u32,
    head: u32,
    released: &mut *mut u32,
    nreleased: &mut c_int,
    out_blk: &mut u32,
) -> Result<(), SiftError> {
    let b = trim_settled_impl(rel.as_ptr(), part_id, head, released, nreleased)?;
    *out_blk = b;
    Ok(())
}

pub unsafe fn sift_r3_pend_del_tail_suffix(
    rel: &sift_abi::HostRel,
    part_id: u64,
    s: &CPendDelSnap,
    prefix: *const CPendDelRec,
    nprefix: c_int,
    suffix: &mut *mut CPendDelRec,
    nsuffix: &mut c_int,
    out_ok: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        *suffix = ptr::null_mut();
        *nsuffix = 0;
        if s.tail_blk == INVALID_BLOCK_NUMBER {
            *out_ok = true;
            return Ok(());
        }
        let mut page_buf = [0u64; BLCKSZ / 8];
        let page_ptr = page_buf.as_mut_ptr().cast::<u8>();
        sift_r3_del_pd_read_page_try(rel, s.tail_blk, part_id as u32, page_ptr)?;
        let pd = &*page_ptr.add(24).cast::<CPendDelPageData>();
        let nrecs = pd.nrecs;
        let held = pd_held(sift_pg_base::guard::opt_slice(page_ptr, BLCKSZ)) as u16;
        let (wait, next_blk) = (pd.flags & SIFT_PEND_DEL_WAIT_MASK, pd.next_or_prev_blk);
        let lsn = sift_r3_pend_page_lsn(page_ptr);
        if lsn == s.tail_lsn
            && nrecs == s.tail_nrecs
            && held == s.tail_held
            && next_blk == s.tail_next_blk
            && wait == s.tail_wait
        {
            *out_ok = true;
            return Ok(());
        }
        if (pd.flags & SIFT_PEND_DEL_SETTLED) != 0
            || wait != s.tail_wait
            || next_blk != s.tail_next_blk
            || nrecs < s.tail_nrecs
            || held < s.tail_held
            || nprefix < i32::from(s.tail_nrecs)
        {
            *out_ok = false;
            return Ok(());
        }
        let mut decoded = 0;
        let tmp = read_chain_impl(
            rel.as_ptr(),
            part_id,
            s.tail_blk,
            ptr::null_mut(),
            &mut decoded,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            true,
        )?;
        if decoded != i32::from(nrecs) {
            *out_ok = false;
            return Ok(());
        }
        if s.tail_nrecs > 0 {
            let tn = s.tail_nrecs as usize;
            let p_off = (nprefix as usize) - tn;
            let a = sift_pg_base::guard::opt_slice(tmp.cast::<u8>(), tn * core::mem::size_of::<CPendDelRec>());
            let b = sift_pg_base::guard::opt_slice(
                prefix.add(p_off).cast::<u8>(),
                tn * core::mem::size_of::<CPendDelRec>(),
            );
            if a != b {
                *out_ok = false;
                return Ok(());
            }
        }
        if nrecs > s.tail_nrecs {
            *suffix = tmp.add(s.tail_nrecs as usize);
            *nsuffix = i32::from(nrecs - s.tail_nrecs);
        }
        *out_ok = true;
        Ok(())
    }
}
pub unsafe fn sift_r3_pend_del_stamp(
    rel: &sift_abi::HostRel,
    part_id: u64,
    head: u32,
    scope: c_int,
    out: *mut CChainStamp,
) -> Result<(), sift_host::SiftError> {
    let st = pend_del_stamp_impl(rel, part_id, head, scope)?;
    unsafe { *out = st };
    Ok(())
}
pub unsafe fn sift_r3_pend_del_settleable(
    rel: &sift_abi::HostRel,
    part_id: u64,
    pages: *const u32,
    npages: c_int,
    nsettle: c_int,
    nrecs_out: &mut c_int,
    out_k: &mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let mut nrecs: c_int = 0;
        let mut k: c_int = 0;
        let mut page_buf = [0u64; BLCKSZ / 8];
        let page_ptr = page_buf.as_mut_ptr().cast::<u8>();
        let hdr_sz = core::mem::size_of::<CPendDelPageData>();
        for idx in 0..npages {
            let blk = *pages.add(idx as usize);
            sift_r3_del_pd_read_page_try(rel, blk, part_id as u32, page_ptr)?;
            let pd = &*page_ptr.add(24).cast::<CPendDelPageData>();
            let page = sift_pg_base::guard::opt_slice(page_ptr, BLCKSZ);
            let held = pd_held(page);
            let start = 24 + hdr_sz;
            let recs = crate::storage::abi::plain::records::<CPendDelRec>(
                &page[start..start + held * size_of::<CPendDelRec>()],
            )?;
            let all_kept = (0..held).all(|i| (recs[i].tid & SIFT_PD_TID_SUCC) != 0 || pair_kept(recs, i));
            let ok = (pd.flags & (SIFT_PEND_DEL_REV | SIFT_PEND_DEL_WAIT_MASK)) == SIFT_PEND_DEL_REV
                && nrecs + (pd.nrecs as i32) < nsettle
                && all_kept;
            if !ok {
                break;
            }
            nrecs += i32::from(pd.nrecs);
            k = idx + 1;
        }
        *nrecs_out = nrecs;
        *out_k = k;
        Ok(())
    }
}
