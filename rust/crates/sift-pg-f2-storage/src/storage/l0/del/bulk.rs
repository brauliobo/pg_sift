use crate::f2::manifest::col_delta_idx::CSiftCdRemapMap;
use crate::f2::storage::abi::base::{CPartDesc, CPendDelRec};
use crate::f2::storage::common::{
    limit_err, raw_slice, raw_slice_mut, scope_alloc, scope_alloc_huge,
};
use crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir;
use crate::f2::storage::l0::del::delete::{
    CandSet, sift_r3_del_drop_aborted, sift_r3_del_locate_with_cs, sift_r3_del_unresolved_waiting,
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
use sift_abi::HostRel;
use sift_f2_l0::del_route::{
    count_unresolved, dv_delta_updated_section_flags, lf_view_raced, part_may_hold_dels,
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

pub unsafe fn sift_rs_del_combine_recs(
    pend: *const CPendDelRec,
    npend: c_int,
    recs_in: *const CPendDelRec,
    n_in: c_int,
    recs_out: &mut *mut CPendDelRec,
    keep_out: &mut *mut CPendDelRec,
    nkeep_out: &mut c_int,
    running_out: &mut *mut bool,
    out_n: &mut c_int,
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

pub unsafe fn sift_rs_del_unresolved_waiting_alloc(
    recs: *const CPendDelRec,
    n: c_int,
    done: *const bool,
    running: *const bool,
    wait: u16,
    budget_spent: bool,
    out_ptr: &mut *mut CPendDelRec,
    out_n: &mut c_int,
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

pub(super) struct PartLocateHit {
    pub nm: c_int,
    pub mk: *mut CDvMark,
    pub dead_rows: *const CDvImage,
    pub ngranules: u32,
    pub grows: *mut u16,
    pub unaborted: bool,
}

pub(super) unsafe fn sift_rs_del_locate_part_with_cs(
    rel: *mut HostRel,
    d: *const CPartDesc,
    part_id: u64,
    cs: &CandSet<'_>,
    tid_min: u64,
    tid_max: u64,
    done: *mut bool,
    rm: *const CSiftCdRemapMap,
    mut unaborted: bool,
) -> Result<PartLocateHit, sift_host::SiftError> {
    unsafe {
        let mut part = ptr::null_mut();
        sift_pg_base::host_result!(sift_r3_part_open_desc(rel, d, part_id as u32, &mut part))?;
        let mut dir = ptr::null_mut();
        sift_pg_base::host_result!(sift_r3_part_granule_dir(rel, part, &mut dir))?;
        let ng = (&*part).hdr.ngranules;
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
            sift_r3_dv_image_read(rel, d, grows, &mut unaborted, &mut dead)?;
        }
        let (mk, nm) = sift_r3_del_locate_with_cs(
            rel,
            part,
            dir,
            cs,
            tid_min,
            tid_max,
            done,
            dead.cast_const(),
            rm,
        )?;
        Ok(PartLocateHit {
            nm,
            mk,
            dead_rows: dead.cast_const(),
            ngranules: ng,
            grows,
            unaborted,
        })
    }
}

pub unsafe fn sift_rs_del_locate_part(
    rel: *mut HostRel,
    d: *const CPartDesc,
    part_id: u64,
    recs: *const CPendDelRec,
    n: c_int,
    done: *mut bool,
    mk_out: &mut *mut CDvMark,
    dead_out: *mut *const CDvImage,
    rm: *const c_void,
    ngranules_out: &mut u32,
    grows_out: &mut *mut u16,
    unaborted_out: &mut bool,
    nm_out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let cs = CandSet::build(sift_pg_base::guard::opt_slice(recs, n.max(0) as usize));
        let hit = sift_rs_del_locate_part_with_cs(
            rel,
            d,
            part_id,
            &cs,
            0,
            0,
            done,
            rm.cast(),
            *unaborted_out,
        )?;
        *mk_out = hit.mk;
        *dead_out = hit.dead_rows;
        *ngranules_out = hit.ngranules;
        *grows_out = hit.grows;
        *unaborted_out = hit.unaborted;
        *nm_out = hit.nm;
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
        sift_pg_base::host_result!(sift_r3_dv_write_delta(rel, d, append))?;
        let sflags = u32::from(SIFT_PART_DESC_DV_TAIL_KNOWN | SIFT_PART_DESC_HAS_DELTA_TAIL);
        {
            let cur = *desc_u32_mut(d.cast_mut(), DESC_SEC_FLAGS_OFF);
            if let Some(next_flags) =
                dv_delta_updated_section_flags(cur, sflags, SIFT_PART_DESC_DV_META.into())
            {
                let idx = *nupdated as usize;
                let dst = updated.add(idx);
                sift_pg_base::guard::copy_opt(d.cast::<u8>(), dst.cast::<u8>(), 312);
                *desc_u32_mut(dst, DESC_SEC_FLAGS_OFF) = next_flags;
                *nupdated = (idx + 1) as i32;
            }
        }
        Ok(())
    }
}

pub unsafe fn sift_rs_del_lf_raced(
    now_manifest_blk: u32,
    v_manifest_blk: u32,
    now_manifest_gen: u64,
    v_manifest_gen: u64,
    now_tail_blk: u32,
    v_tail_blk: u32,
    now_l0_head: u32,
    check_pd: bool,
    now_pd_head: u32,
    v_pd_head: u32,
    now_flags: u32,
    v_flags: u32,
    is_index: bool,
    now_tail_seq: u64,
    v_tail_seq: u64,
    now_cd_appends: u64,
    v_cd_appends: u64,
    raced_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let r = lf_view_raced(
        now_manifest_blk,
        v_manifest_blk,
        now_manifest_gen,
        v_manifest_gen,
        now_tail_blk,
        v_tail_blk,
        now_l0_head,
        INVALID_BLOCK_NUMBER,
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
    );
    unsafe { crate::f2::storage::common::write_opt(raced_out, r) };
    Ok(())
}
