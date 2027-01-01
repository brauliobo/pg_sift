use crate::c::CAbiHost;
use crate::f2::manifest::edit::{Lock, PgBuf};
use crate::f2::manifest::tail_xlog::CSiftXlPartTailSet;
use crate::manifest::CSiftPartTailView;
#[cfg(feature = "testing")]
use crate::manifest::mf::io::sift_f2_note_plan_tail_hydration;
use crate::manifest::mf::io::{
    CSiftManifestEdit, CSiftPlanTailStats, PublishGuard, SIFT_F2_FMT_2_3, SIFT_PART_TAIL_VER,
    SIFT_PARTENTRY_HAS_COL_DELTA, SIFT_PT_PART_TAIL, SiftMfPgPageExpectSnapTryArgs, disk_tail_blk, free_opt,
    is_tail_backed, rel_name_str, sift_mf_pg_cddir_load_try, sift_mf_pg_page_expect_snap_try, sift_mf_pg_part_appends,
    sift_mf_pg_part_lock_held, sift_mf_pg_phase_visit, sift_mf_pg_standby_recycled, sift_mf_pg_standby_recycled_cd,
    sift_mf_pg_test_fault_try, sift_mf_pg_write_part_tail_xlog_try,
};
use crate::manifest::mf::rt_parts::read_col_delta_inner;
use crate::manifest::mf::rt_read::{StructReadGuard, collect_range_inner, find_key_at_inner, mf_read_meta_inner};
use crate::manifest::mf::rt_write::manifest_commit_inner;
use crate::manifest::pg_io::{pg_call_res, sift_f2_pg_col_meta_read_try, sift_f2_pg_recovery};
use core::ffi::CStr;
use core::ffi::c_char;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::edit::{
    build_in_place_tail_xlog_rec, eval_tail_chain_move, part_list_contains_gen_via, plan_needs_hydration_all,
    snapshot_entries_match_slice,
};
use sift_f2_manifest::part_tail::decode_part_tail_page;
use sift_f2_manifest::part_tail::validate_part_tail_payload;
use sift_f2_manifest::partdir::leaf_search;
use sift_f2_manifest::tree_tail::{eval_widen_l0_bounds, summarize_plan_tail_stats};
use sift_f2_manifest::wire::{SiftColDeltaAnchor, SiftColMetaPageData, SiftL0Bounds, SiftPartitionEntry};
use sift_f2_wire::page::{BLCKSZ, PgPageHeader, page_sum_ok};
use sift_host::SiftError;
use sift_pg_base::pg::OnRelation as _;
use sift_pg_base::pg::{McxtOps as _, McxtRef, PgSlice, pg_try_call};
use sift_pg_table::types::CSiftPlanSnapshot as SiftPlanSnapshot;
fn serialization_err(msg: String, hint: &str) -> SiftError {
    if hint.is_empty() {
        SiftError::new(sift_host::SiftErrorKind::Serialization { msg })
    } else {
        SiftError::host_sqlstate(sift_col_am::am_orch::make_sqlstate(b'4', b'0', b'0', b'0', b'1') as u32, msg)
            .with_hint(hint)
    }
}
fn tail_payload_error(buf: &[u8; BLCKSZ]) -> Option<&'static CStr> {
    match validate_part_tail_payload(buf) {
        Ok(()) => None,
        Err("a partition tail page has an unexpected payload length") => {
            Some(c"a partition tail page has an unexpected payload length")
        }
        Err("a partition tail page has a header this format does not have") => {
            Some(c"a partition tail page has a header this format does not have")
        }
        Err("a partition tail page has an invalid column delta anchor") => {
            Some(c"a partition tail page has an invalid column delta anchor")
        }
        Err("a partition tail page counts L0 pages or rows without an L0 slab") => {
            Some(c"a partition tail page counts L0 pages or rows without an L0 slab")
        }
        Err("a partition tail page has unknown L0 bounds flags") => {
            Some(c"a partition tail page has unknown L0 bounds flags")
        }
        Err("a partition tail page carries L0 bounds without an L0 slab") => {
            Some(c"a partition tail page carries L0 bounds without an L0 slab")
        }
        Err("a partition tail page counts pending delete pages or records without a chain") => {
            Some(c"a partition tail page counts pending delete pages or records without a chain")
        }
        Err(_) => Some(c"a partition tail page has a header this format does not have"),
    }
}
pub fn part_tail_page_check_inner(
    rel: &sift_abi::HostRel,
    page: &[u8; BLCKSZ],
    blk: u32,
    part_id: u32,
    snap_manifest_ver: u64,
) -> Result<Option<&'static CStr>, SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|__err| {
            sift_mf_pg_page_expect_snap_try(SiftMfPgPageExpectSnapTryArgs {
                rel: rel.as_ptr(),
                page: page.as_ptr(),
                blk,
                ptype: SIFT_PT_PART_TAIL,
                generation: 0,
                part_id,
                snap_ver: snap_manifest_ver,
                err: __err,
            })
        })?;
        if !page_sum_ok(page) {
            let lsn = PgPageHeader::decode(page).lsn();
            if sift_mf_pg_standby_recycled(rel, blk, lsn, snap_manifest_ver) {
                return Err(serialization_err(
                    format!(
                        "sift index \"{}\": a partition tail page was recycled during the scan, retry",
                        rel_name_str(rel)
                    ),
                    "Set hot_standby_feedback = on, or keep sift.standby_conflicts on at the primary.",
                ));
            }
            return Ok(Some(c"a partition tail page does not match its checksum"));
        }
        Ok(tail_payload_error(page))
    }
}
pub unsafe fn sift_part_tail_page_check(
    rel: &sift_abi::HostRel,
    page: *const c_char,
    blk: u32,
    part_id: u32,
    snap_manifest_ver: u64,
) -> *const c_char {
    pg_call_res(Some(rel), || {
        let slice = unsafe { &*page.cast::<[u8; BLCKSZ]>() };
        Ok(part_tail_page_check_inner(rel, slice, blk, part_id, snap_manifest_ver)?.map_or(ptr::null(), CStr::as_ptr))
    })
}
fn read_tail_page_inner(
    rel: &sift_abi::HostRel,
    blk: u32,
    part_id: u32,
    snap_manifest_ver: u64,
    out: &mut CSiftPartTailView,
) -> Result<(), SiftError> {
    let buf = PgBuf::read(rel, blk, Lock::Share)?;
    let pg = buf.page();
    if let Some(why) = part_tail_page_check_inner(rel, pg, blk, part_id, snap_manifest_ver)? {
        let w = why.to_string_lossy();
        return Err(SiftError::corrupt_index(format!("Block {blk}: {w} (partition {part_id}).")));
    }
    *out = decode_part_tail_page(pg, sift_host::BlockNo::new(blk), part_id)?.into();
    Ok(())
}
fn read_legacy_tail_inner(
    rel: &sift_abi::HostRel,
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
    rel: &sift_abi::HostRel,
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
pub(crate) fn sift_part_tail_read_captured(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    ver: u64,
    out: &mut CSiftPartTailView,
) {
    pg_call_res(Some(rel), || part_tail_read_captured_inner(rel, entry, ver, out));
}
fn lookup_current_entry(
    read: &crate::manifest::mf::io::CSiftStructRead,
    key_lo: &[u8; 40],
) -> Result<(u64, SiftPartitionEntry), SiftError> {
    let mut inl = ptr::null_mut();
    let mut ninl = 0i32;
    let meta = mf_read_meta_inner(read, Some((&mut inl, &mut ninl)))?;
    let ent = if !inl.is_null() {
        let idx = leaf_search(unsafe { sift_pg_base::guard::opt_slice(inl, ninl.max(0) as usize) }, key_lo);
        let e = unsafe { *inl.add(idx) };
        unsafe { free_opt(inl) };
        e
    } else {
        find_key_at_inner(unsafe { &*read.rel }, &meta, Some(key_lo))?.0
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
    let rel = unsafe { &*read.rel };
    if sift_f2_pg_recovery() && snap_manifest_ver != 0 {
        part_tail_read_captured_inner(rel, entry, snap_manifest_ver, out)?;
        return Ok(true);
    }
    let cur_ver = mf_read_meta_inner(read, None)?.manifest_version;
    if snap_manifest_ver == 0 || cur_ver != snap_manifest_ver {
        let (_, now) = lookup_current_entry(read, &entry.key_lo)?;
        let mv = eval_tail_chain_move(entry, &now, snap_manifest_ver, sift_f2_pg_recovery(), part_gen);
        if mv == 1 {
            return Ok(false);
        }
        if mv == 2 {
            let rel_h = sift_host::RelHandle::from_raw(read.rel);
            let found = part_list_contains_gen_via(&CAbiHost, rel_h, &now, part_gen).on_relation(rel)?;
            if !found {
                return Ok(false);
            }
        }
        *entry = now;
    }
    part_tail_read_captured_inner(rel, entry, snap_manifest_ver, out)?;
    Ok(true)
}
pub fn sift_part_tail_read_chain_at(
    r: &crate::manifest::mf::io::CSiftStructRead,
    entry: &mut SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: &mut CSiftPartTailView,
) -> bool {
    pg_call_res(unsafe { r.rel.as_ref() }, || part_tail_read_chain_at_inner(r, entry, snap_manifest_ver, part_gen, out))
}
pub fn part_tail_read_chain_inner(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: &mut CSiftPartTailView,
) -> Result<bool, SiftError> {
    let mut now = *entry;
    let guard = StructReadGuard::begin(rel)?;
    part_tail_read_chain_at_inner(guard.as_ref(), &mut now, snap_manifest_ver, part_gen, out)
}
pub fn sift_part_tail_read_chain(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    snap_manifest_ver: u64,
    part_gen: u64,
    out: &mut CSiftPartTailView,
) -> bool {
    pg_call_res(Some(rel), || part_tail_read_chain_inner(rel, entry, snap_manifest_ver, part_gen, out))
}
pub fn sift_part_tail_read_ver(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    snap_manifest_ver: u64,
    out: &mut CSiftPartTailView,
) -> bool {
    sift_part_tail_read_chain(rel, entry, snap_manifest_ver, u64::MAX, out)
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
    part_tail_read_captured_inner(unsafe { &*read.rel }, &now, ver, out)?;
    Ok(true)
}
pub fn sift_part_tail_read_current(
    r: &crate::manifest::mf::io::CSiftStructRead,
    entry: &SiftPartitionEntry,
    out: &mut CSiftPartTailView,
) -> bool {
    pg_call_res(unsafe { r.rel.as_ref() }, || part_tail_read_current_inner(r, entry, out))
}
pub fn part_tail_read_inner(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    out: &mut CSiftPartTailView,
) -> Result<(), SiftError> {
    if !is_tail_backed(entry) {
        return read_legacy_tail_inner(rel, entry, out);
    }
    let tblk = disk_tail_blk(entry);
    if sift_mf_pg_part_lock_held(rel, entry.part_id) {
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
pub unsafe extern "C" fn sift_part_tail_read(
    rel: *mut sift_abi::HostRel,
    entry: *const SiftPartitionEntry,
    out: *mut CSiftPartTailView,
) {
    unsafe {
        pg_call_res(rel.as_ref(), || part_tail_read_inner(&*rel, &*entry, &mut *out));
    }
}
pub(crate) unsafe fn cddir_handle_error_inner(
    rel: &sift_abi::HostRel,
    cd: *const SiftColDeltaAnchor,
    part_id: u32,
    snap_ver: u64,
    dir_blks: *mut u32,
    why: *const c_char,
) -> Result<(), SiftError> {
    unsafe {
        free_opt(dir_blks);
        if why.is_null() {
            return Ok(());
        }
        if sift_mf_pg_standby_recycled_cd(rel, &*cd, snap_ver) {
            return Err(serialization_err(
                format!(
                    "sift index \"{}\": a column delta directory page was recycled during the scan, retry",
                    rel_name_str(rel)
                ),
                "",
            ));
        }
        let w = sift_pg_base::cstr::cstr_lossy(why);
        Err(SiftError::corrupt_index(format!("{w} (partition {part_id}).")))
    }
}
pub unsafe fn sift_f2_cddir_handle_error(
    rel: &sift_abi::HostRel,
    cd: *const SiftColDeltaAnchor,
    part_id: u32,
    snap_ver: u64,
    dir_blks: *mut u32,
    why: *const c_char,
) {
    pg_call_res::<(), _>(Some(rel), || unsafe { cddir_handle_error_inner(rel, cd, part_id, snap_ver, dir_blks, why) });
}
/* ---- Plan snapshot hydration ---- */
#[derive(Copy, Clone, Eq, PartialEq)]
enum TailLoad {
    Stats,
    Inputs(u64),
    Directory,
}
struct PlanView<'a> {
    ver: u64,
    parts: &'a [SiftPartitionEntry],
    tails: Option<&'a [CSiftPartTailView]>,
    cacheable: bool,
    stats_cached: bool,
    tail_appends: u64,
    stats: CSiftPlanTailStats,
}
fn plan_view(plan: &SiftPlanSnapshot) -> PlanView<'_> {
    let n = plan.npartitions();
    PlanView {
        ver: plan.manifest_version,
        parts: unsafe { sift_pg_base::guard::opt_slice(plan.partitions().as_ptr().cast(), n) },
        tails: plan.has_tails().then(|| plan.tails()),
        cacheable: !plan.has_tails()
            && !plan.slabs_in_memory
            && !plan.retired
            && !unsafe { crate::manifest::core_f2::RecoveryInProgress() },
        stats_cached: plan.tail_stats_cached,
        tail_appends: plan.tail_appends,
        stats: CSiftPlanTailStats {
            addr_frac: plan.tail_stats.addr_frac,
            has_l0: plan.tail_stats.has_l0,
            _pad: [0; 7],
        },
    }
}
type PartitionFilter<'a> = dyn Fn(&SiftPartitionEntry) -> Result<bool, SiftError> + 'a;
fn plan_needs_hydration(pv: &PlanView<'_>, filter: Option<&PartitionFilter<'_>>) -> Result<bool, SiftError> {
    let Some(matches) = filter else {
        return Ok(plan_needs_hydration_all(pv.parts));
    };
    for e in pv.parts {
        if matches(e)? && plan_needs_hydration_all(core::slice::from_ref(e)) {
            return Ok(true);
        }
    }
    Ok(false)
}
fn snapshot_entries_match(
    read: &crate::manifest::mf::io::CSiftStructRead,
    pv: &PlanView<'_>,
) -> Result<bool, SiftError> {
    let mut inl = ptr::null_mut();
    let mut ninl = 0i32;
    let meta = mf_read_meta_inner(read, Some((&mut inl, &mut ninl)))?;
    if meta.manifest_version == pv.ver {
        unsafe { free_opt(inl) };
        return Ok(true);
    }
    let plan_slice = pv.parts;
    if !inl.is_null() {
        let cur = unsafe { sift_pg_base::guard::opt_slice(inl, ninl.max(0) as usize) };
        let m = snapshot_entries_match_slice(plan_slice, cur);
        unsafe { free_opt(inl) };
        Ok(m)
    } else {
        let (cur, _) = collect_range_inner(
            unsafe { &*read.rel },
            meta.partdir_root_blk,
            meta.partdir_level as u16,
            None,
            None,
            false,
        )?;
        Ok(snapshot_entries_match_slice(plan_slice, &cur))
    }
}
fn read_plan_tails<'a>(
    rel: &sift_abi::HostRel,
    pv: &PlanView<'_>,
    mcxt: McxtRef<'a>,
    mode: TailLoad,
    filter: Option<&PartitionFilter<'_>>,
) -> Result<PgSlice<'a, CSiftPartTailView>, SiftError> {
    let mut tails = mcxt.zeroed_slice(pv.parts.len().max(1))?;
    unsafe {
        for (e, tv) in pv.parts.iter().zip(tails.iter_mut()) {
            if let Some(matches) = filter
                && !matches(e)?
            {
                *tv = CSiftPartTailView::none(is_tail_backed(e));
                continue;
            }
            part_tail_read_captured_inner(rel, e, pv.ver, tv)?;
            if mode != TailLoad::Stats {
                #[cfg(feature = "testing")]
                sift_f2_note_plan_tail_hydration(tv);
                let (inputs_mode, inputs) = if let TailLoad::Inputs(mask) = mode { (true, mask) } else { (false, 0) };
                (sift_mf_pg_cddir_load_try(rel, e.part_id as u32, pv.ver, tv, mcxt, inputs_mode, inputs))?;
            }
        }
        Ok(tails)
    }
}
fn plan_tails_inner<'a>(
    rel: &sift_abi::HostRel,
    plan_p: &mut *const SiftPlanSnapshot,
    mcxt: McxtRef<'a>,
    mode: TailLoad,
    filter: Option<&PartitionFilter<'_>>,
) -> Result<PgSlice<'a, CSiftPartTailView>, SiftError> {
    unsafe {
        if let Some(plan) = plan_p.as_ref()
            && mode != TailLoad::Stats
        {
            let pv = plan_view(plan);
            if !plan_needs_hydration(&pv, filter)? {
                return read_plan_tails(rel, &pv, mcxt, mode, filter);
            }
        }
        let guard = StructReadGuard::begin(rel)?;
        let mut publish = PublishGuard::empty();
        let metadata = || {
            let m = mf_read_meta_inner(guard.as_ref(), None)?;
            pg_try_call(|| crate::storage::root::rel::meta_api::sift_col_meta_shm(rel.as_ptr(), &m))
        };
        let fetch = || {
            let meta = metadata()?;
            pg_try_call(|| {
                crate::storage::root::cache::sift_plan_cache_get_meta(rel, &meta, mcxt)
                    .map_or(core::ptr::null(), core::ptr::from_ref)
                    .cast::<SiftPlanSnapshot>()
            })
        };
        let current = if let Some(plan) = plan_p.as_ref() {
            let pv = plan_view(plan);
            let ver = mf_read_meta_inner(guard.as_ref(), None)?.manifest_version;
            (ver == pv.ver || (mode != TailLoad::Stats && snapshot_entries_match(guard.as_ref(), &pv)?))
                .then_some(*plan_p)
        } else {
            let meta = metadata()?;
            pg_try_call(|| {
                crate::storage::root::cache::sift_plan_cache_matches(rel, &meta).then(|| {
                    crate::storage::root::cache::sift_plan_cache_get_meta(rel, &meta, mcxt)
                        .map_or(core::ptr::null(), core::ptr::from_ref)
                        .cast::<SiftPlanSnapshot>()
                })
            })?
        };
        *plan_p = match current {
            Some(plan) => plan,
            None => {
                if guard.as_ref().meta == sift_abi::pg::INVALID_BUFFER {
                    publish.acquire(rel, false)?;
                }
                fetch()?
            }
        };
        read_plan_tails(rel, &plan_view(&**plan_p), mcxt, mode, filter)
    }
}
pub unsafe fn sift_plan_hydrate_tails(
    rel: &sift_abi::HostRel,
    plan_p: *mut *const SiftPlanSnapshot,
    mcxt: &sift_abi::HostMemCtx,
) -> *mut CSiftPartTailView {
    pg_call_res(Some(rel), || {
        Ok(plan_tails_inner(rel, unsafe { &mut *plan_p }, mcxt, TailLoad::Directory, None)?.into_raw().cast())
    })
}
fn plan_tail_appends(rel: &sift_abi::HostRel, pv: &PlanView<'_>) -> u64 {
    unsafe {
        let mut sum = 0u64;
        for e in pv.parts {
            if disk_tail_blk(e) != INVALID_BLOCK_NUMBER {
                sum = sum.wrapping_add(sift_mf_pg_part_appends(rel, e.part_id as u32));
            }
        }
        sum
    }
}
fn plan_manifest_matches_shm(rel: &sift_abi::HostRel, ver: u64) -> Result<bool, SiftError> {
    let m = sift_pg_base::guard::host_out(SiftColMetaPageData::default(), |output, eb| unsafe {
        sift_f2_pg_col_meta_read_try(rel, output, eb)
    })?;
    Ok(m.manifest_version == ver)
}
pub unsafe fn sift_plan_tail_stats(
    rel: &sift_abi::HostRel,
    plan_p: *mut *const SiftPlanSnapshot,
    mcxt: &sift_abi::HostMemCtx,
) -> CSiftPlanTailStats {
    pg_call_res(Some(rel), || {
        let cached = unsafe { *plan_p };
        let cv = plan_view(unsafe { &*cached });
        let appends = if cv.cacheable { plan_tail_appends(rel, &cv) } else { 0 };
        if cv.cacheable && cv.stats_cached && cv.tail_appends == appends && plan_manifest_matches_shm(rel, cv.ver)? {
            return Ok(cv.stats);
        }
        let owned;
        let tails = if let Some(tails) = cv.tails {
            tails
        } else {
            owned = plan_tails_inner(rel, unsafe { &mut *plan_p }, mcxt, TailLoad::Stats, None)?;
            &owned
        };
        let pv = plan_view(unsafe { &**plan_p });
        let items: Vec<_> = pv
            .parts
            .iter()
            .zip(tails)
            .map(|(e, tv)| (e.total_rows, tv.l0_head, tv.pd_head, tv.has_col_delta))
            .collect();
        let (has_l0, addr_frac) = summarize_plan_tail_stats(&items);
        let stats = CSiftPlanTailStats { addr_frac, has_l0, _pad: [0; 7] };
        if cv.cacheable
            && unsafe { *plan_p } == cached
            && appends == plan_tail_appends(rel, &cv)
            && plan_manifest_matches_shm(rel, cv.ver)?
        {
            unsafe {
                let plan = cached.cast_mut();
                (*plan).tail_appends = appends;
                (*plan).tail_stats = sift_pg_table::types::CPlanTailStats { addr_frac, has_l0 };
                (*plan).tail_stats_cached = true;
            }
        }
        Ok(stats)
    })
}
pub unsafe fn sift_plan_has_l0(
    rel: &sift_abi::HostRel,
    plan_p: *mut *const SiftPlanSnapshot,
    mcxt: &sift_abi::HostMemCtx,
) -> bool {
    unsafe { sift_plan_tail_stats(rel, plan_p, mcxt) }.has_l0
}
fn hydrated_copy<'a>(
    cx: McxtRef<'a>,
    plan: &SiftPlanSnapshot,
    tails: PgSlice<'a, CSiftPartTailView>,
) -> Result<&'a SiftPlanSnapshot, SiftError> {
    let copy = cx.alloc(*plan)?;
    // SAFETY: a view for each partition, in the context of the copy.
    unsafe { copy.set_tails(Some(tails.leak())) };
    Ok(copy)
}
pub unsafe extern "C" fn sift_plan_hydrated_get_matching(
    rel: *mut sift_abi::HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
    match_cb: Option<crate::manifest::core_f2::PlanPartMatch>,
    arg: *mut sift_abi::HostF2Scan,
) -> *const SiftPlanSnapshot {
    pg_call_res(unsafe { rel.as_ref() }, || {
        let mut plan = ptr::null();
        let cx = unsafe { McxtRef::from_raw(mcxt) };
        let matches = match_cb.map(|cb| move |e: &SiftPartitionEntry| unsafe { pg_try_call(|| cb(e, arg)) });
        let tails = plan_tails_inner(
            unsafe { &*rel },
            &mut plan,
            cx,
            TailLoad::Directory,
            matches.as_ref().map(|f| f as &PartitionFilter<'_>),
        )?;
        Ok(ptr::from_ref(hydrated_copy(cx, unsafe { &*plan }, tails)?))
    })
    .cast()
}
pub unsafe extern "C" fn sift_plan_hydrated_get(
    rel: *mut sift_abi::HostRel,
    mcxt: *mut sift_abi::HostMemCtx,
) -> *const SiftPlanSnapshot {
    unsafe { sift_plan_hydrated_get_matching(rel, mcxt, None, ptr::null_mut()) }
}
pub unsafe fn sift_plan_ensure_inputs(
    rel: &sift_abi::HostRel,
    plan_p: *mut *const SiftPlanSnapshot,
    mcxt: &sift_abi::HostMemCtx,
    inputs: u64,
) {
    unsafe { ensure_inputs(rel, plan_p, mcxt, inputs) };
}
unsafe fn ensure_inputs(
    rel: *const sift_abi::HostRel,
    plan_p: *mut *const SiftPlanSnapshot,
    mcxt: &sift_abi::HostMemCtx,
    inputs: u64,
) {
    use sift_pg_base::view::{require_mut, require_ref};
    pg_call_res(unsafe { rel.as_ref() }, || unsafe {
        sift_mf_pg_phase_visit(25);
        let plan = require_mut(plan_p, "plan slot")?;
        if require_ref(*plan, "plan")?.has_tails() {
            return Ok(());
        }
        let rel = require_ref(rel, "relation")?;
        let mode = if inputs == u64::MAX { TailLoad::Directory } else { TailLoad::Inputs(inputs) };
        let tails = plan_tails_inner(rel, plan, mcxt, mode, None)?;
        *plan = hydrated_copy(mcxt, require_ref(*plan, "hydrated plan")?, tails)?;
        Ok(())
    });
}
pub unsafe extern "C" fn sift_plan_ensure_hydrated(
    rel: *mut sift_abi::HostRel,
    plan_p: *mut *const SiftPlanSnapshot,
    mcxt: *mut sift_abi::HostMemCtx,
) {
    unsafe { ensure_inputs(rel, plan_p, McxtRef::from_raw(mcxt), u64::MAX) };
}
/* ---- In-place PartTail updates ---- */

pub(crate) fn update_in_place_inner(
    rel: &sift_abi::HostRel,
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
    unsafe {
        let buf = PgBuf::read(rel, tail_blk, Lock::Exclusive)?;
        let page_slice = buf.page();
        let why = part_tail_page_check_inner(rel, page_slice, tail_blk, part_id as u32, 0)?;
        if let Some(why) = why {
            let w = why.to_string_lossy();
            return Err(SiftError::corrupt_index(format!("Block {tail_blk}: {w} (partition {part_id}).")));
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
        sift_mf_pg_write_part_tail_xlog_try(rel, raw_buf, &*c_rec_ptr)
    }
}
/// Widens the bounds of the rows in the row buffer of a partition by `add`, in the tail page and in `view`.
pub(crate) fn widen_l0_bounds(
    rel: &sift_abi::HostRel,
    entry: &SiftPartitionEntry,
    view: &mut CSiftPartTailView,
    add: &SiftL0Bounds,
) -> Result<(), SiftError> {
    let fmt_minor = if view.tail_blk != INVALID_BLOCK_NUMBER && view.tail_ver < SIFT_PART_TAIL_VER {
        // SAFETY: the relation is open.
        let meta = sift_pg_base::guard::host_out(SiftColMetaPageData::default(), |output, eb| unsafe {
            sift_f2_pg_col_meta_read_try(rel, output, eb)
        })?;
        meta.common.format_minor
    } else {
        SIFT_F2_FMT_2_3
    };
    let Some((next, in_place)) = eval_widen_l0_bounds(
        is_tail_backed(entry),
        view.l0_head,
        view.tail_blk,
        view.tail_ver,
        fmt_minor,
        &view.l0_bounds,
        add,
    ) else {
        return Ok(());
    };
    if in_place {
        update_in_place_inner(
            rel,
            entry.part_id,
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
        view.tail_seq += 1;
    } else {
        let edit = CSiftManifestEdit {
            part_id: entry.part_id,
            key_lo: entry.key_lo.as_ptr(),
            set_l0_bounds: true,
            new_l0_bounds: next,
            ..CSiftManifestEdit::default()
        };
        manifest_commit_inner(rel, &edit)?;
    }
    view.l0_bounds = next;
    Ok(())
}
