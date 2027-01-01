use super::pend::stamp::sift_r3_pend_del_unpair;
use crate::f2::manifest::col_delta_idx::CSiftCdRemapMap;
use crate::f2::storage::abi::base::CPendDelRec;
use crate::f2::storage::common::{limit_err, raw_slice, raw_slice_mut, scope_alloc, scope_alloc_huge};
use crate::f2::storage::granule::part::read_exports::sift_r3_part_granule_dir;
use crate::f2::storage::l0::del::delete::{CandSet, sift_r3_del_drop_aborted, sift_r3_del_locate_with_cs};
use crate::f2::storage::l0::del::{INVALID_BLOCK_NUMBER, SIFT_PEND_DEL_WAIT_INDEX, SIFT_PEND_DEL_WAIT_SLAB};
use crate::f2::storage::l0::delvec::dv::CDvImage;
use crate::f2::storage::l0::delvec::v2_append::sift_r3_dv_write_delta;
use crate::f2::storage::l0::delvec::{
    CDvAppend, CDvMark, SIFT_PART_DESC_DV_META, SIFT_PART_DESC_DV_TAIL_KNOWN, SIFT_PART_DESC_HAS_DELTA_TAIL,
    sift_r3_dv_image_read,
};
use crate::f2::storage::part::base::sift_r3_part_open_desc;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_f2_l0::del_route::{count_unresolved, dv_delta_updated_section_flags, lf_view_raced};
use sift_pg_base::abi::sift_types::CSiftPartDesc;

pub(super) struct CombinedRecs<'a> {
    pub recs: &'a [CPendDelRec],
    pub keep: &'a [CPendDelRec],
    pub running: &'a [bool],
}

pub(super) unsafe fn combine_recs<'a>(
    pend: &'a [CPendDelRec],
    recs_in: &'a [CPendDelRec],
) -> Result<CombinedRecs<'a>, sift_host::SiftError> {
    unsafe {
        let (npend, n_in) = (pend.len(), recs_in.len());
        let total = npend + n_in;
        if total >= i32::MAX as usize {
            return Err(limit_err(
                format!("sift: a bulk delete of {n_in} rows meets {npend} pending deletes, more than {}", i32::MAX - 1),
                "Delete the rows in smaller batches.",
            ));
        }

        let rec_bytes = total.max(1) * core::mem::size_of::<CPendDelRec>();
        let recs_ptr = scope_alloc_huge(rec_bytes)?.cast::<CPendDelRec>();
        sift_pg_base::guard::copy_opt(pend.as_ptr(), recs_ptr, npend);
        sift_pg_base::guard::copy_opt(recs_in.as_ptr(), recs_ptr.add(npend), n_in);
        let dst = raw_slice_mut(recs_ptr, total);
        let (keep, nkeep, unp) = sift_r3_pend_del_unpair(dst)?;

        let run_ptr = scope_alloc_huge(unp.max(1))?.cast::<bool>();
        let running = raw_slice_mut(run_ptr.cast::<core::mem::MaybeUninit<bool>>(), unp);
        let out_cnt = sift_r3_del_drop_aborted(&mut dst[..unp], running)?;
        Ok(CombinedRecs { recs: &dst[..out_cnt], keep: raw_slice(keep, nkeep), running: raw_slice(run_ptr, out_cnt) })
    }
}

pub(super) unsafe fn collect_unresolved_waiting<'a>(
    comb: &CombinedRecs<'a>,
    done: &[bool],
    wait: u16,
    budgeted: bool,
) -> Result<&'a [CPendDelRec], sift_host::SiftError> {
    unsafe {
        let budget_spent = budgeted && crate::f2::storage::root::pg_prims::sift_f2_pg_maint_step_budget_spent();
        let done = &done[..comb.recs.len()];
        let nun = count_unresolved(done);
        if nun == 0 {
            return Ok(&[]);
        }
        let keep_all = budget_spent || (wait & (SIFT_PEND_DEL_WAIT_INDEX | SIFT_PEND_DEL_WAIT_SLAB)) != 0;
        let buf = scope_alloc_huge(nun * core::mem::size_of::<CPendDelRec>())?.cast::<CPendDelRec>();

        let slots = raw_slice_mut(buf.cast::<core::mem::MaybeUninit<CPendDelRec>>(), nun);
        let mut cnt = 0;
        for (i, r) in comb.recs.iter().enumerate() {
            if !done[i] && (keep_all || comb.running[i]) {
                slots[cnt].write(*r);
                cnt += 1;
            }
        }
        Ok(raw_slice(buf, cnt))
    }
}

pub(super) struct PartLocateHit<'a> {
    pub marks: &'a [CDvMark],
    pub dead_rows: Option<&'a CDvImage>,
    pub grows: &'a [u16],
    pub unaborted: bool,
}

pub(super) unsafe fn sift_rs_del_locate_part_with_cs(
    rel: &HostRel,
    d: &CSiftPartDesc,
    part_id: u64,
    cs: &CandSet<'_>,
    tid_min: u64,
    tid_max: u64,
    done: &mut [bool],
    rm: Option<&CSiftCdRemapMap>,
    visit: impl FnOnce(PartLocateHit<'_>) -> Result<c_int, sift_host::SiftError>,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let mut part = ptr::null_mut();
        sift_pg_base::host_result!(sift_r3_part_open_desc(
            rel.as_ptr(),
            ptr::from_ref(d).cast(),
            part_id as u32,
            &mut part
        ))?;
        let mut dir = ptr::null_mut();
        sift_pg_base::host_result!(sift_r3_part_granule_dir(rel.as_ptr(), part, &mut dir))?;
        let ng = (&*part).hdr().ngranules;
        let grows = scope_alloc((ng.max(1) as usize) * 2, false)?.cast::<u16>();
        let dir = raw_slice(dir, ng as usize);
        for (i, granule) in dir.iter().enumerate() {
            grows.add(i).write(granule.nrows);
        }
        let mut unaborted = false;
        let mut dead = ptr::null_mut();
        if d.dv_blk != INVALID_BLOCK_NUMBER {
            sift_r3_dv_image_read(rel, ptr::from_ref(d).cast(), grows, &mut unaborted, &mut dead)?;
        }
        let (mk, nm) = sift_r3_del_locate_with_cs(rel, &*part, dir, cs, tid_min, tid_max, done, dead.as_ref(), rm)?;
        visit(PartLocateHit {
            marks: raw_slice(mk, nm as usize),
            dead_rows: dead.as_ref(),
            grows: raw_slice(grows, ng as usize),
            unaborted,
        })
    }
}

pub unsafe fn sift_rs_del_apply_dv_delta(
    rel: &HostRel,
    d: &CSiftPartDesc,
    append: *const CDvAppend,
    updated: &mut Vec<CSiftPartDesc>,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_base::host_result!(sift_r3_dv_write_delta(rel.as_ptr(), ptr::from_ref(d).cast(), append))? };
    let sflags = u32::from(SIFT_PART_DESC_DV_TAIL_KNOWN | SIFT_PART_DESC_HAS_DELTA_TAIL);
    if let Some(section_flags) = dv_delta_updated_section_flags(d.section_flags, sflags, SIFT_PART_DESC_DV_META.into())
    {
        updated.push(CSiftPartDesc { section_flags, ..*d });
    }
    Ok(())
}

pub fn sift_rs_del_lf_raced(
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
