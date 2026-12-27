//! Rust runtime orchestration for Format 2 FSM orphan sweep (`core/f2/fsm/sweep.c`),
//! replacing `src/host_pg/core_f2_fsm_sweep_pg.c` completely.

use core::ffi::{CStr, c_char, c_void};
use core::mem::size_of;
use core::ptr;
use std::ffi::CString;

use sift_abi::pg::INVALID_BUFFER;
use sift_f2_fsm::pages::FsmRootPage;
use sift_f2_fsm::sweep::{
    OrphanHintSnapshot, OrphanHints, RelLocator, SweepAbortReason, SweepAccumulator, SweepPlan,
    check_orphans_safe,
};
use sift_f2_fsm::wire::{SIFT_FSM_PAGE_CAP, SiftFsmMetaPageData, SiftFsmSlab};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
use sift_host::SiftError;

use crate::f2::manifest::CSiftExtent;
use crate::f2::manifest::core_io_ops::sift_f2_block_label;
use crate::f2::manifest::fsm_page_ops::sift_fsm_root_seal;
use crate::f2::manifest::fsm_rt_chain::sift_fsm_dir_free;
use crate::f2::manifest::fsm_rt_release::{
    meta_pool_drain_inner, reclaim_rel_inner, release_inner,
};
use crate::f2::manifest::fsm_slab_sweep::{
    CRsRelLocator, sift_rs_fsm_alloc_touch_drain, sift_rs_fsm_alloc_touch_subxact,
    sift_rs_fsm_alloc_touch_track,
};
use crate::f2::manifest::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, CSiftFsmSlabDir, PgBuf, PgXlog, SIFT_FSM_BLKNO,
    SIFT_PT_FSM_META, pg_call_res, rel_nblocks, sift_f2_pg_cur_subxid, sift_f2_pg_in_xact,
    sift_f2_pg_log, sift_f2_pg_next_fxid, sift_f2_pg_orphan_hints_get, sift_f2_pg_page_expect_try,
    sift_f2_pg_phase_visit, sift_f2_pg_recovery, sift_f2_pg_register_alloc_cbs,
    sift_f2_pg_rel_can_sweep, sift_f2_pg_rel_locator, sift_f2_pg_rel_name,
    sift_f2_pg_standby_streams, sift_f2_pg_sweep_lock_try, sift_f2_pg_sweep_mcxt_enter_try,
    sift_f2_pg_sweep_mcxt_leave, sift_f2_pg_sweep_unlock, sift_f2_pg_sweep_walk_try,
    sift_f2_pg_swept_clean_op, sift_f2_pg_xact_touch,
};
use crate::guard::host_try;
use sift_abi::ffi::CRelFileLocator;

const SIFT_NBLK_KINDS: usize = 22;

#[inline]
fn to_rel_loc(l: CRelFileLocator) -> RelLocator {
    RelLocator::new(l.spc_oid, l.db_oid, l.rel_number)
}

#[inline]
fn orphan_hints_ref() -> Option<&'static OrphanHints> {
    // SAFETY: `sift_f2_pg_orphan_hints_get` returns null or a pinned 1 kB DSM `OrphanHints`.
    unsafe { sift_f2_pg_orphan_hints_get().cast::<OrphanHints>().as_ref() }
}

#[inline]
fn shm_life() -> u32 {
    orphan_hints_ref().map_or(0, OrphanHints::shm_life)
}

#[inline]
fn rel_name_str(rel: *mut sift_abi::HostRel) -> &'static str {
    // SAFETY: `sift_f2_pg_rel_name` returns a valid NUL-terminated relation name string.
    let p = unsafe { sift_f2_pg_rel_name(rel) };
    if p.is_null() {
        return "";
    }
    // SAFETY: `p` is a valid C string from PostgreSQL relcache.
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("")
}

#[inline]
fn log_pg(level: i32, msg: &str) {
    if let Ok(c) = CString::new(msg) {
        // SAFETY: `c.as_ptr()` is a valid NUL-terminated C string; `DEBUG1`/`LOG` never throws ERROR.
        unsafe { sift_f2_pg_log(level, c.as_ptr()) };
    }
}

#[inline]
fn fsm_meta_ref(root: &[u8; BLCKSZ]) -> &SiftFsmMetaPageData {
    // SAFETY: `SIFT_PAGE_DATA_OFFSET + size_of::<SiftFsmMetaPageData>() <= BLCKSZ` and aligned.
    unsafe {
        &*root
            .as_ptr()
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftFsmMetaPageData>()
    }
}

