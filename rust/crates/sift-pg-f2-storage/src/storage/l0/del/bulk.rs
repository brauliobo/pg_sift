use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec};
use crate::f2::storage::common::{
    limit_err, raw_slice, raw_slice_mut, scope_alloc, scope_alloc_huge,
};
use crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir;
use crate::f2::storage::l0::del::delete::{
    SiftR3DelLocateArgs, sift_r3_del_drop_aborted, sift_r3_del_locate,
    sift_r3_del_unresolved_waiting,
};
use crate::f2::storage::l0::del::{
    INVALID_BLOCK_NUMBER, SIFT_PEND_DEL_WAIT_INDEX, SIFT_PEND_DEL_WAIT_SLAB,
    sift_r3_pend_del_unpair,
};
use crate::f2::storage::l0::delvec::dv::CDvImage;
use crate::f2::storage::l0::delvec::v2_append::sift_r3_dv_write_delta;
use crate::f2::storage::l0::delvec::{
    CDvAppend, CDvMark, DESC_DV_BLK_OFF, DESC_SEC_FLAGS_OFF, SIFT_PART_DESC_DV_META,
    SIFT_PART_DESC_DV_TAIL_KNOWN, SIFT_PART_DESC_HAS_DELTA_TAIL, desc_u32_mut,
    sift_r3_dv_image_read,
};
use crate::f2::storage::part::base::sift_r3_part_open_desc;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_l0::del_route::{
    LfViewRacedArgs, count_unresolved, dv_delta_updated_section_flags, lf_view_raced,
    part_may_hold_dels,
};
pub unsafe fn sift_rs_del_part_may_hold(
    recs: *const CPendDelRec,
    n: c_int,
    done: *const bool,
    tid_min: u64,
    tid_max: u64,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nu = n.max(0) as usize;
        let (rs, ds) = (raw_slice(recs, nu), raw_slice(done, nu));
        let tids: Vec<u64> = rs.iter().map(|r| r.tid).collect();
        let may = part_may_hold_dels(&tids, ds, tid_min, tid_max);
        {
            if let Some(p) = out.as_mut() {
                *p = may;
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsDelCombineRecsArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub pend: *const CPendDelRec,
    pub npend: c_int,
    pub recs_in: *const CPendDelRec,
    pub n_in: c_int,
    pub recs_out: &'a0 mut *mut CPendDelRec,
    pub keep_out: &'a1 mut *mut CPendDelRec,
    pub nkeep_out: &'a2 mut c_int,
    pub running_out: &'a3 mut *mut bool,
    pub out_n: &'a4 mut c_int,
}
pub unsafe fn sift_rs_del_combine_recs(
    SiftRsDelCombineRecsArgs {
        pend,
        npend,
        recs_in,
        n_in,
        recs_out,
        keep_out,
        nkeep_out,
        running_out,
        out_n,
    }: SiftRsDelCombineRecsArgs<'_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let total = (n_in as i64) + (npend as i64);
        if total >= i64::from(i32::MAX) {
            return Err(limit_err(
                format!(
                    "sift: a bulk delete of {n_in} rows meets {npend} pending deletes, more than {}",
                    i32::MAX - 1
                ),
                "Delete the rows in smaller batches.",
            ));
        }
        let tot_u = total.max(0) as usize;
        let rec_bytes = tot_u.max(1) * core::mem::size_of::<CPendDelRec>();
        let recs_ptr = scope_alloc_huge(rec_bytes)?.cast::<CPendDelRec>();
        let np = npend.max(0) as usize;
        let ni = n_in.max(0) as usize;
        let dst = raw_slice_mut(recs_ptr, tot_u);
        if np > 0 {
            dst[..np].copy_from_slice(raw_slice(pend, np));
        }
        if ni > 0 {
            dst[np..np + ni].copy_from_slice(raw_slice(recs_in, ni));
        }
        let mut unp = 0;
        sift_r3_pend_del_unpair(recs_ptr, tot_u as i32, 0, keep_out, nkeep_out, &mut unp)?;
        let run_ptr =
            scope_alloc_huge((unp.max(1) as usize) * core::mem::size_of::<bool>())?.cast::<bool>();
        let mut out_cnt = 0;
        sift_r3_del_drop_aborted(recs_ptr, unp, run_ptr, &mut out_cnt)?;
        *recs_out = recs_ptr;
        *running_out = run_ptr;
        *out_n = out_cnt;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsDelUnresolvedWaitingAllocArgs<'a0, 'a1> {
    pub recs: *const CPendDelRec,
    pub n: c_int,
    pub done: *const bool,
    pub running: *const bool,
    pub wait: u16,
    pub budget_spent: bool,
    pub out_ptr: &'a0 mut *mut CPendDelRec,
    pub out_n: &'a1 mut c_int,
}
pub unsafe fn sift_rs_del_unresolved_waiting_alloc(
    SiftRsDelUnresolvedWaitingAllocArgs {
        recs,
        n,
        done,
        running,
        wait,
        budget_spent,
        out_ptr,
        out_n,
    }: SiftRsDelUnresolvedWaitingAllocArgs<'_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let nu = n.max(0) as usize;
        let nun = count_unresolved(raw_slice(done, nu));
        if nun == 0 {
            *out_n = 0;
            return Ok(());
        }
        let keep_all =
            budget_spent || (wait & (SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB)) != 0;
        let buf =
            scope_alloc_huge(nun * core::mem::size_of::<CPendDelRec>())?.cast::<CPendDelRec>();
        let cnt = sift_r3_del_unresolved_waiting(recs, n, done, running, keep_all, buf);
        *out_ptr = buf;
        *out_n = cnt;
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsDelLocatePartArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub rel: *mut HostRel,
    pub d: *const CPartDesc,
    pub part_id: u64,
    pub recs: *const CPendDelRec,
    pub n: c_int,
    pub done: *mut bool,
    pub mk_out: &'a0 mut *mut CDvMark,
    pub dead_out: *mut *const CDvImage,
    pub rm: *const c_void,
    pub ngranules_out: &'a1 mut u32,
    pub grows_out: &'a2 mut *mut u16,
    pub unaborted_out: &'a3 mut bool,
    pub nm_out: &'a4 mut c_int,
}
pub unsafe fn sift_rs_del_locate_part(
    SiftRsDelLocatePartArgs {
        rel,
        d,
        part_id,
        recs,
        n,
        done,
        mk_out,
        dead_out,
        rm,
        ngranules_out,
        grows_out,
        unaborted_out,
        nm_out,
    }: SiftRsDelLocatePartArgs<'_, '_, '_, '_, '_>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut part = ptr::null_mut();
        let mut eb = SiftErrBuf::default();
        let st = sift_r3_part_open_desc(rel, d, part_id as u32, &mut part, &mut eb);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        let mut dir = ptr::null_mut();
        let st2 = sift_r3_part_granule_dir(rel, part, &mut dir, &mut eb);
        sift_pg_base::pg::error::check_status(st2, &eb)?;
        let ng = *part.byte_add(48).cast::<u32>();
        let grows = scope_alloc((ng.max(1) as usize) * 2, false)?.cast::<u16>();
        let dir_bytes = raw_slice(dir.cast::<u8>(), (ng as usize) * 64);
        let dst = raw_slice_mut(grows, ng as usize);
        for (g, slot) in dst.iter_mut().enumerate() {
            let off = g * 64 + 12;
            *slot = u16::from_ne_bytes([dir_bytes[off], dir_bytes[off + 1]]);
        }
        let dv_blk = *desc_u32_mut(d.cast_mut(), DESC_DV_BLK_OFF);
        let mut dead = ptr::null_mut();
        if dv_blk != INVALID_BLOCK_NUMBER {
            sift_r3_dv_image_read(rel, d, grows, unaborted_out, &mut dead)?;
        }
        let mut nm = 0;
        sift_r3_del_locate(SiftR3DelLocateArgs {
            rel,
            part,
            dir,
            recs,
            n,
            done,
            marks_out: mk_out,
            base: dead.cast_const(),
            rm,
            out_n: &mut nm,
        })?;
        *ngranules_out = ng;
        *grows_out = grows;
        *dead_out = dead.cast_const();
        *nm_out = nm;
        Ok(())
    }
}
pub unsafe fn sift_rs_del_apply_dv_delta(
    rel: *mut HostRel,
    d: *const CPartDesc,
    append: *const CDvAppend,
    updated: *mut CPartDesc,
    nupdated: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut eb = SiftErrBuf::default();
        let st = sift_r3_dv_write_delta(rel, d, append, &mut eb);
        sift_pg_base::pg::error::check_status(st, &eb)?;
        let sflags = u32::from(SIFT_PART_DESC_DV_TAIL_KNOWN | SIFT_PART_DESC_HAS_DELTA_TAIL);
        {
            let cur = *desc_u32_mut(d.cast_mut(), DESC_SEC_FLAGS_OFF);
            if let Some(next_flags) =
                dv_delta_updated_section_flags(cur, sflags, SIFT_PART_DESC_DV_META.into())
            {
                let idx = *nupdated as usize;
                let dst = updated.add(idx);
                ptr::copy_nonoverlapping(d.cast::<u8>(), dst.cast::<u8>(), 312);
                *desc_u32_mut(dst, DESC_SEC_FLAGS_OFF) = next_flags;
                *nupdated = (idx + 1) as i32;
            }
        }
        Ok(())
    }
}
#[derive(Debug)]
pub struct SiftRsDelLfRacedArgs<'a0> {
    pub now_manifest_blk: u32,
    pub v_manifest_blk: u32,
    pub now_manifest_gen: u64,
    pub v_manifest_gen: u64,
    pub now_tail_blk: u32,
    pub v_tail_blk: u32,
    pub now_l0_head: u32,
    pub check_pd: bool,
    pub now_pd_head: u32,
    pub v_pd_head: u32,
    pub now_flags: u32,
    pub v_flags: u32,
    pub is_index: bool,
    pub now_tail_seq: u64,
    pub v_tail_seq: u64,
    pub now_cd_appends: u64,
    pub v_cd_appends: u64,
    pub raced_out: &'a0 mut bool,
}
pub unsafe fn sift_rs_del_lf_raced(
    SiftRsDelLfRacedArgs {
        now_manifest_blk,
        v_manifest_blk,
        now_manifest_gen,
        v_manifest_gen,
        now_tail_blk,
        v_tail_blk,
        now_l0_head,
        check_pd,
        now_pd_head,
        v_pd_head,
        now_flags,
        v_flags,
        is_index,
        now_tail_seq,
        v_tail_seq,
        now_cd_appends,
        v_cd_appends,
        raced_out,
    }: SiftRsDelLfRacedArgs<'_>,
) -> Result<(), sift_host::SiftError> {
    let r = lf_view_raced(LfViewRacedArgs {
        now_manifest_blk,
        v_manifest_blk,
        now_manifest_gen,
        v_manifest_gen,
        now_tail_blk,
        v_tail_blk,
        now_l0_head,
        invalid_blk: INVALID_BLOCK_NUMBER,
        check_pd,
        now_pd_head,
        v_pd_head,
        now_flags,
        v_flags,
        is_index,
        now_tail_seq,
        v_tail_seq,
        now_cd_appends,
        v_cd_appends,
    });
    unsafe { crate::f2::storage::common::write_opt(raced_out, r) };
    Ok(())
}
