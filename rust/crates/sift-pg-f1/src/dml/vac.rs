pub use crate::dml::mvcc::CSiftTblDel;
pub use crate::dml::scan::CSiftTblRowVer;
pub use crate::dml::tomb_dv::CSiftTomb;
use crate::guard::opt_slice;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub use sift_abi::ffi::CItemPointerData;
use sift_table_f1::vac_engine::{
    F1CopyCounter, F1DelLookup, F1MaintRuntime, F1TombView, F1VacBatch, F1VacOracle,
    F1ValidateTidSet, FROZEN_XID, SIFT_TBL_REC_DEAD, TombKeepAction, WbufRecAction, xid_precedes,
};
const _: () = assert!(size_of::<CSiftTblDel>() == 40);
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1WbufSpan {
    pub vbase: u64,
    pub vcap: u32,
    pub pad: u32,
}
#[derive(Copy, Clone, Debug, Default)]
pub struct CF1VacSummary {
    pub newest_kept: u32,
    pub batches: c_int,
    pub removed: u64,
    pub cleared: i64,
    pub live: f64,
    pub dead: f64,
    pub group_dead: f64,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF1TombCtx {
    pub batch: *mut c_void,
    pub st: *const sift_abi::HostTableState,
    pub tomb: *const c_void,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF1CopyCtx {
    pub counter: F1CopyCounter,
    pub st: *const sift_abi::HostTableState,
}
use crate::dml::leaf::{
    t1_xid_did_commit as sift_t1_xid_did_commit, t1_xid_in_progress as sift_t1_xid_in_progress,
    t1_xid_is_current as sift_t1_xid_is_current,
};
#[inline]
unsafe fn tomb_hot_pred(tomb: *const c_void, key: u64, pred: *mut u64) -> bool {
    let mut ok = false;
    let mut eb = sift_abi::SiftErrBuf::default();
    let st = unsafe {
        crate::guard::run_ffi(&mut eb, || {
            crate::tomb::runtime::sift_rs_f1_tomb_hot_pred(tomb.cast(), key, pred, &mut ok)
        })
    };
    st == sift_abi::SiftStatus::Ok && ok
}
thread_local! {
    static F1_MAINT_RT: RefCell<F1MaintRuntime> = RefCell::new(F1MaintRuntime::default());
}
struct PgVacOracle {
    st: *const sift_abi::HostTableState,
    tomb: *const c_void,
}
impl F1VacOracle for PgVacOracle {
    fn xid_did_commit(&mut self, xid: u32) -> bool {
        sift_t1_xid_did_commit(xid)
    }
    fn xid_aborted(&mut self, xid: u32) -> bool {
        crate::dml::mvcc::sift_tbl_xid_aborted(xid)
    }
    fn xid_in_progress(&mut self, xid: u32) -> bool {
        sift_t1_xid_in_progress(xid)
    }
    fn xid_is_current(&mut self, xid: u32) -> bool {
        sift_t1_xid_is_current(xid)
    }
    fn del_state(&mut self, key: u64) -> F1DelLookup {
        let mut del = CSiftTblDel::default();
        unsafe { crate::dml::mvcc::sift_tbl_del_state(self.st, key, (&raw mut del)) };
        F1DelLookup {
            state: del.state,
            xid: del.xid,
            hot: del.hot,
            succ: del.succ,
        }
    }
    fn hot_member(&mut self, key: u64) -> bool {
        if self.tomb.is_null() {
            return false;
        }
        unsafe { tomb_hot_pred(self.tomb, key, ptr::null_mut()) }
    }
}
#[inline]
fn ip_to_key(ip: CItemPointerData) -> u64 {
    let blk = (u64::from(ip.bi_hi) << 16) | u64::from(ip.bi_lo);
    (blk << 16) | u64::from(ip.ip_posid)
}
#[inline]
fn tomb_to_view(e: &CSiftTomb) -> F1TombView {
    F1TombView {
        key: e.key,
        xid: e.xid,
        cid: e.cid,
        succ: e.succ,
        kind: e.kind,
        flags: e.flags,
    }
}
pub(crate) fn sift_rs_f1_vac_batch_new(oldest: u32, budget: u64) -> *mut c_void {
    Box::into_raw(Box::new(F1VacBatch::new(oldest, budget))).cast::<c_void>()
}
pub(crate) unsafe fn sift_rs_f1_vac_batch_free(batch: *mut c_void) {
    if !batch.is_null() {
        let _ = unsafe { Box::from_raw(batch.cast::<F1VacBatch>()) };
    }
}
pub(crate) unsafe fn sift_rs_f1_vac_batch_runs_room(batch: *const c_void) -> c_int {
    if batch.is_null() {
        return 0;
    }
    unsafe { &*batch.cast::<F1VacBatch>() }.runs_room()
}
pub(crate) unsafe fn sift_rs_f1_vac_batch_is_full(batch: *const c_void) -> bool {
    if batch.is_null() {
        return false;
    }
    unsafe { &*batch.cast::<F1VacBatch>() }.is_full()
}
pub(crate) unsafe fn sift_rs_f1_vac_batch_add_runs(
    batch: *mut c_void,
    runs: *const [u64; 2],
    n: c_int,
    sb_lo: u32,
    sb_hi: u32,
) {
    if batch.is_null() {
        return;
    }
    let (b, slice) = unsafe {
        (
            &mut *batch.cast::<F1VacBatch>(),
            opt_slice(runs, n.max(0) as usize),
        )
    };
    let pairs: Vec<(u64, u64)> = slice.iter().map(|r| (r[0], r[1])).collect();
    b.push_dead_runs(&pairs, sb_lo, sb_hi);
}
pub(crate) unsafe fn sift_rs_f1_vac_batch_prepare_drain(
    batch: *mut c_void,
    sb_lo_out: &mut u32,
    sb_hi_out: &mut u32,
) -> bool {
    if batch.is_null() {
        return false;
    }
    let (any, lo, hi) = unsafe { &mut *batch.cast::<F1VacBatch>() }.prepare_drain();
    *sb_lo_out = lo;
    *sb_hi_out = hi;
    any
}
pub(crate) unsafe fn sift_rs_f1_vac_batch_finish_drain(batch: *mut c_void, cleared: i64) {
    if !batch.is_null() {
        unsafe { &mut *batch.cast::<F1VacBatch>() }.finish_drain(cleared);
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_vac_dead_has(
    ip: *mut CItemPointerData,
    state: *mut c_void,
) -> bool {
    if ip.is_null() || state.is_null() {
        return false;
    }
    let (key, b) = unsafe { (ip_to_key(*ip), &*state.cast::<F1VacBatch>()) };
    b.dead_has(key)
}
pub(crate) unsafe extern "C" fn sift_rs_f1_vac_index_dead_has(
    ip: *mut CItemPointerData,
    state: *mut c_void,
) -> bool {
    if ip.is_null() || state.is_null() {
        return false;
    }
    let (key, b) = unsafe { (ip_to_key(*ip), &*state.cast::<F1VacBatch>()) };
    b.index_dead_has(key)
}
pub(crate) unsafe fn sift_rs_f1_vac_eval_wbuf_rec(
    batch: *mut c_void,
    st: *const sift_abi::HostTableState,
    vblock: u32,
    off: u16,
    rec_flags: *mut u16,
    rec_xmin: *mut u32,
) -> bool {
    if batch.is_null() || st.is_null() || rec_flags.is_null() || rec_xmin.is_null() {
        return false;
    }
    let mut oracle = PgVacOracle {
        st,
        tomb: ptr::null(),
    };
    let (b, flags, xmin) = unsafe {
        (
            &mut *batch.cast::<F1VacBatch>(),
            &mut *rec_flags,
            &mut *rec_xmin,
        )
    };
    match b.eval_wbuf_record(&mut oracle, vblock, off, *flags, *xmin) {
        WbufRecAction::Unchanged => false,
        WbufRecAction::MarkDead => {
            *flags |= SIFT_TBL_REC_DEAD;
            true
        }
        WbufRecAction::FreezeXmin => {
            *xmin = FROZEN_XID;
            true
        }
    }
}
pub(crate) unsafe fn sift_rs_f1_vac_group_dead_step(
    batch: *mut c_void,
    st: *const sift_abi::HostTableState,
    e: *const CSiftTomb,
    wbufs: *const CF1WbufSpan,
    nwbuf: c_int,
) {
    if batch.is_null() || st.is_null() || e.is_null() {
        return;
    }
    let mut oracle = PgVacOracle {
        st,
        tomb: ptr::null(),
    };
    let (b, tv, spans_c) = unsafe {
        (
            &mut *batch.cast::<F1VacBatch>(),
            tomb_to_view(&*e),
            opt_slice(wbufs, nwbuf.max(0) as usize),
        )
    };
    let spans: Vec<(u64, u32)> = spans_c.iter().map(|s| (s.vbase, s.vcap)).collect();
    b.eval_group_dead_entry(&mut oracle, &tv, &spans);
}
pub(crate) unsafe fn sift_rs_f1_vac_note_passed_step(
    batch: *mut c_void,
    st: *const sift_abi::HostTableState,
    tomb: *const c_void,
    e: *const CSiftTomb,
) {
    if batch.is_null() || st.is_null() || e.is_null() {
        return;
    }
    let mut oracle = PgVacOracle { st, tomb };
    let (b, tv) = unsafe { (&mut *batch.cast::<F1VacBatch>(), tomb_to_view(&*e)) };
    b.note_passed_entry(&mut oracle, &tv);
}
pub(crate) unsafe fn sift_rs_f1_vac_sort_passed(batch: *mut c_void) {
    if !batch.is_null() {
        unsafe { &mut *batch.cast::<F1VacBatch>() }.sort_passed();
    }
}
pub(crate) unsafe extern "C" fn sift_rs_f1_vac_tomb_keep(
    e: *mut CSiftTomb,
    arg: *mut c_void,
) -> bool {
    unsafe {
        if e.is_null() || arg.is_null() {
            return false;
        }
        let (ctx, ent) = (&*arg.cast::<CF1TombCtx>(), &mut *e);
        if ctx.batch.is_null() {
            return false;
        }
        let mut oracle = PgVacOracle {
            st: ctx.st,
            tomb: ctx.tomb,
        };
        let b = &mut *ctx.batch.cast::<F1VacBatch>();
        let tv = tomb_to_view(ent);
        match b.eval_tomb_keep(&mut oracle, &tv) {
            TombKeepAction::Drop => false,
            TombKeepAction::KeepUnchanged => true,
            TombKeepAction::KeepRewrite { new_succ } => {
                ent.succ = new_succ;
                ent.xid = FROZEN_XID;
                ent.cid = 0;
                true
            }
        }
    }
}
pub(crate) unsafe fn sift_rs_f1_vac_note_and_live(
    batch: *mut c_void,
    xid: u32,
    add_group_live: bool,
    group_live: f64,
) {
    if batch.is_null() {
        return;
    }
    let b = unsafe { &mut *batch.cast::<F1VacBatch>() };
    if add_group_live {
        b.live += group_live - b.group_dead;
    } else {
        b.note_xid(xid);
    }
}
pub(crate) unsafe fn sift_rs_f1_vac_summary(batch: *const c_void, out: &mut CF1VacSummary) {
    if batch.is_null() {
        return;
    }
    let b = unsafe { &*batch.cast::<F1VacBatch>() };
    *out = CF1VacSummary {
        newest_kept: b.newest_kept,
        batches: b.batches,
        removed: b.removed,
        cleared: b.cleared,
        live: b.live,
        dead: b.dead,
        group_dead: b.group_dead,
    };
}
pub(crate) fn sift_rs_f1_maint_set_flag(which: c_int, val_u64: u64) {
    F1_MAINT_RT.with(|c| {
        let mut rt = c.borrow_mut();
        match which {
            1 => rt.maintaining = val_u64 != 0,
            2 => rt.pass_max_active = val_u64 as i32,
            3 => rt.space_cap = val_u64,
            4 => rt.merge_cap = val_u64,
            5 => rt.pass_cleared = val_u64 != 0,
            6 => rt.worker_tombs = val_u64,
            7 => rt.worker_scans = val_u64,
            _ => {}
        }
    });
}
pub(crate) fn sift_rs_f1_maint_get_flag(which: c_int) -> u64 {
    F1_MAINT_RT.with(|c| {
        let rt = c.borrow();
        match which {
            1 => u64::from(rt.maintaining),
            2 => rt.pass_max_active as u64,
            3 => rt.space_cap,
            4 => rt.merge_cap,
            5 => u64::from(rt.merge_capped),
            6 => rt.merge_bytes,
            7 => rt.worker_tombs,
            8 => rt.worker_scans,
            _ => 0,
        }
    })
}
pub(crate) fn sift_rs_f1_maint_merge_done(bytes: u64, cap: u64) {
    F1_MAINT_RT.with(|c| c.borrow_mut().record_merge_finish(bytes, cap));
}
pub(crate) fn sift_rs_f1_maint_pass_worked(
    promoted: c_int,
    merged: c_int,
    blocks_before: u32,
    blocks_after: u32,
) -> bool {
    F1_MAINT_RT.with(|c| {
        c.borrow()
            .pass_found_work(promoted, merged, blocks_before, blocks_after)
    })
}
pub(crate) fn sift_rs_f1_maint_worker_idle(
    initial: bool,
    first_is_space: bool,
    found_work: bool,
    cur_idle: c_int,
) -> c_int {
    F1_MAINT_RT.with(|c| {
        let rt = c.borrow();
        if initial {
            rt.worker_initial_idle(first_is_space, found_work)
        } else {
            rt.worker_next_idle(found_work, cur_idle)
        }
    })
}
pub(crate) fn sift_rs_f1_tomb_is_older(xid: u32, horizon: u32) -> bool {
    xid != FROZEN_XID && xid_precedes(xid, horizon)
}
pub(crate) fn sift_rs_f1_copy_new(st: *const sift_abi::HostTableState, oldest: u32) -> *mut c_void {
    Box::into_raw(Box::new(CF1CopyCtx {
        counter: F1CopyCounter::new(oldest),
        st,
    }))
    .cast::<c_void>()
}
pub(crate) unsafe fn sift_rs_f1_copy_keep(rv: *const CSiftTblRowVer, arg: *mut c_void) -> bool {
    if rv.is_null() || arg.is_null() {
        return false;
    }
    let (r, ctx) = unsafe { (&*rv, &mut *arg.cast::<CF1CopyCtx>()) };
    let mut oracle = PgVacOracle {
        st: ctx.st,
        tomb: ptr::null(),
    };
    ctx.counter.classify(&mut oracle, r.key, r.flags, r.xmin)
}
pub(crate) unsafe fn sift_rs_f1_copy_finish(
    ctx: *mut c_void,
    num_tuples: *mut f64,
    tups_vacuumed: *mut f64,
    tups_recently_dead: *mut f64,
) {
    unsafe {
        if ctx.is_null() {
            return;
        }
        let boxed = Box::from_raw(ctx.cast::<CF1CopyCtx>());
        if !num_tuples.is_null() {
            *num_tuples = boxed.counter.num_tuples;
        }
        if !tups_vacuumed.is_null() {
            *tups_vacuumed = boxed.counter.tups_vacuumed;
        }
        if !tups_recently_dead.is_null() {
            *tups_recently_dead = boxed.counter.tups_recently_dead;
        }
    }
}
pub(crate) unsafe fn sift_rs_f1_validate_root(tomb: *const c_void, mut key: u64) -> u64 {
    if tomb.is_null() {
        return key;
    }
    let mut pred = 0u64;
    while unsafe { tomb_hot_pred(tomb, key, &mut pred) } {
        key = pred;
    }
    key
}
pub(crate) fn sift_rs_f1_tidset_new(max: usize) -> *mut c_void {
    Box::into_raw(Box::new(F1ValidateTidSet::new(max))).cast::<c_void>()
}
pub(crate) unsafe fn sift_rs_f1_tidset_push(set: *mut c_void, addr: u64) -> bool {
    if set.is_null() {
        return false;
    }
    unsafe { &mut *set.cast::<F1ValidateTidSet>() }.push(addr)
}
pub(crate) unsafe fn sift_rs_f1_tidset_full(set: *const c_void) -> bool {
    if set.is_null() {
        return true;
    }
    unsafe { &*set.cast::<F1ValidateTidSet>() }.is_full()
}
pub(crate) unsafe fn sift_rs_f1_tidset_has(set: *const c_void, addr: u64) -> bool {
    if set.is_null() {
        return false;
    }
    unsafe { &*set.cast::<F1ValidateTidSet>() }.contains(addr)
}
pub(crate) unsafe fn sift_rs_f1_tidset_next(set: *mut c_void, out: &mut i64) -> bool {
    if set.is_null() {
        return false;
    }
    if let Some(v) = unsafe { &mut *set.cast::<F1ValidateTidSet>() }.next_addr() {
        *out = v as i64;
        true
    } else {
        false
    }
}
pub(crate) unsafe fn sift_rs_f1_tidset_free(set: *mut c_void) {
    if !set.is_null() {
        let _ = unsafe { Box::from_raw(set.cast::<F1ValidateTidSet>()) };
    }
}