/// Direct C-ABI export replacing `sift_fsm_swept_clean_forget`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator`.
pub(crate) unsafe fn sift_fsm_swept_clean_forget(loc: *const CRelFileLocator) {
    if !loc.is_null() {
        // SAFETY: `loc` is valid.
        unsafe {
            sift_f2_pg_swept_clean_op(loc, 0);
        }
    }
}

unsafe extern "C" fn alloc_xact_cb_rs(event: i32) {
    use sift_pg_base::abi::consts::{XACT_EVENT_ABORT, XACT_EVENT_PARALLEL_ABORT};
    let clear_only = !matches!(event, XACT_EVENT_ABORT | XACT_EVENT_PARALLEL_ABORT);
    // SAFETY: drains thread-local touched locators and notes orphans on abort.
    unsafe { sift_rs_fsm_alloc_touch_drain(clear_only, Some(note_orphans_rs_cb)) };
}

unsafe extern "C" fn alloc_subxact_cb_rs(is_abort: bool, my_subid: u32, parent_subid: u32) {
    // SAFETY: updates thread-local touched locators for subxact commit/abort.
    unsafe {
        sift_rs_fsm_alloc_touch_subxact(is_abort, my_subid, parent_subid, Some(note_orphans_rs_cb))
    };
}

unsafe extern "C" fn alloc_exit_cb_rs(clear_only: bool) {
    // SAFETY: drains remaining touched locators on backend exit.
    unsafe { sift_rs_fsm_alloc_touch_drain(clear_only, Some(note_orphans_rs_cb)) };
}

unsafe extern "C" fn note_orphans_rs_cb(loc: *const CRsRelLocator) {
    // SAFETY: `CRsRelLocator` has identical layout to `CRelFileLocator`.
    unsafe { sift_fsm_note_orphans(loc.cast::<CRelFileLocator>()) };
}

/// Direct C-ABI export replacing `sift_fsm_track_alloc`.
///
/// # Safety
/// `rel` may be null or a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_track_alloc(rel: *mut sift_abi::HostRel) {
    if rel.is_null() {
        return;
    }
    let _ = orphan_hints_ref();
    // SAFETY: registers PG xact/subxact/exit callbacks once and reads transaction state.
    unsafe {
        sift_f2_pg_register_alloc_cbs(alloc_xact_cb_rs, alloc_subxact_cb_rs, alloc_exit_cb_rs);
        if sift_f2_pg_in_xact() {
            sift_f2_pg_xact_touch();
        }
        let subid = sift_f2_pg_cur_subxid();
        let loc = sift_f2_pg_rel_locator(rel);
        sift_rs_fsm_alloc_touch_track(loc.cast::<CRsRelLocator>(), subid);
    }
}

fn orphan_hint_read(loc: CRelFileLocator) -> OrphanHintSnapshot {
    orphan_hints_ref().map_or(
        OrphanHintSnapshot {
            slot_seen: 0,
            overflow_seen: 0,
        },
        |t| t.read(to_rel_loc(loc)),
    )
}

/// Direct C-ABI export replacing `sift_fsm_note_orphans`.
///
/// # Safety
/// `loc` must be a valid `RelFileLocator`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_note_orphans(loc: *const CRelFileLocator) {
    // SAFETY: caller passes null or valid `RelFileLocator`.
    let Some(l) = (unsafe { loc.as_ref() }) else {
        return;
    };
    if let Some(t) = orphan_hints_ref() {
        t.note_orphans(to_rel_loc(*l));
    }
}

fn orphan_hint_clear(loc: CRelFileLocator, snap: OrphanHintSnapshot) {
    if let Some(t) = orphan_hints_ref() {
        t.clear(to_rel_loc(loc), snap);
    }
}

/// Direct C-ABI export replacing `sift_fsm_sweep_due`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
pub(crate) unsafe extern "C" fn sift_fsm_sweep_due(rel: *mut sift_abi::HostRel) -> bool {
    pg_call_res(rel, || {
        // SAFETY: `rel` is a valid PG `Relation`.
        let loc = unsafe { *sift_f2_pg_rel_locator(rel) };
        if orphan_hint_read(loc).is_pending() {
            return Ok(true);
        }
        // SAFETY: queries backend clean-sweep HTAB.
        if unsafe { sift_f2_pg_swept_clean_op(&loc, 1) } {
            return Ok(false);
        }
        let buf = PgBuf::read(rel, SIFT_FSM_BLKNO, BUFFER_LOCK_SHARE)?;
        // SAFETY: `buf.page` is a pinned, share-locked FSM root page.
        let meta = unsafe {
            &*buf
                .page
                .add(SIFT_PAGE_DATA_OFFSET)
                .cast::<SiftFsmMetaPageData>()
        };
        let life = shm_life();
        Ok(life == 0 || meta.swept_start != life)
    })
}

