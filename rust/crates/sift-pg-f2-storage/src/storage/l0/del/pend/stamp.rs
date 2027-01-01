use crate::storage::l0::del::pend::*;
use sift_pg_base::pg::frame::global as pg_global;
pub fn pend_del_stamp_impl(
    rel: &sift_abi::HostRel,
    part_id: u64,
    head: u32,
    scope: c_int,
) -> Result<CChainStamp, SiftError> {
    let (mut st, mut blk) = (CChainStamp::default(), head);
    let mut page_buf = AlignedPage::zero();
    let mut steps = 0u32;
    while blk != INVALID_BLOCK_NUMBER {
        let pd = read_pd_chain_page(rel, blk, part_id as u32, &mut steps, &mut page_buf)?;
        if scope == SIFT_PD_CHAIN_UNSETTLED && (pd.flags & SIFT_PEND_DEL_SETTLED) != 0 {
            break;
        }
        st.lsn = st.lsn.wrapping_add(slab_page_lsn(&page_buf.0));
        st.count += pd.nrecs as u64;
        st.pages += 1;
        if !fxid_is_valid(st.max_xid) || fxid_follows(pd.max_xid, st.max_xid) {
            st.max_xid = pd.max_xid;
        }
        blk = pd.next_or_prev_blk;
    }
    Ok(st)
}
use core::ptr::NonNull;
pub unsafe fn sift_pdel_idx_free(px: Option<NonNull<CPendDelIndex>>) {
    if let Some(px) = px {
        unsafe {
            scope_free(px.as_ref().htab);
            scope_free(px.as_ptr());
        }
    }
}
pub unsafe fn sift_pdel_idx_release(px: Option<NonNull<CPendDelIndex>>, parent: Option<NonNull<CPendDelIndex>>) {
    if px != parent {
        unsafe { sift_pdel_idx_free(px) }
    }
}
pub unsafe fn sift_pdel_idx_build(tids: &[u64]) -> *mut CPendDelIndex {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_r3_pdel_idx_build(tids)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_pdel_idx_chain(disk: &[u64], parent: Option<NonNull<CPendDelIndex>>) -> *mut CPendDelIndex {
    if disk.is_empty() {
        return parent.map_or(ptr::null_mut(), NonNull::as_ptr);
    }
    unsafe {
        let px = sift_pdel_idx_build(disk);
        if let Some(parent) = parent {
            let p = parent.as_ref();
            (*px).parent = parent.as_ptr();
            (*px).tid_min = (*px).tid_min.min(p.tid_min);
            (*px).tid_max = (*px).tid_max.max(p.tid_max);
            (*px).blk_bloom |= p.blk_bloom;
        }
        px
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
pub fn sift_r3_pend_del_tail_suffix(
    rel: &HostRel,
    part_id: u64,
    s: &CPendDelSnap,
    prefix: &[CPendDelRec],
) -> Result<Option<Vec<CPendDelRec>>, SiftError> {
    if s.tail_blk == INVALID_BLOCK_NUMBER {
        return Ok(Some(Vec::new()));
    }
    let mut page_buf = AlignedPage::zero();
    sift_r3_del_pd_read_page_try(rel, s.tail_blk, part_id as u32, &mut page_buf)?;
    let pd = pd_hdr(&page_buf.0);
    let nrecs = pd.nrecs;
    let held = pd_held(&page_buf.0) as u16;
    let (wait, next_blk) = (pd.flags & SIFT_PEND_DEL_WAIT_MASK, pd.next_or_prev_blk);
    let lsn = slab_page_lsn(&page_buf.0);
    if lsn == s.tail_lsn
        && nrecs == s.tail_nrecs
        && held == s.tail_held
        && next_blk == s.tail_next_blk
        && wait == s.tail_wait
    {
        return Ok(Some(Vec::new()));
    }
    if (pd.flags & SIFT_PEND_DEL_SETTLED) != 0
        || wait != s.tail_wait
        || next_blk != s.tail_next_blk
        || nrecs < s.tail_nrecs
        || held < s.tail_held
        || prefix.len() < usize::from(s.tail_nrecs)
    {
        return Ok(None);
    }
    let mut decoded = decode_pending(&page_buf.0, nrecs as usize, s.tail_blk, part_id)?;
    let tail = s.tail_nrecs as usize;
    if !prefix.ends_with(&decoded[..tail]) {
        return Ok(None);
    }
    Ok(Some(decoded.split_off(tail)))
}
pub fn sift_r3_pend_del_settleable(
    rel: &sift_abi::HostRel,
    part_id: u64,
    pages: &[u32],
    nsettle: c_int,
) -> Result<(c_int, usize), SiftError> {
    let mut nrecs: c_int = 0;
    let mut k = 0;
    let mut page_buf = AlignedPage::zero();
    let hdr_sz = core::mem::size_of::<CPendDelPageData>();
    for (idx, &blk) in pages.iter().enumerate() {
        sift_r3_del_pd_read_page_try(rel, blk, part_id as u32, &mut page_buf)?;
        let pd = pd_hdr(&page_buf.0);
        let page = &page_buf.0;
        let held = pd_held(page);
        let start = 24 + hdr_sz;
        let recs =
            crate::storage::abi::plain::records::<CPendDelRec>(&page[start..start + held * size_of::<CPendDelRec>()])?;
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
    Ok((nrecs, k))
}
