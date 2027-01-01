use crate::cd::fold_orch::Trail;
#[cfg(feature = "testing")]
use crate::cd::fold_orch::trail_page_at_cb;
#[cfg(feature = "testing")]
use crate::host::pg_mcxt_delete;
use crate::leaf::cd_fold::*;
use core::marker::PhantomData;
#[cfg(feature = "testing")]
use sift_abi::pg::BLCKSZ;
use sift_pg_base::pg::McxtOps;
pub fn cd_rel_is_index(rel: &sift_abi::HostRel) -> bool {
    let rfl = crate::leaf::rel_flags(rel);
    (rfl & (1 << 4)) != 0
}
pub fn cd_xlog_pages_written() -> u64 {
    crate::leaf::cd_env_io().map_or(0, |e| e.u2)
}
pub unsafe fn cd_gc_commit_empty(
    rel: &HostRel,
    pid: u64,
    e: &CSiftPartitionEntry,
    release: &[CSiftExtent],
    dirs: &[u32],
) {
    let edit = crate::types::CSiftManifestEdit {
        part_id: pid,
        key_lo: e.key_lo.as_ptr(),
        set_col_delta: true,
        new_col_delta: unsafe { core::ptr::read(ptr::from_ref(&cd_anchor_none()).cast()) },
        release: release.as_ptr().cast_mut(),
        nrelease: release.len() as c_int,
        struct_release: dirs.as_ptr().cast_mut(),
        nstruct_release: dirs.len() as c_int,
        ..Default::default()
    };
    unsafe { sift_manifest_commit(rel.as_ptr(), ptr::from_ref(&edit)) };
}
pub unsafe fn cd_gc_replace_segment(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    trail: &mut Trail,
    npages: c_int,
    plan: &CSiftColDeltaCompactPlan,
    pfx: &CSiftColDeltaAnchor,
) {
    crate::leaf::cd_visit_id(22);
    let mut co = unsafe { CarryChain::new(rel, e) };
    let pfx_a = *pfx;
    if cd_anchor_has_chain(&pfx_a) {
        co.set_prefix(pfx_a);
    }
    let next = cd_read_next_fxid();
    unsafe {
        let src = CSiftColDeltaPageSource {
            ctx: ptr::from_mut(trail).cast(),
            npages,
            page: crate::cd::fold_orch::trail_page_cb,
            skip: 0,
        };
        co.feed(&plan.fate, &src, next, None);
        co.seal();
    }
    let t_rs = &trail.rs;
    let t_ndir = t_rs.dir_blks.len() as c_int;
    let mut rl = sift_rs_trail_extents(t_rs, t_rs.from, npages.max(0) as usize);
    let mut sr_vec =
        if t_rs.from == 0 { t_rs.dir_blks.clone() } else { t_rs.dir_blks.iter().take(1).copied().collect() };
    let out_a = *co.anchor();
    let d = co.disk();
    if !d.replace_blks.is_empty() {
        let blk1 = if t_ndir > 1 { t_rs.dir_blks[1] } else { INVALID_BLOCK_NUMBER };
        let ok = sift_rs_replace_segment_release_valid(
            (sr_vec.len() + d.replace_blks.len()) as c_int,
            t_ndir,
            d.replace_blks.len() as c_int,
            d.replace_blks[0],
            blk1,
        );
        if !ok {
            cd_corrupt_raise(rel, "GC replace_segment release mismatch");
        }
        sr_vec.extend_from_slice(&d.replace_blks);
    }
    let edit = crate::types::CSiftManifestEdit {
        part_id: e.part_id,
        key_lo: e.key_lo.as_ptr(),
        set_col_delta: true,
        new_col_delta: unsafe { core::ptr::read(ptr::from_ref(&out_a).cast()) },
        release: rl.as_mut_ptr(),
        nrelease: rl.len() as c_int,
        struct_release: if sr_vec.is_empty() { ptr::null_mut() } else { sr_vec.as_mut_ptr() },
        nstruct_release: sr_vec.len() as c_int,
        ..Default::default()
    };
    unsafe {
        sift_manifest_commit(rel.as_ptr(), ptr::from_ref(&edit));
        d.replace_blks.clear();
        co.finish(true);
    }
}
pub fn cd_manifest_read_cd(rel: &HostRel, e: &CSiftPartitionEntry) -> CSiftColDeltaAnchor {
    let raw = unsafe { sift_manifest_read_col_delta(rel, ptr::from_ref(e).cast()) };
    unsafe { ptr::read(ptr::from_ref(&raw).cast()) }
}
pub fn cd_fold_due(rel: &HostRel, a: CSiftColDeltaAnchor, e: &CSiftPartitionEntry) -> bool {
    unsafe { sift_f2_fold_due(rel.as_ptr(), a, e.total_bytes) }
}
pub fn cd_horizon(hz: CFullTransactionId) -> Result<CSiftColDeltaHorizon, SiftError> {
    let ctx = pg_alloc_in(ptr::null_mut(), size_of::<CXidHorizonCache>(), true)?.cast();
    unsafe { sift_xid_horizon_init(ctx, hz) };
    Ok(CSiftColDeltaHorizon { ctx, status: sift_col_delta_horizon_status })
}
#[cfg(feature = "testing")]
pub unsafe fn cd_test_classify_bytes(
    rel: &HostRel,
    e: &SiftPartitionEntry,
    hz_u64: u64,
    trail: &mut Trail,
) -> Result<i64, SiftError> {
    unsafe {
        let parts = read_parts_vec(rel, e, None, None, None, None)?
            .ok_or_else(|| SiftError::invariant("incomplete unbounded part list read"))?;
        let mut cx = ptr::null_mut();
        host_result!(sift_f2s3_chk_mcxt_create_try(c"sift delta classification".as_ptr(), &mut cx))?;
        let live = sift_col_delta_sorted_gens(parts.iter().map(|p| p.part_gen));
        let mut hc: CXidHorizonCache = FromZeros::new_zeroed();
        sift_xid_horizon_init(&mut hc, CFullTransactionId { value: hz_u64 });
        let hz = CSiftColDeltaHorizon { ctx: &mut hc, status: sift_col_delta_horizon_status };
        let _outer_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let mut pass = sift_col_delta_pass_begin(&live, &live, &hz, u32::MAX);
        for j in 0..trail.npages {
            let (mut seq, mut left, page) = cd_trail_page(trail, j)?;
            let pg = page.as_ptr();
            let used = usize::from(sift_pg_base::pg::buf::page_lower(pg.cast())).saturating_sub(SIFT_PAGE_HDR_SIZE);
            let first = pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + 64);
            let end = pg.cast::<u8>().add(SIFT_PAGE_HDR_SIZE + used);
            let mut recs: CSiftColDeltaRecs = FromZeros::new_zeroed();
            let mut h = CSiftColDeltaEntryHdr::default();
            let mut rec = ptr::null();
            sift_col_delta_recs_init(&mut recs, first, end);
            while left > 0 && sift_col_delta_recs_next(&mut recs, &mut rec, ptr::from_mut(&mut h).cast()) {
                left -= 1;
                let _ = sift_col_delta_pass_class(&mut pass, &h, seq);
                seq += 1;
            }
        }
        let bytes = crate::leaf::cd_mcxt_allocated(&*cx.cast()) as i64;
        drop(pass);
        drop(_outer_mcxt);
        pg_mcxt_delete(cx);
        Ok(bytes)
    }
}
/* ---- CDDIR / ParView / Cov helpers (`cd_api.rs`) ---- */
pub fn cd_cddir_cov_append_prep(
    page: &mut [u8; sift_abi::SIFT_RS_BLCKSZ],
    ents: &[CSiftColDeltaDirEntry],
    ncov: u32,
    ep: u32,
) {
    use crate::common::SIFT_CDDIR_CHAIN_MASK;
    use sift_table_f2::col_delta::dir_cov::{DirHdr, PAGE_DATA_OFF, cov_page_room, page_is_v2};
    let mut hdr = DirHdr::decode_le(&page[PAGE_DATA_OFF..]);
    if !page_is_v2(page)
        || hdr.total_delta_pages != ep
        || ents.is_empty()
        || !cov_page_room(page, ents.len() as c_int, ncov)
    {
        unsafe { cd_invariant_fail(c"CDDIR v2 append exceeds page bounds") };
    }
    if hdr.flags & SIFT_CDDIR_CHAIN_MASK == 0 {
        hdr.flags |= SIFT_CDDIR_CHAIN_MASK;
        hdr.chain_mask = u32::MAX;
    }
    for entry in ents {
        hdr.chain_mask |= crate::leaf::cd_disk::cd_chain_mask(entry.attnum_bloom);
    }
    hdr.encode_le(&mut page[PAGE_DATA_OFF..]);
}
pub unsafe fn cd_invariant_fail(msg: &'static core::ffi::CStr) -> ! {
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        crate::leaf::sift_f2_pg_cd_op_try(
            2,
            &mut CSiftF2PgIo { a: 6, b: 2, cp0: msg.as_ptr().cast(), ..Default::default() },
            &mut eb,
        )
    };
    unsafe { sift_pg_raise_status(ptr::null_mut(), st, &eb) }
}
/* ---- Patch widening ---- */
pub(super) fn sift_col_delta_patch_widen(p: &mut CSiftColDeltaPatch, scale: u8) -> Result<(), SiftError> {
    if u32::from((p.flags & SIFT_CDCOL_KIND_MASK) >> 1) != SIFT_CELL_INT {
        return Ok(());
    }
    if p.flags & SIFT_CDCOL_IS_NULL == 0 {
        (p.val_bits, p.vlen) = crate::leaf::cd_num64_varlena(p.val_bits as i64, scale)?;
    }
    p.flags = (p.flags & !SIFT_CDCOL_KIND_MASK) | ((SIFT_CELL_STR as u8) << 1);
    Ok(())
}
/// Hands each row of a column that has a newer value in the granule to `set`, as text in the current context.
pub unsafe fn sift_col_delta_patch_widened(
    gb: &CSiftF2GranuleBuf,
    attnum: i16,
    scale: u8,
    mut set: impl FnMut(usize, Option<&[u8]>),
) -> Result<(), SiftError> {
    let mut it: CSiftColDeltaPatchIter = FromZeros::new_zeroed();
    let arg = if gb.patch.is_some() { gb.patch_arg.cast() } else { ptr::null() };
    unsafe { sift_col_delta_patches_of(&mut it, arg, attnum) };
    let cx = unsafe { &*sift_r3_mcxt_current() };
    while let Some(mut p) = unsafe { patch_iter_next(&mut it) } {
        sift_col_delta_patch_widen(&mut p, scale)?;
        let value = if p.flags & SIFT_CDCOL_IS_NULL != 0 {
            None
        } else {
            let bytes = unsafe { opt_slice(p.val_bits as *const u8, usize::from(p.vlen)) };
            Some(&*cx.alloc_slice(bytes)?)
        };
        set(usize::from(p.row_ordinal), value);
    }
    Ok(())
}
/* ---- EPQ / Watch / WalkRev / FoldIdx / Foreign hooks ---- */
pub fn cd_epq_arm_xact() {
    crate::leaf::dispatch::cd::cd_epq_arm_xact();
}
pub fn cd_snap_mvcc_cid(snap: &sift_abi::HostSnap) -> Option<u32> {
    (crate::leaf::snap_type_of(snap) == SNAPSHOT_MVCC).then(|| crate::leaf::snap_curcid_of(snap))
}
pub use crate::leaf::rel_locator as cd_rel_loc;
pub fn cd_entry_watch_fields(e: &CSiftPartitionEntry, pid: &mut u64, mblk: &mut u32, mgen: &mut u64, tblk: &mut u32) {
    *pid = e.part_id;
    *mblk = e.manifest_blk;
    *mgen = e.manifest_gen;
    *tblk = crate::host::partentry_disk_tail_blk(e);
}
pub type WatchVisitFn = unsafe extern "C" fn(*mut c_void, u32, *const c_char, u32) -> bool;
pub type ReverseVisitFn = unsafe extern "C" fn(*mut c_void, *const c_char, c_int);
/// A C callback for the pages of a delta chain, with the state that it changes.
#[derive(Copy, Clone, Debug)]
pub struct PageVisit<'a, F> {
    call: F,
    state: *mut c_void,
    borrow: PhantomData<&'a mut ()>,
}
impl<'a, F: Copy> PageVisit<'a, F> {
    /// # Safety
    /// `call` takes a `T` as its first argument.
    pub unsafe fn new<T>(call: F, state: &'a mut T) -> Self {
        Self { call, state: ptr::from_mut(state).cast(), borrow: PhantomData }
    }
}
impl PageVisit<'_, WatchVisitFn> {
    pub fn visit(&self, blk: u32, page: &[u8], from_used: u32) -> Result<bool, SiftError> {
        let (p1, cp0) = (self.call as *mut c_void, page.as_ptr().cast());
        let mut io = CSiftF2PgIo { a: 2, p1, p2: self.state, cp0, b: blk, c: from_used, ..Default::default() };
        crate::leaf::cd_callback_op(&mut io)?;
        Ok(io.b0)
    }
}
impl PageVisit<'_, ReverseVisitFn> {
    pub fn visit(&self, page: &[u8], depth: c_int) -> Result<(), SiftError> {
        let (p1, cp0) = (self.call as *mut c_void, page.as_ptr().cast());
        let i0 = i64::from(depth);
        crate::leaf::cd_callback_op(&mut CSiftF2PgIo { a: 3, p1, p2: self.state, cp0, i0, ..Default::default() })
    }
}
/// Page `i` of a trail: the sequence of its first record, how many records it holds, and its bytes.
#[cfg(feature = "testing")]
pub fn cd_trail_page(trail: &mut Trail, i: c_int) -> Result<(u32, u32, &[u8]), SiftError> {
    let (p1, p2) = (trail_page_at_cb as *mut c_void, ptr::from_mut(trail).cast());
    let mut io = CSiftF2PgIo { a: 4, p1, p2, i0: i64::from(i), ..Default::default() };
    crate::leaf::cd_callback_op(&mut io)?;
    Ok((io.b, io.c, unsafe { opt_slice(io.cp1.cast::<u8>(), BLCKSZ) }))
}
pub fn cd_foreign_env(
    rel: Option<&HostRel>,
    loc: &mut RelFileLocator,
    prim: &mut bool,
    xmin: &mut u32,
    tick: &mut u64,
) {
    if !FOREIGN_REGISTERED.get() {
        unsafe { sift_cache_register(&FOREIGN_CACHE_KIND.0) };
        FOREIGN_REGISTERED.set(true);
    }
    let mut rfl = 0u8;
    if let Some(rel) = rel {
        rfl = crate::leaf::rel_flags(rel);
        *loc = crate::leaf::rel_locator(rel);
    }
    let env = crate::leaf::cd_env_io().unwrap_or_default();
    *prim = (rfl & (1 << 1)) == 0;
    *xmin = env.i0 as u32;
    *tick = sift_cache_tick();
}
pub unsafe fn cd_foreign_finish_commit(changed: bool, tick: &mut u64) {
    *tick = sift_cache_tick();
    if changed {
        unsafe { sift_cache_commit() };
    }
}
pub unsafe fn cd_foreign_visit_hooks() {
    crate::leaf::cache::bump_chain_cache_pages();
    sift_f2_pg_point(c"sift-col-delta-foreign-visit");
    unsafe { sift_pg_base::pg::frame::pg_result(ptr::null_mut(), sift_pg_base::pg::check_interrupts) };
}
pub fn cd_corrupt_chain(rel: &sift_abi::HostRel, part_id: u64) -> ! {
    cd_corrupt_raise(rel, &format!("the column delta chain of partition {part_id} cannot be read."))
}
pub fn cd_corrupt_why(rel: &HostRel, why: &core::ffi::CStr, part_id: u64) -> ! {
    cd_corrupt_raise(rel, &format!("{} (partition {part_id}).", why.to_string_lossy()))
}
pub unsafe fn cd_foreign_emit_one(
    t: &CSiftColDeltaTarget,
    ops: &CSiftColDeltaOps,
    w: &mut CSiftColDeltaWriters,
    h: &ForeignEntryHdr,
) -> bool {
    cd_rec_is_of_row(h, t) && unsafe { cd_writers_add(w, h, ops) }
}
pub unsafe fn sift_col_delta_foreign_writers(
    rel: &HostRel,
    entry: &CSiftPartitionEntry,
    anchor: &CSiftColDeltaAnchor,
    t: &CSiftColDeltaTarget,
    ops: &CSiftColDeltaOps,
    appends: u64,
) -> CSiftColDeltaWriters {
    let mut w = CSiftColDeltaWriters::default();
    unsafe {
        sift_tbl_cd_foreign_writers_into(
            rel.as_ptr(),
            ptr::from_ref(entry).cast(),
            anchor,
            t,
            ptr::from_ref(ops).cast(),
            appends,
            ptr::from_mut(&mut w).cast(),
        );
    }
    w
}
#[repr(C)]
struct CSiftCompactFold {
    open: *const c_void,
    folded_leaves: *const c_void,
    folded_watermark: *const c_void,
    folded_part_digest: *const c_void,
    folded_granule_state: *const c_void,
    folds_part: *const c_void,
    folds_granule: *const c_void,
    row_tids: *const c_void,
    prepare: *const c_void,
    commit: *const c_void,
    finish: *const c_void,
}
unsafe impl Sync for CSiftCompactFold {}
unsafe extern "C" {
    static mut sift_compact_fold: *const c_void;
}
static COL_DELTA_FOLD: CSiftCompactFold = CSiftCompactFold {
    open: (crate::cd::fold_orch::sift_tbl_cd_fo_open as *const u8).cast(),
    folded_leaves: (crate::cd::fold_orch::sift_tbl_cd_fo_leaves as *const u8).cast(),
    folded_watermark: (crate::cd::fold_orch::sift_tbl_cd_fo_wm as *const u8).cast(),
    folded_part_digest: (crate::cd::fold_orch::sift_tbl_cd_fo_part_dig as *const u8).cast(),
    folded_granule_state: (crate::cd::fold_orch::sift_tbl_cd_fo_gran_state as *const u8).cast(),
    folds_part: (crate::cd::fold_orch::sift_tbl_cd_fo_folds_part as *const u8).cast(),
    folds_granule: (crate::cd::fold_orch::sift_tbl_cd_fo_folds_gran as *const u8).cast(),
    row_tids: (crate::cd::fold_orch::sift_tbl_cd_fo_row_tids as *const u8).cast(),
    prepare: (crate::cd::gc_orch::sift_tbl_cd_fo_prepare as *const u8).cast(),
    commit: (crate::cd::gc_orch::sift_tbl_cd_fo_commit as *const u8).cast(),
    finish: (crate::cd::fold_orch::sift_tbl_cd_fo_finish as *const u8).cast(),
};
pub unsafe fn sift_col_delta_fold_install() {
    unsafe { sift_compact_fold = ptr::from_ref(&COL_DELTA_FOLD).cast() };
}