fn lock_and_check_root(rel: *mut sift_abi::HostRel, lockmode: i32) -> Result<PgBuf, SiftError> {
    let buf = PgBuf::read(rel, SIFT_FSM_BLKNO, lockmode)?;
    host_try(|eb| {
        // SAFETY: validates FSM root page header/type under `SIFT_HOST_TRY`.
        unsafe {
            sift_f2_pg_page_expect_try(rel, buf.page, SIFT_FSM_BLKNO, SIFT_PT_FSM_META, 0, 0, eb)
        }
    })?;
    // SAFETY: `buf.page` is a valid BLCKSZ locked buffer page.
    let slice = unsafe { &*buf.page.cast::<[u8; BLCKSZ]>() };
    let _ = FsmRootPage::decode(slice)?;
    Ok(buf)
}

fn mark_swept_inner(rel: *mut sift_abi::HostRel) -> Result<(), SiftError> {
    let _buf0 = PgBuf::lock_meta(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
    let root_buf = lock_and_check_root(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let root = x.register_owned(root_buf, 0)?;
    // SAFETY: `root` is a writable BLCKSZ GenericXLog working copy of `SIFT_FSM_BLKNO`.
    unsafe {
        let m = &mut *root
            .add(SIFT_PAGE_DATA_OFFSET)
            .cast::<SiftFsmMetaPageData>();
        m.swept_start = shm_life();
        m.pool_lo = 0;
        m.pool_mask = 0;
        sift_fsm_root_seal(root);
    }
    x.finish()
}

/// Direct C-ABI export replacing `sift_fsm_mark_clean_init`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_mark_clean_init(rel: *mut sift_abi::HostRel) {
    // SAFETY: checks recovery state.
    if unsafe { sift_f2_pg_recovery() } {
        return;
    }
    pg_call_res(rel, || {
        mark_swept_inner(rel)?;
        // SAFETY: records relation in clean-sweep HTAB.
        unsafe {
            let loc = sift_f2_pg_rel_locator(rel);
            sift_f2_pg_swept_clean_op(loc, 2);
        }
        Ok(())
    });
}

struct SweepPass {
    file: CRelFileLocator,
    nblocks: u32,
    meta_bytes: [u8; size_of::<SiftColMetaPageData>()],
    root: [u8; BLCKSZ],
    held: Vec<(u32, u32)>,
    orphans: Vec<(u32, u32)>,
    blocks: u64,
    named: [u32; SIFT_NBLK_KINDS],
    why: Option<String>,
}

impl SweepPass {
    fn high_water(&self) -> u32 {
        // SAFETY: `self.meta_bytes` holds a valid `SiftColMetaPageData` copied from `sift_col_meta_read`.
        unsafe { ptr::read_unaligned(self.meta_bytes.as_ptr().cast::<SiftColMetaPageData>()) }
            .high_water
    }
}

unsafe extern "C" fn sweep_emit_cb(
    ctx: *mut c_void,
    kind: u32,
    _generation: u64,
    start: u32,
    nblocks: u32,
) {
    // SAFETY: `ctx` is a valid `&mut SweepPass` passed to `sift_f2_pg_sweep_walk_try`.
    let s = unsafe { &mut *ctx.cast::<SweepPass>() };
    let k = kind as usize;
    if k < SIFT_NBLK_KINDS {
        s.named[k] = s.named[k].wrapping_add(nblocks);
    }
    if let Some(last) = s.held.last_mut()
        && last.0.wrapping_add(last.1) == start
    {
        last.1 = last.1.wrapping_add(nblocks);
        return;
    }
    s.held.push((start, nblocks));
}

fn run_sweep_walk(rel: *mut sift_abi::HostRel) -> Result<SweepPass, SiftError> {
    // SAFETY: reads relation locator and block count.
    let file = unsafe { *sift_f2_pg_rel_locator(rel) };
    let nblocks = rel_nblocks(rel)?;
    let mut pass = SweepPass {
        file,
        nblocks,
        meta_bytes: [0u8; size_of::<SiftColMetaPageData>()],
        root: [0u8; BLCKSZ],
        held: Vec::new(),
        orphans: Vec::new(),
        blocks: 0,
        named: [0u32; SIFT_NBLK_KINDS],
        why: None,
    };
    let mut slabs = CSiftFsmSlabDir::default();
    let mut why_ptr: *const c_char = ptr::null();
    let ok = sift_pg_base::guard::host_out(false, |output, eb| {
        // SAFETY: PG leaf hook walks blocks and populates outputs under `SIFT_HOST_TRY`.
        unsafe {
            sift_f2_pg_sweep_walk_try(
                rel,
                sweep_emit_cb,
                (&raw mut pass).cast::<c_void>(),
                pass.meta_bytes.as_mut_ptr(),
                pass.meta_bytes.len(),
                pass.root.as_mut_ptr(),
                &mut slabs,
                &mut why_ptr,
                output,
                eb,
            )
        }
    })?;
    if !ok {
        // SAFETY: frees slab directory allocated by `sift_f2_walk_blocks`.
        unsafe { sift_fsm_dir_free(&mut slabs) };
        let why = if why_ptr.is_null() {
            "walk failed".to_owned()
        } else {
            // SAFETY: static/PG error string from walker.
            unsafe { CStr::from_ptr(why_ptr) }
                .to_string_lossy()
                .into_owned()
        };
        pass.why = Some(why);
        return Ok(pass);
    }
    // SAFETY: phase visit telemetry.
    unsafe { sift_f2_pg_phase_visit(9) };
    let mut slab_vals: Vec<SiftFsmSlab> = Vec::with_capacity(slabs.n as usize);
    if !slabs.slab.is_null() {
        for &sp in unsafe { sift_pg_base::guard::opt_slice(slabs.slab, slabs.n as usize) } {
            if !sp.is_null() {
                // SAFETY: valid slab descriptor.
                slab_vals.push(unsafe { *sp });
            }
        }
    }
    // SAFETY: frees slab directory now that slabs are copied.
    unsafe { sift_fsm_dir_free(&mut slabs) };
    let hw = pass.high_water();
    let mut acc = SweepAccumulator::new();
    for &(start, nblocks) in &pass.held {
        acc.record(0, start, nblocks);
    }
    match acc.finish(hw, &slab_vals)? {
        SweepPlan::Complete {
            orphans,
            total_blocks,
        } => {
            pass.orphans = orphans
                .into_iter()
                .map(|r| (r.start.as_u32(), r.nblocks))
                .collect();
            pass.blocks = total_blocks;
        }
        SweepPlan::Aborted(reason) => {
            let msg = match reason {
                SweepAbortReason::OverlappingNames => {
                    "two names, or a name and a free list, overlap"
                }
                SweepAbortReason::PastHighWater => "a name lies past the high-water mark",
                SweepAbortReason::UnexplainedMajorityOrphans => {
                    "the orphans are over half of the index and no restart or failed writer explains them"
                }
                SweepAbortReason::SecondWalkDisagreed => {
                    "a second walk named other extents or orphans"
                }
            };
            pass.why = Some(msg.to_owned());
        }
    }
    Ok(pass)
}

fn sweep_locked_inner(rel: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    // SAFETY: reads relation locator.
    let loc = unsafe { *sift_f2_pg_rel_locator(rel) };
    let hint_snap = orphan_hint_read(loc);
    let hinted = hint_snap.is_pending();
    let mut s = run_sweep_walk(rel)?;
    let mut complete = s.why.is_none();
    if complete {
        let hw = s.high_water();
        let root_swept = fsm_meta_ref(&s.root).swept_start;
        if s.blocks.saturating_mul(100) > u64::from(hw).saturating_mul(50) {
            if check_orphans_safe(hw, s.blocks, root_swept, shm_life(), hinted, || true).is_err() {
                s.why = Some(
                    "the orphans are over half of the index and no restart or failed writer explains them"
                        .to_owned(),
                );
                complete = false;
            } else {
                let t = run_sweep_walk(rel)?;
                let same = t.why.is_none()
                    && t.file == s.file
                    && t.nblocks == s.nblocks
                    && t.meta_bytes == s.meta_bytes
                    && t.root == s.root
                    && t.named == s.named
                    && t.held.len() == s.held.len()
                    && t.blocks == s.blocks
                    && t.orphans == s.orphans;
                if !same {
                    s.why = Some("a second walk named other extents or orphans".to_owned());
                    complete = false;
                }
            }
        }
    }
    let relname = rel_name_str(rel);
    if !complete {
        let why = s.why.as_deref().unwrap_or("unknown");
        log_pg(
            0,
            &format!("sift index \"{relname}\": the orphan sweep gave up: {why}"),
        );
        return Ok(0);
    }
    let blocks = s.blocks;
    let mut parts = Vec::new();
    for (k, &cnt) in s.named.iter().enumerate() {
        if cnt > 0 {
            let lbl_ptr = sift_f2_block_label(k as u32);
            // SAFETY: `sift_f2_block_label` returns a static C string.
            let lbl = unsafe { CStr::from_ptr(lbl_ptr) }.to_str().unwrap_or("");
            parts.push(format!("{lbl} {cnt}"));
        }
    }
    log_pg(
        0,
        &format!(
            "sift index \"{relname}\": the orphan sweep named {}; named extents {}; orphans {blocks}",
            parts.join(", "),
            s.held.len()
        ),
    );
    if blocks > 0 {
        // SAFETY: reads standby stream flag and next fxid.
        let safexid = unsafe {
            if sift_f2_pg_standby_streams() {
                sift_f2_pg_next_fxid()
            } else {
                0
            }
        };
        // SAFETY: phase visit telemetry.
        unsafe { sift_f2_pg_phase_visit(10) };
        let exts: Vec<CSiftExtent> = s
            .orphans
            .iter()
            .map(|&(start, nblocks)| CSiftExtent { start, nblocks })
            .collect();
        for chunk in exts.chunks(SIFT_FSM_PAGE_CAP) {
            release_inner(rel, chunk, safexid)?;
        }
        let _ = reclaim_rel_inner(rel, false, false)?;
        log_pg(
            1,
            &format!("sift index \"{relname}\": the orphan sweep freed {blocks} blocks"),
        );
    }
    // SAFETY: updates clean-sweep cache or stamps root.
    let remembered = unsafe { sift_f2_pg_swept_clean_op(&loc, 2) };
    if blocks > 0 || fsm_meta_ref(&s.root).pool_mask != 0 || !remembered {
        mark_swept_inner(rel)?;
    }
    orphan_hint_clear(loc, hint_snap);
    Ok(blocks)
}

/// Direct C-ABI export replacing `sift_fsm_names_all_extents`.
pub(crate) extern "C" fn sift_fsm_names_all_extents(_rel: *mut c_void) -> bool {
    true
}

pub(crate) fn sweep_orphans_inner(rel: *mut sift_abi::HostRel) -> Result<u64, SiftError> {
    if !unsafe { sift_f2_pg_rel_can_sweep(rel) } {
        return Ok(0);
    }
    let mut had_rel = false;
    let got = sift_pg_base::guard::host_out(false, |output, e| unsafe {
        sift_f2_pg_sweep_lock_try(rel, &mut had_rel, output, e)
    })?;
    if !got {
        return Ok(0);
    }
    struct SweepLockGuard {
        rel: *mut sift_abi::HostRel,
        had_rel: bool,
    }
    impl Drop for SweepLockGuard {
        fn drop(&mut self) {
            unsafe { sift_f2_pg_sweep_unlock(self.rel, self.had_rel, true) };
        }
    }
    let _lock_guard = SweepLockGuard { rel, had_rel };
    meta_pool_drain_inner(rel)?;
    let mut old_cx = ptr::null_mut();
    let sweep_cx = sift_pg_base::guard::host_out(ptr::null_mut(), |output, e| unsafe {
        sift_f2_pg_sweep_mcxt_enter_try(&mut old_cx, output, e)
    })?;
    struct SweepMcxtGuard {
        old: *mut c_void,
        cx: *mut c_void,
    }
    impl Drop for SweepMcxtGuard {
        fn drop(&mut self) {
            unsafe { sift_f2_pg_sweep_mcxt_leave(self.old, self.cx) };
        }
    }
    let _mcxt_guard = SweepMcxtGuard {
        old: old_cx,
        cx: sweep_cx,
    };
    sweep_locked_inner(rel)
}

/// Direct C-ABI export replacing `sift_fsm_sweep_orphans`.
///
/// # Safety
/// `rel` must be a valid PG `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsm_sweep_orphans(rel: *mut sift_abi::HostRel) -> u64 {
    if !unsafe { sift_f2_pg_rel_can_sweep(rel) } {
        return 0;
    }
    pg_call_res(rel, || sweep_orphans_inner(rel))
}
