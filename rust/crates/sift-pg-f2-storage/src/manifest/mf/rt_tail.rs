//! Format 2 PartTail I/O, paired plan snapshot hydration, and in-place tail updates
//! (replacing `src/host_pg/core_f2_mf_tail_pg.c`).

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::edit::build_in_place_tail_xlog_rec;
use sift_f2_manifest::edit::eval_tail_chain_move;
use sift_f2_manifest::edit::part_list_contains_gen_via;
use sift_f2_manifest::edit::plan_needs_hydration_all;
use sift_f2_manifest::edit::snapshot_entries_match_slice;
use sift_f2_manifest::tree_tail::eval_widen_l0_bounds;
use sift_f2_manifest::tree_tail::summarize_plan_tail_stats;
use sift_f2_manifest::wire::{
    SiftColDeltaAnchor, SiftColMetaPageData, SiftL0Bounds, SiftPartitionEntry,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::SiftError;

use crate::c::CAbiHost;
use crate::f2::manifest::tail_xlog::CSiftXlPartTailSet;
use crate::f2::manifest::try_alloc;
use crate::manifest::CSiftPartTailView;
use crate::manifest::aux::sift_part_tail_decode_page;
use crate::manifest::core_io::sift_page_sum_ok;
use crate::manifest::fsm::rt_struct::page_lsn;
use crate::manifest::mf::io::CSiftManifestEdit;
use crate::manifest::mf::io::CSiftPlanTailStats;
use crate::manifest::mf::io::PublishGuard;
use crate::manifest::mf::io::SIFT_F2_FMT_2_3;
use crate::manifest::mf::io::SIFT_PART_TAIL_VER;
use crate::manifest::mf::io::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::manifest::mf::io::SIFT_PT_PART_TAIL;
use crate::manifest::mf::io::disk_tail_blk;
use crate::manifest::mf::io::free_opt;
use crate::manifest::mf::io::is_tail_backed;
use crate::manifest::mf::io::rel_name_str;
#[cfg(feature = "testing")]
use crate::manifest::mf::io::sift_f2_note_plan_tail_hydration;
use crate::manifest::mf::io::sift_mf_pg_cddir_load_try;
use crate::manifest::mf::io::sift_mf_pg_page_expect_snap_try;
use crate::manifest::mf::io::sift_mf_pg_part_appends;
use crate::manifest::mf::io::sift_mf_pg_part_lock_held;
use crate::manifest::mf::io::sift_mf_pg_phase_visit;
use crate::manifest::mf::io::sift_mf_pg_plan_cache_get_try;
use crate::manifest::mf::io::sift_mf_pg_plan_match_cb_try;
use crate::manifest::mf::io::sift_mf_pg_plan_snap_cache_stats;
use crate::manifest::mf::io::sift_mf_pg_plan_snap_clone_try;
use crate::manifest::mf::io::sift_mf_pg_plan_snap_view;
use crate::manifest::mf::io::sift_mf_pg_standby_recycled;
use crate::manifest::mf::io::sift_mf_pg_standby_recycled_cd;
use crate::manifest::mf::io::sift_mf_pg_test_fault_try;
use crate::manifest::mf::io::sift_mf_pg_write_part_tail_xlog_try;
use crate::manifest::mf::rt_parts::read_col_delta_inner;
use crate::manifest::mf::rt_read::StructReadGuard;
use crate::manifest::mf::rt_read::collect_range_inner;
use crate::manifest::mf::rt_read::find_key_at_inner;
use crate::manifest::mf::rt_read::mf_read_meta_inner;
use crate::manifest::mf::rt_write::manifest_commit_inner;
use crate::manifest::ops::sift_rs_mf_leaf_search;
use crate::manifest::ops::sift_rs_part_tail_validate_payload;
use crate::manifest::pg_io::BUFFER_LOCK_EXCLUSIVE;
use crate::manifest::pg_io::BUFFER_LOCK_SHARE;
use crate::manifest::pg_io::PgBuf;
use crate::manifest::pg_io::pg_call_res;
use crate::manifest::pg_io::sift_f2_pg_col_meta_read_try;
use crate::manifest::pg_io::sift_f2_pg_recovery;

fn serialization_err(msg: String, hint: &str) -> SiftError {
    if hint.is_empty() {
        SiftError::Serialization { msg }
    } else {
        SiftError::HostSqlState {
            sqlstate: sift_col_am::am_orch::make_sqlstate(b'4', b'0', b'0', b'0', b'1') as u32,
            msg,
            detail: String::new(),
            hint: hint.to_owned(),
        }
    }
}

pub fn part_tail_page_check_inner(
    rel: *mut sift_abi::HostRel,
    page: &[u8; BLCKSZ],
    blk: u32,
    part_id: u32,
    snap_manifest_ver: u64,
) -> Result<*const c_char, SiftError> {
    unsafe {
        host_result!(sift_mf_pg_page_expect_snap_try(
            rel,
            page.as_ptr(),
            blk,
            SIFT_PT_PART_TAIL,
            0,
            part_id,
            snap_manifest_ver
        ))
    }?;
    if !unsafe { sift_page_sum_ok(page.as_ptr()) } {
        let lsn = unsafe { page_lsn(page.as_ptr()) };
        if unsafe { sift_mf_pg_standby_recycled(rel, blk, lsn, snap_manifest_ver) } {
            return Err(serialization_err(
                format!(
                    "sift index \"{}\": a partition tail page was recycled during the scan, retry",
                    rel_name_str(rel)
                ),
                "Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary.",
            ));
        }
        return Ok(c"a partition tail page does not match its checksum".as_ptr());
    }
    Ok(unsafe { sift_rs_part_tail_validate_payload(page.as_ptr()) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_tail_page_check(
    rel: *mut sift_abi::HostRel,
    page: *const c_char,
    blk: u32,
    part_id: u32,
    snap_manifest_ver: u64,
) -> *const c_char {
    pg_call_res(rel, || {
        let slice = unsafe { &*page.cast::<[u8; BLCKSZ]>() };
        part_tail_page_check_inner(rel, slice, blk, part_id, snap_manifest_ver)
    })
}

fn read_tail_page_inner(
    rel: *mut sift_abi::HostRel,
    blk: u32,
    part_id: u32,
    snap_manifest_ver: u64,
    out: &mut CSiftPartTailView,
) -> Result<(), SiftError> {
    let mut pg = [0u8; BLCKSZ];
    {
        let buf = PgBuf::read(rel, blk, BUFFER_LOCK_SHARE)?;
        pg.copy_from_slice(unsafe { buf.bytes() });
    }
    let why = part_tail_page_check_inner(rel, &pg, blk, part_id, snap_manifest_ver)?;
    if !why.is_null() {
        let w = unsafe { core::ffi::CStr::from_ptr(why) }.to_string_lossy();
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {blk}: {w} (partition {part_id})."),
            detail: String::new(),
        });
    }
    unsafe { sift_part_tail_decode_page(pg.as_ptr(), blk, out) };
    Ok(())
}

fn read_legacy_tail_inner(
    rel: *mut sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    out: &mut CSiftPartTailView,
) -> Result<(), SiftError> {
    *out = CSiftPartTailView::none(false);
    out.l0_head = entry.l0_slab_blk;
    out.pd_head = entry.pend_del_blk;
    out.has_col_delta = (entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA) != 0;
    if out.has_col_delta {
        out.col_delta = read_col_delta_inner(rel, entry)?;
    }
    Ok(())
}

pub fn part_tail_read_captured_inner(
    rel: *mut sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    ver: u64,
    out: &mut CSiftPartTailView,
) -> Result<(), SiftError> {
    let blk = disk_tail_blk(entry);
    if !is_tail_backed(entry) {
        read_legacy_tail_inner(rel, entry, out)
    } else if blk == INVALID_BLOCK_NUMBER {
        *out = CSiftPartTailView::none(true);
        Ok(())
    } else {
        read_tail_page_inner(rel, blk, entry.part_id as u32, ver, out)
    }
}

pub(crate) unsafe fn sift_part_tail_read_captured(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    ver: u64,
    out: *mut CSiftPartTailView,
) {
    pg_call_res(rel, || {
        part_tail_read_captured_inner(rel, unsafe { &*entry }, ver, unsafe { &mut *out })
    });
}

fn lookup_current_entry(
    read: &crate::manifest::mf::io::CSiftStructRead,
    key_lo: &[u8; 40],
) -> Result<(u64, SiftPartitionEntry), SiftError> {
    let mut inl = ptr::null_mut();
    let mut ninl = 0i32;
    let meta = mf_read_meta_inner(read, Some((&mut inl, &mut ninl)))?;
    let ent = if !inl.is_null() {
        let idx = unsafe { sift_rs_mf_leaf_search(inl, ninl, key_lo.as_ptr()) as usize };
        let e = unsafe { *inl.add(idx) };
        unsafe { free_opt(inl) };
        e
    } else {
        find_key_at_inner(read.rel, &meta, Some(key_lo))?.0
    };
    Ok((meta.manifest_version, ent))
}

pub fn part_tail_read_chain_at_inner(
    read: &crate::manifest::mf::io::CSiftStructRead,
    entry: &mut SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: &mut CSiftPartTailView,
) -> Result<bool, SiftError> {
    if sift_f2_pg_recovery() && snap_manifest_ver != 0 {
        part_tail_read_captured_inner(read.rel, entry, snap_manifest_ver, out)?;
        return Ok(true);
    }
    let cur_ver = mf_read_meta_inner(read, None)?.manifest_version;
    if snap_manifest_ver == 0 || cur_ver != snap_manifest_ver {
        let (_, now) = lookup_current_entry(read, &entry.key_lo)?;
        let mv = eval_tail_chain_move(
            entry,
            &now,
            snap_manifest_ver,
            sift_f2_pg_recovery(),
            part_gen,
        );
        if mv == 1 {
            return Ok(false);
        }
        if mv == 2 {
            let rel_h = sift_host::RelHandle::from_raw(read.rel);
            let found = part_list_contains_gen_via(&CAbiHost, rel_h, &now, part_gen)?;
            if !found {
                return Ok(false);
            }
        }
        *entry = now;
    }
    part_tail_read_captured_inner(read.rel, entry, snap_manifest_ver, out)?;
    Ok(true)
}

pub unsafe fn sift_part_tail_read_chain_at(
    read: *const crate::manifest::mf::io::CSiftStructRead,
    entry: *mut SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: *mut CSiftPartTailView,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &*read;
        pg_call_res(r.rel, || {
            part_tail_read_chain_at_inner(r, &mut *entry, snap_manifest_ver, part_gen, &mut *out)
        })
    }
}

pub fn part_tail_read_chain_inner(
    rel: *mut sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: &mut CSiftPartTailView,
) -> Result<bool, SiftError> {
    let mut now = *entry;
    let guard = StructReadGuard::begin(rel)?;
    part_tail_read_chain_at_inner(guard.as_ref(), &mut now, snap_manifest_ver, part_gen, out)
}

pub unsafe fn sift_part_tail_read_chain(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: *mut CSiftPartTailView,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        pg_call_res(rel, || {
            part_tail_read_chain_inner(rel, &*entry, snap_manifest_ver, part_gen, &mut *out)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_tail_read_ver(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    snap_manifest_ver: u64,
    out: *mut CSiftPartTailView,
) -> bool {
    unsafe { sift_part_tail_read_chain(rel, entry, snap_manifest_ver, u64::MAX, out) }
}

pub fn part_tail_read_current_inner(
    read: &crate::manifest::mf::io::CSiftStructRead,
    entry: &SiftPartitionEntry,
    out: &mut CSiftPartTailView,
) -> Result<bool, SiftError> {
    let (ver, now) = lookup_current_entry(read, &entry.key_lo)?;
    if now.part_id != entry.part_id {
        return Ok(false);
    }
    part_tail_read_captured_inner(read.rel, &now, ver, out)?;
    Ok(true)
}

pub unsafe fn sift_part_tail_read_current(
    read: *const crate::manifest::mf::io::CSiftStructRead,
    entry: *const SiftPartitionEntry,
    out: *mut CSiftPartTailView,
) -> bool {
    let r = unsafe { &*read };
    pg_call_res(r.rel, || {
        part_tail_read_current_inner(r, unsafe { &*entry }, unsafe { &mut *out })
    })
}

pub fn part_tail_read_inner(
    rel: *mut sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    out: &mut CSiftPartTailView,
) -> Result<(), SiftError> {
    if !is_tail_backed(entry) {
        return read_legacy_tail_inner(rel, entry, out);
    }
    let tblk = disk_tail_blk(entry);
    if unsafe { sift_mf_pg_part_lock_held(rel, entry.part_id) } {
        if tblk == INVALID_BLOCK_NUMBER {
            *out = CSiftPartTailView::none(true);
            return Ok(());
        }
        return read_tail_page_inner(rel, tblk, entry.part_id as u32, 0, out);
    }
    let guard = StructReadGuard::begin(rel)?;
    if !part_tail_read_current_inner(guard.as_ref(), entry, out)? {
        if sift_f2_pg_recovery() || tblk != INVALID_BLOCK_NUMBER {
            return Err(serialization_err(
                format!(
                    "sift index \"{}\": partition {} changed during the scan, retry",
                    rel_name_str(rel),
                    entry.part_id
                ),
                "",
            ));
        }
        *out = CSiftPartTailView::none(true);
    }
    Ok(())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_tail_read(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    out: *mut CSiftPartTailView,
) {
    pg_call_res(rel, || {
        part_tail_read_inner(rel, unsafe { &*entry }, unsafe { &mut *out })
    });
}

pub(crate) unsafe fn cddir_handle_error_inner(
    rel: *mut sift_abi::HostRel,
    cd: *const SiftColDeltaAnchor,
    part_id: u32,
    snap_ver: u64,
    dir_blks: *mut u32,
    why: *const c_char,
) -> Result<(), SiftError> {
    unsafe { free_opt(dir_blks) };
    if why.is_null() {
        return Ok(());
    }
    if unsafe { sift_mf_pg_standby_recycled_cd(rel, cd, snap_ver) } {
        return Err(serialization_err(
            format!(
                "sift index \"{}\": a column delta directory page was recycled during the scan, retry",
                rel_name_str(rel)
            ),
            "",
        ));
    }
    let w = unsafe { core::ffi::CStr::from_ptr(why) }.to_string_lossy();
    Err(SiftError::CorruptIndex {
        msg: format!("{w} (partition {part_id})."),
        detail: String::new(),
    })
}

pub unsafe fn sift_f2_cddir_handle_error(
    rel: *mut sift_abi::HostRel,
    cd: *const SiftColDeltaAnchor,
    part_id: u32,
    snap_ver: u64,
    dir_blks: *mut u32,
    why: *const c_char,
) {
    pg_call_res::<(), _>(rel, || unsafe {
        cddir_handle_error_inner(rel, cd, part_id, snap_ver, dir_blks, why)
    });
}

/* ---- Plan snapshot hydration ---- */

#[derive(Copy, Clone, Eq, PartialEq)]
enum TailLoad {
    Stats,
    Inputs,
    Directory,
}

struct PlanView {
    ver: u64,
    nparts: i32,
    parts: *const SiftPartitionEntry,
    tails: *const CSiftPartTailView,
    cacheable: bool,
    stats_cached: bool,
    tail_appends: u64,
    stats: CSiftPlanTailStats,
}

fn plan_view(plan: *const c_void) -> PlanView {
    let (mut ver, mut nparts, mut tail_appends) = (0u64, 0i32, 0u64);
    let (mut parts, mut tails) = (ptr::null(), ptr::null());
    let (mut cacheable, mut stats_cached) = (false, false);
    let mut stats = CSiftPlanTailStats::default();
    unsafe {
        sift_mf_pg_plan_snap_view(
            plan,
            &mut ver,
            &mut nparts,
            &mut parts,
            &mut tails,
            &mut cacheable,
            &mut stats_cached,
            &mut tail_appends,
            &mut stats,
        );
    }
    PlanView {
        ver,
        nparts,
        parts,
        tails,
        cacheable,
        stats_cached,
        tail_appends,
        stats,
    }
}

fn plan_needs_hydration(
    pv: &PlanView,
    match_cb: *const c_void,
    arg: *mut sift_abi::HostF2Scan,
) -> Result<bool, SiftError> {
    let slice = if pv.nparts > 0 && !pv.parts.is_null() {
        unsafe { core::slice::from_raw_parts(pv.parts, pv.nparts as usize) }
    } else {
        &[]
    };
    if match_cb.is_null() {
        return Ok(plan_needs_hydration_all(slice));
    }
    for e in slice {
        let mut matched = false;
        unsafe { sift_mf_pg_plan_match_cb_try(e, match_cb, arg, &mut matched) }?;
        if matched && plan_needs_hydration_all(core::slice::from_ref(e)) {
            return Ok(true);
        }
    }
    Ok(false)
}

fn snapshot_entries_match(
    read: &crate::manifest::mf::io::CSiftStructRead,
    pv: &PlanView,
) -> Result<bool, SiftError> {
    let mut inl = ptr::null_mut();
    let mut ninl = 0i32;
    let meta = mf_read_meta_inner(read, Some((&mut inl, &mut ninl)))?;
    if meta.manifest_version == pv.ver {
        unsafe { free_opt(inl) };
        return Ok(true);
    }
    let plan_slice = if pv.nparts > 0 && !pv.parts.is_null() {
        unsafe { core::slice::from_raw_parts(pv.parts, pv.nparts as usize) }
    } else {
        &[]
    };
    if !inl.is_null() {
        let cur = unsafe { core::slice::from_raw_parts(inl, ninl as usize) };
        let m = snapshot_entries_match_slice(plan_slice, cur);
        unsafe { free_opt(inl) };
        Ok(m)
    } else {
        let (cur, _) = collect_range_inner(
            read.rel,
            meta.partdir_root_blk,
            meta.partdir_level as u16,
            None,
            None,
            false,
        )?;
        Ok(snapshot_entries_match_slice(plan_slice, &cur))
    }
}

fn read_plan_tails(
    rel: *mut sift_abi::HostRel,
    pv: &PlanView,
    mcxt: *mut sift_abi::HostMemCtx,
    mode: TailLoad,
    match_cb: *const c_void,
    arg: *mut sift_abi::HostF2Scan,
    tails: *mut CSiftPartTailView,
) -> Result<(), SiftError> {
    let n = pv.nparts.max(0) as usize;
    for (i, e) in unsafe { sift_pg_base::guard::opt_slice(pv.parts, n) }
        .iter()
        .enumerate()
    {
        let tv = unsafe { &mut *tails.add(i) };
        if !match_cb.is_null() {
            let mut matched = false;
            unsafe { sift_mf_pg_plan_match_cb_try(e, match_cb, arg, &mut matched) }?;
            if !matched {
                *tv = CSiftPartTailView::none(is_tail_backed(e));
                continue;
            }
        }
        part_tail_read_captured_inner(rel, e, pv.ver, tv)?;
        if mode != TailLoad::Stats {
            #[cfg(feature = "testing")]
            unsafe {
                sift_f2_note_plan_tail_hydration(tv)
            };
            let inputs_mode = mode == TailLoad::Inputs;
            let inputs = if inputs_mode && !arg.is_null() {
                unsafe { *arg.cast::<u64>() }
            } else {
                0
            };
            unsafe {
                host_result!(sift_mf_pg_cddir_load_try(
                    rel,
                    e.part_id as u32,
                    pv.ver,
                    tv,
                    mcxt,
                    inputs_mode,
                    inputs
                ))
            }?;
        }
    }
    Ok(())
}

fn plan_tails_inner(
    rel: *mut sift_abi::HostRel,
    plan_p: &mut *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
    mode: TailLoad,
    match_cb: *const c_void,
    arg: *mut sift_abi::HostF2Scan,
) -> Result<*mut CSiftPartTailView, SiftError> {
    if !(*plan_p).is_null() && mode != TailLoad::Stats {
        let pv = plan_view(*plan_p);
        if !plan_needs_hydration(&pv, match_cb, arg)? {
            let alloc_n = pv.nparts.max(1) as usize;
            let tails: *mut CSiftPartTailView = unsafe {
                try_alloc(mcxt, alloc_n * size_of::<CSiftPartTailView>(), true, false)?.cast()
            };
            read_plan_tails(rel, &pv, mcxt, mode, match_cb, arg, tails)?;
            return Ok(tails);
        }
    }
    let guard = StructReadGuard::begin(rel)?;
    let mut publish = PublishGuard::empty();
    let refresh = if (*plan_p).is_null() {
        let m = mf_read_meta_inner(guard.as_ref(), None)?;
        let mut matched = false;
        let mut new_plan = ptr::null();
        unsafe { sift_mf_pg_plan_cache_get_try(rel, &m, mcxt, true, &mut new_plan, &mut matched) }?;
        if matched {
            *plan_p = new_plan;
            false
        } else {
            true
        }
    } else {
        let pv = plan_view(*plan_p);
        let cur_ver = mf_read_meta_inner(guard.as_ref(), None)?.manifest_version;
        cur_ver != pv.ver
            && (mode == TailLoad::Stats || !snapshot_entries_match(guard.as_ref(), &pv)?)
    };
    if refresh {
        if guard.as_ref().meta == sift_abi::pg::INVALID_BUFFER {
            publish.acquire(rel, false)?;
        }
        let m = mf_read_meta_inner(guard.as_ref(), None)?;
        let mut new_plan = ptr::null();
        let mut dummy = false;
        unsafe { sift_mf_pg_plan_cache_get_try(rel, &m, mcxt, false, &mut new_plan, &mut dummy) }?;
        *plan_p = new_plan;
    }
    let pv = plan_view(*plan_p);
    let alloc_n = pv.nparts.max(1) as usize;
    let tails: *mut CSiftPartTailView =
        unsafe { try_alloc(mcxt, alloc_n * size_of::<CSiftPartTailView>(), true, false)?.cast() };
    read_plan_tails(rel, &pv, mcxt, mode, match_cb, arg, tails)?;
    Ok(tails)
}

pub(crate) unsafe fn sift_plan_hydrate_tails_matching(
    rel: *mut sift_abi::HostRel,
    plan_p: *mut *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
    match_cb: *const c_void,
    arg: *mut sift_abi::HostF2Scan,
) -> *mut CSiftPartTailView {
    pg_call_res(rel, || {
        plan_tails_inner(
            rel,
            unsafe { &mut *plan_p },
            mcxt,
            TailLoad::Directory,
            match_cb,
            arg,
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_hydrate_tails(
    rel: *mut sift_abi::HostRel,
    plan_p: *mut *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *mut CSiftPartTailView {
    unsafe { sift_plan_hydrate_tails_matching(rel, plan_p, mcxt, ptr::null(), ptr::null_mut()) }
}

fn plan_tail_appends(rel: *mut sift_abi::HostRel, pv: &PlanView) -> u64 {
    let mut sum = 0u64;
    let n = pv.nparts.max(0) as usize;
    for e in unsafe { sift_pg_base::guard::opt_slice(pv.parts, n) } {
        if disk_tail_blk(e) != INVALID_BLOCK_NUMBER {
            sum = sum.wrapping_add(unsafe { sift_mf_pg_part_appends(rel, e.part_id as u32) });
        }
    }
    sum
}

fn plan_manifest_matches_shm(rel: *mut sift_abi::HostRel, ver: u64) -> Result<bool, SiftError> {
    let m = sift_pg_base::guard::host_out(SiftColMetaPageData::default(), |output, eb| unsafe {
        sift_f2_pg_col_meta_read_try(rel, output, eb)
    })?;
    Ok(m.manifest_version == ver)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_tail_stats(
    rel: *mut sift_abi::HostRel,
    plan_p: *mut *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> CSiftPlanTailStats {
    pg_call_res(rel, || {
        let cached = unsafe { *plan_p };
        let cv = plan_view(cached);
        let appends = if cv.cacheable {
            plan_tail_appends(rel, &cv)
        } else {
            0
        };
        if cv.cacheable
            && cv.stats_cached
            && cv.tail_appends == appends
            && plan_manifest_matches_shm(rel, cv.ver)?
        {
            return Ok(cv.stats);
        }
        let mut owned = ptr::null_mut();
        let tails = if !cv.tails.is_null() {
            cv.tails
        } else {
            owned = plan_tails_inner(
                rel,
                unsafe { &mut *plan_p },
                mcxt,
                TailLoad::Stats,
                ptr::null(),
                ptr::null_mut(),
            )?;
            owned.cast_const()
        };
        let pv = plan_view(unsafe { *plan_p });
        let n = pv.nparts.max(0) as usize;
        let parts_s = if n > 0 {
            unsafe { core::slice::from_raw_parts(pv.parts, n) }
        } else {
            &[]
        };
        let items: Vec<(u64, u32, u32, bool)> = (0..n)
            .map(|i| {
                let tv = unsafe { &*tails.add(i) };
                (
                    parts_s[i].total_rows,
                    tv.l0_head,
                    tv.pd_head,
                    tv.has_col_delta,
                )
            })
            .collect();
        let (has_l0, addr_frac) = summarize_plan_tail_stats(&items);
        unsafe { free_opt(owned) };
        let stats = CSiftPlanTailStats {
            addr_frac,
            has_l0,
            _pad: [0; 7],
        };
        if cv.cacheable
            && unsafe { *plan_p } == cached
            && appends == plan_tail_appends(rel, &cv)
            && plan_manifest_matches_shm(rel, cv.ver)?
        {
            unsafe { sift_mf_pg_plan_snap_cache_stats(cached.cast_mut(), appends, stats) };
        }
        Ok(stats)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_has_l0(
    rel: *mut sift_abi::HostRel,
    plan_p: *mut *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) -> bool {
    unsafe { sift_plan_tail_stats(rel, plan_p, mcxt) }.has_l0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_hydrated_get_matching(
    rel: *mut sift_abi::HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
    match_cb: *const c_void,
    arg: *mut sift_abi::HostF2Scan,
) -> *const c_void {
    pg_call_res(rel, || {
        let mut plan = ptr::null();
        let tails = plan_tails_inner(rel, &mut plan, mcxt, TailLoad::Directory, match_cb, arg)?;
        sift_pg_base::guard::host_out(ptr::null(), |output, eb| unsafe {
            sift_mf_pg_plan_snap_clone_try(plan, tails, mcxt, output, eb)
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_hydrated_get(
    rel: *mut sift_abi::HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const c_void {
    unsafe { sift_plan_hydrated_get_matching(rel, mcxt, ptr::null(), ptr::null_mut()) }
}

pub unsafe fn sift_plan_ensure_inputs(
    rel: *mut sift_abi::HostRel,
    plan_p: *mut *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
    inputs: u64,
) {
    pg_call_res(rel, || {
        sift_mf_pg_phase_visit(25);
        let cur = unsafe { *plan_p };
        if !plan_view(cur).tails.is_null() {
            return Ok(());
        }
        let mut inp = inputs;
        let tails = if inputs == u64::MAX {
            plan_tails_inner(
                rel,
                unsafe { &mut *plan_p },
                mcxt,
                TailLoad::Directory,
                ptr::null(),
                ptr::null_mut(),
            )?
        } else {
            plan_tails_inner(
                rel,
                unsafe { &mut *plan_p },
                mcxt,
                TailLoad::Inputs,
                ptr::null(),
                (&raw mut inp).cast(),
            )?
        };
        let copy = sift_pg_base::guard::host_out(ptr::null(), |output, eb| unsafe {
            sift_mf_pg_plan_snap_clone_try(*plan_p, tails, mcxt, output, eb)
        })?;
        unsafe { *plan_p = copy };
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_plan_ensure_hydrated(
    rel: *mut sift_abi::HostRel,
    plan_p: *mut *const c_void,
    mcxt: *mut sift_abi::HostMemCtx,
) {
    unsafe { sift_plan_ensure_inputs(rel, plan_p, mcxt, u64::MAX) };
}

/* ---- In-place PartTail updates ---- */

#[allow(clippy::too_many_arguments)]
pub(crate) fn update_in_place_inner(
    rel: *mut sift_abi::HostRel,
    part_id: u64,
    tail_blk: u32,
    set_l0: bool,
    l0_head: u32,
    l0_pages: u32,
    l0_rows: u64,
    set_pd: bool,
    pd_head: u32,
    pd_pages: u32,
    pd_recs: u64,
    set_cd: bool,
    cd: Option<SiftColDeltaAnchor>,
    set_l0_bounds: bool,
    l0_bounds: Option<SiftL0Bounds>,
) -> Result<(), SiftError> {
    let buf = PgBuf::read(rel, tail_blk, BUFFER_LOCK_EXCLUSIVE)?;
    let page_slice = unsafe { &*buf.page.cast::<[u8; BLCKSZ]>() };
    let why = part_tail_page_check_inner(rel, page_slice, tail_blk, part_id as u32, 0)?;
    if !why.is_null() {
        let w = unsafe { core::ffi::CStr::from_ptr(why) }.to_string_lossy();
        return Err(SiftError::CorruptIndex {
            msg: format!("Block {tail_blk}: {w} (partition {part_id})."),
            detail: String::new(),
        });
    }
    let core_rec = build_in_place_tail_xlog_rec(
        page_slice,
        tail_blk,
        part_id as u32,
        set_l0,
        l0_head,
        l0_pages,
        l0_rows,
        set_pd,
        pd_head,
        pd_pages,
        pd_recs,
        set_cd,
        cd,
        set_l0_bounds,
        l0_bounds,
    )?;
    sift_mf_pg_test_fault_try(1)?;
    let c_rec_ptr = (&raw const core_rec).cast::<CSiftXlPartTailSet>();
    let raw_buf = buf.into_raw(); // `sift_part_tail_write_xlog` releases `buf`
    unsafe { sift_mf_pg_write_part_tail_xlog_try(rel, raw_buf, c_rec_ptr) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_tail_widen_l0_bounds(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    tv: *mut CSiftPartTailView,
    add: *const SiftL0Bounds,
) {
    pg_call_res(rel, || {
        let (ent, view, add_b) = unsafe { (&*entry, &mut *tv, &*add) };
        let fmt_minor =
            if view.tail_blk != INVALID_BLOCK_NUMBER && view.tail_ver < SIFT_PART_TAIL_VER {
                let m = sift_pg_base::guard::host_out(
                    SiftColMetaPageData::default(),
                    |output, eb| unsafe { sift_f2_pg_col_meta_read_try(rel, output, eb) },
                )?;
                m.common.format_minor
            } else {
                SIFT_F2_FMT_2_3
            };
        let Some((next, in_place)) = eval_widen_l0_bounds(
            is_tail_backed(ent),
            view.l0_head,
            view.tail_blk,
            view.tail_ver,
            fmt_minor,
            &view.l0_bounds,
            add_b,
        ) else {
            return Ok(());
        };
        if in_place {
            update_in_place_inner(
                rel,
                ent.part_id,
                view.tail_blk,
                false,
                INVALID_BLOCK_NUMBER,
                0,
                0,
                false,
                INVALID_BLOCK_NUMBER,
                0,
                0,
                false,
                None,
                true,
                Some(next),
            )?;
            view.l0_bounds = next;
            view.tail_seq += 1;
        } else {
            let edit = CSiftManifestEdit {
                part_id: ent.part_id,
                key_lo: ent.key_lo.as_ptr(),
                set_l0_bounds: true,
                new_l0_bounds: next,
                ..CSiftManifestEdit::default()
            };
            let _ = manifest_commit_inner(rel, &edit)?;
            view.l0_bounds = next;
        }
        Ok(())
    });
}
