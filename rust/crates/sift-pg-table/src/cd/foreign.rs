pub use crate::cd::compact::CSiftColDeltaEntryHdr;
use crate::col_delta_abi::CSiftColDeltaWatch;
use crate::host_helpers::{host_alloc, host_free};
use core::cell::{Cell, RefCell};
use core::ffi::c_int;
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_shm::RelFileLocator;
use sift_table_f2::col_delta::{
    ForeignEntryHdr, ForeignKey, ForeignRun, lru_remove, lru_touch, merge_runs_tail,
    retain_runs_in_place, scan_matching_runs,
};
use std::collections::HashMap;
const INITIAL_RUN_CAP: usize = 8;
#[derive(Copy, Clone, Debug)]
pub struct CForeignHostOps {
    pub shared_cx: unsafe extern "C" fn() -> *mut HostMemCtx,
    pub resync_cx: unsafe extern "C" fn(),
    pub reset_cx: unsafe extern "C" fn(),
    pub cache_room: unsafe extern "C" fn(bytes: usize) -> bool,
}
impl From<&CSiftColDeltaEntryHdr> for ForeignEntryHdr {
    #[inline]
    fn from(h: &CSiftColDeltaEntryHdr) -> Self {
        Self {
            part_gen: h.part_gen,
            granule_id: h.granule_id,
            tid_blk: h.tid_blk,
            tid_off: h.tid_off,
            row_ordinal: h.row_ordinal,
            rec_bytes: h.rec_bytes,
            ncols: h.ncols,
            flags: h.flags,
            xmin: h.xmin,
            cid: h.cid,
        }
    }
}
impl From<ForeignEntryHdr> for CSiftColDeltaEntryHdr {
    #[inline]
    fn from(h: ForeignEntryHdr) -> Self {
        Self {
            part_gen: h.part_gen,
            granule_id: h.granule_id,
            tid_blk: h.tid_blk,
            tid_off: h.tid_off,
            row_ordinal: h.row_ordinal,
            rec_bytes: h.rec_bytes,
            ncols: h.ncols,
            flags: h.flags,
            xmin: h.xmin,
            cid: h.cid,
        }
    }
}
enum ForeignRuns {
    Pg {
        ptr: *mut ForeignRun,
        len: usize,
        cap: usize,
    },
    Rust(Vec<ForeignRun>),
}
impl ForeignRuns {
    fn new(host: Option<CForeignHostOps>) -> Self {
        if host.is_some() {
            Self::Pg {
                ptr: ptr::null_mut(),
                len: 0,
                cap: 0,
            }
        } else {
            Self::Rust(Vec::new())
        }
    }
    #[inline]
    fn len(&self) -> usize {
        match self {
            Self::Pg { len, .. } => *len,
            Self::Rust(v) => v.len(),
        }
    }
    #[inline]
    fn as_slice(&self) -> &[ForeignRun] {
        match self {
            Self::Pg { ptr, len, .. } => unsafe { opt_slice(*ptr, *len) },
            Self::Rust(v) => v.as_slice(),
        }
    }
    #[inline]
    fn as_mut_slice(&mut self) -> &mut [ForeignRun] {
        match self {
            Self::Pg { ptr, len, .. } => unsafe { opt_slice_mut(*ptr, *len) },
            Self::Rust(v) => v.as_mut_slice(),
        }
    }
    #[inline]
    fn needs_grow_bytes(&self) -> Option<usize> {
        match self {
            Self::Pg { len, cap, .. } if *len == *cap => {
                let new_cap = (*cap * 2).max(INITIAL_RUN_CAP);
                Some((new_cap - *cap) * size_of::<ForeignRun>())
            }
            _ => None,
        }
    }
    fn push(&mut self, run: ForeignRun, host: Option<CForeignHostOps>) -> bool {
        let mut grew = false;
        match self {
            Self::Pg { ptr, len, cap } => {
                if *len == *cap {
                    let Some(ops) = host else {
                        return false;
                    };
                    let new_cap = (*cap * 2).max(INITIAL_RUN_CAP);
                    let need = new_cap * size_of::<ForeignRun>();
                    let new_ptr = unsafe {
                        let cx = (ops.shared_cx)();
                        if cx.is_null() {
                            return false;
                        }
                        let p = host_alloc(cx, need, align_of::<ForeignRun>(), false)
                            .cast::<ForeignRun>();
                        if p.is_null() {
                            return false;
                        }
                        if !ptr.is_null() {
                            if *len > 0 {
                                sift_pg_base::guard::copy_opt(*ptr, p, *len);
                            }
                            host_free(*ptr);
                        }
                        p
                    };
                    *ptr = new_ptr;
                    *cap = new_cap;
                    grew = true;
                }
                unsafe { ptr::write((*ptr).add(*len), run) };
                *len += 1;
            }
            Self::Rust(v) => v.push(run),
        }
        grew
    }
    fn retain(&mut self, f: impl FnMut(&ForeignRun) -> bool) {
        match self {
            Self::Pg { ptr, len, .. } => {
                let slice = unsafe { opt_slice_mut(*ptr, *len) };
                *len = retain_runs_in_place(slice, f);
            }
            Self::Rust(v) => v.retain(f),
        }
    }
    fn clear_for_reset(&mut self, host: Option<CForeignHostOps>) {
        match self {
            Self::Pg { ptr, len, cap } => {
                *len = 0;
                if !ptr.is_null()
                    && *cap > INITIAL_RUN_CAP
                    && let Some(ops) = host
                {
                    let old_ptr = *ptr;
                    *ptr = ptr::null_mut();
                    *cap = 0;
                    unsafe {
                        host_free(old_ptr);
                        (ops.resync_cx)();
                    }
                }
            }
            Self::Rust(v) => {
                v.clear();
                v.shrink_to_fit();
            }
        }
    }
    fn release_pg(&mut self, host: Option<CForeignHostOps>) {
        if let Self::Pg { ptr, len, cap } = self {
            let old_ptr = *ptr;
            *ptr = ptr::null_mut();
            *len = 0;
            *cap = 0;
            if !old_ptr.is_null()
                && let Some(ops) = host
            {
                unsafe {
                    host_free(old_ptr);
                    (ops.resync_cx)();
                }
            }
        }
    }
}
struct ForeignLog {
    watch: CSiftColDeltaWatch,
    appends: u64,
    xmin: u32,
    counted: bool,
    seq: u64,
    following: bool,
    runs: ForeignRuns,
    maxspan: u32,
    tick: u64,
}
impl ForeignLog {
    fn new(host: Option<CForeignHostOps>) -> Self {
        Self {
            watch: crate::col_delta_abi::CSiftColDeltaWatch::default(),
            appends: 0,
            xmin: 0,
            counted: false,
            seq: 0,
            following: false,
            runs: ForeignRuns::new(host),
            maxspan: 0,
            tick: 0,
        }
    }
    fn reset(&mut self, host: Option<CForeignHostOps>) {
        self.runs.clear_for_reset(host);
        self.seq = 0;
        self.maxspan = 0;
        self.watch.npages = 0;
    }
    fn keep(&mut self, h: &ForeignEntryHdr, seq: u64, host: Option<CForeignHostOps>) -> bool {
        if let Some(last) = self.runs.as_mut_slice().last_mut()
            && last.continues(h, seq)
        {
            let span = last.extend_with(h);
            self.maxspan = self.maxspan.max(span);
            return false;
        }
        let grew = self.runs.push(ForeignRun::new_single(h, seq), host);
        self.maxspan = self.maxspan.max(1);
        grew
    }
}
#[derive(Default)]
struct ForeignCache {
    logs: HashMap<ForeignKey, ForeignLog>,
    lru: Vec<ForeignKey>,
    active: Option<ForeignKey>,
}
impl ForeignCache {
    fn drop_key(&mut self, key: ForeignKey, host: Option<CForeignHostOps>) {
        if self.active == Some(key) {
            self.active = None;
        }
        if let Some(mut log) = self.logs.remove(&key) {
            log.runs.release_pg(host);
        }
        lru_remove(&mut self.lru, key);
        if self.logs.is_empty() {
            let _ = core::mem::take(&mut self.logs);
            let _ = core::mem::take(&mut self.lru);
            if let Some(ops) = host {
                unsafe { (ops.reset_cx)() };
            }
        }
    }
}
sift_pg_base::pg_backend_local! {
    static FOREIGN_HOST: Cell<Option<CForeignHostOps>> = const { Cell::new(None) };
    static FOREIGN: RefCell<ForeignCache> = RefCell::new(ForeignCache::default());
}
pub unsafe fn sift_rs_foreign_set_host_ops(ops: *const CForeignHostOps) {
    let val = unsafe { ops.as_ref() }.copied();
    FOREIGN_HOST.with(|c| c.set(val));
}
pub unsafe fn sift_col_delta_foreign_forget(loc: *const RelFileLocator) {
    let Some(&target) = (unsafe { loc.as_ref() }) else {
        return;
    };
    let host = FOREIGN_HOST.with(Cell::get);
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        let victims: Vec<ForeignKey> = fc.lru.iter().copied().filter(|k| k.loc == target).collect();
        for k in victims {
            fc.drop_key(k, host);
        }
    });
}
pub fn sift_rs_foreign_oldest(used_in_xact: unsafe extern "C" fn(u64) -> bool) -> u64 {
    FOREIGN.with(|cell| {
        let Ok(fc) = cell.try_borrow() else {
            return u64::MAX;
        };
        for &k in &fc.lru {
            if let Some(l) = fc.logs.get(&k) {
                if fc.active != Some(k) || !unsafe { used_in_xact(l.tick) } {
                    return l.tick;
                }
            }
        }
        u64::MAX
    })
}
pub fn sift_rs_foreign_evict_one(used_in_xact: unsafe extern "C" fn(u64) -> bool) -> bool {
    let host = FOREIGN_HOST.with(Cell::get);
    FOREIGN.with(|cell| {
        let Ok(mut fc) = cell.try_borrow_mut() else {
            return false;
        };
        let victim = fc.lru.iter().copied().find(|&k| {
            fc.logs
                .get(&k)
                .is_some_and(|l| fc.active != Some(k) || !unsafe { used_in_xact(l.tick) })
        });
        if let Some(k) = victim {
            fc.drop_key(k, host);
            true
        } else {
            false
        }
    })
}
pub struct SiftRsForeignPrepareArgs<'a0, 'a1> {
    pub loc: *const RelFileLocator,
    pub part_id: u64,
    pub part_gen: u64,
    pub granule: u32,
    pub tx_xmin: u32,
    pub primary: bool,
    pub appends: u64,
    pub tick: u64,
    pub xid_precedes: unsafe fn(u32, u32) -> bool,
    pub watch_out: *mut CSiftColDeltaWatch,
    pub need_follow_out: &'a0 mut bool,
    pub sorted_out: &'a1 mut c_int,
}
impl core::fmt::Debug for SiftRsForeignPrepareArgs<'_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsForeignPrepareArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_foreign_prepare(
    SiftRsForeignPrepareArgs {
        loc,
        part_id,
        part_gen,
        granule,
        tx_xmin,
        primary,
        appends,
        tick,
        xid_precedes,
        watch_out,
        need_follow_out,
        sorted_out,
    }: SiftRsForeignPrepareArgs<'_, '_>,
) {
    unsafe {
        let Some(&l) = loc.as_ref() else {
            return;
        };
        let host = FOREIGN_HOST.with(Cell::get);
        let key = ForeignKey {
            part_id,
            part_gen,
            loc: l,
            granule,
        };
        FOREIGN.with(|cell| {
            let mut fc = cell.borrow_mut();
            fc.logs.entry(key).or_insert_with(|| ForeignLog::new(host));
            lru_touch(&mut fc.lru, key);
            fc.active = Some(key);
            if let Some(log) = fc.logs.get_mut(&key) {
                if log.following {
                    log.reset(host);
                }
                if log.xmin != tx_xmin {
                    if xid_precedes(tx_xmin, log.xmin) {
                        log.reset(host);
                    } else {
                        log.runs.retain(|r| !xid_precedes(r.xmin, tx_xmin));
                    }
                    log.xmin = tx_xmin;
                }
                log.tick = tick;
                let need_meta = !primary || !log.counted || log.appends != appends;
                sift_pg_base::guard::write_opt(watch_out, log.watch);
                *need_follow_out = need_meta;

                *sorted_out = log.runs.len() as i32;
            }
        });
    }
}
pub fn sift_rs_foreign_begin_follow() {
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        if let Some(k) = fc.active
            && let Some(log) = fc.logs.get_mut(&k)
        {
            log.following = true;
        }
    });
}
pub unsafe fn sift_rs_foreign_reset_active(watch_out: *mut CSiftColDeltaWatch) {
    let host = FOREIGN_HOST.with(Cell::get);
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        if let Some(k) = fc.active
            && let Some(log) = fc.logs.get_mut(&k)
        {
            log.reset(host);
            unsafe { sift_pg_base::guard::write_opt(watch_out, log.watch) };
        }
    });
}
pub fn sift_rs_foreign_advance_seq(delta: u64) {
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        if let Some(k) = fc.active
            && let Some(log) = fc.logs.get_mut(&k)
        {
            log.seq = log.seq.wrapping_add(delta);
        }
    });
}
pub unsafe fn sift_rs_foreign_keep(h: *const CSiftColDeltaEntryHdr) {
    unsafe {
        let Some(hdr_ref) = h.as_ref() else {
            return;
        };
        let hdr = ForeignEntryHdr::from(hdr_ref);
        let host = FOREIGN_HOST.with(Cell::get);
        let room_need = FOREIGN.with(|cell| {
            let fc = cell.borrow();
            let k = fc.active?;
            let log = fc.logs.get(&k)?;
            if let Some(last) = log.runs.as_slice().last()
                && last.continues(&hdr, log.seq)
            {
                return None;
            }
            log.runs.needs_grow_bytes()
        });
        if let (Some(need), Some(ops)) = (room_need, host) {
            let _ = (ops.cache_room)(need);
        }
        let grew = FOREIGN.with(|cell| {
            let mut fc = cell.borrow_mut();
            if let Some(k) = fc.active
                && let Some(log) = fc.logs.get_mut(&k)
            {
                let seq = log.seq;
                log.seq = log.seq.wrapping_add(1);
                return log.keep(&hdr, seq, host);
            }
            false
        });
        if grew && let Some(ops) = host {
            (ops.resync_cx)();
        }
    }
}
pub unsafe fn sift_rs_foreign_finish(
    followed: bool,
    sorted: c_int,
    watch: *const CSiftColDeltaWatch,
    appends: u64,
    primary: bool,
    tick: u64,
) {
    FOREIGN.with(|cell| {
        let mut fc = cell.borrow_mut();
        if let Some(k) = fc.active
            && let Some(log) = fc.logs.get_mut(&k)
        {
            if followed {
                if let Some(&w) = unsafe { watch.as_ref() } {
                    log.watch = w;
                }
                merge_runs_tail(log.runs.as_mut_slice(), sorted.max(0) as usize);
                log.following = false;
                log.tick = tick;
            }
            log.appends = appends;
            log.counted = primary;
        }
    });
}
pub unsafe fn sift_rs_foreign_scan_writers(
    tid: u64,
    emit: unsafe extern "C" fn(
        ctx: *mut core::ffi::c_void,
        hdr: *const CSiftColDeltaEntryHdr,
    ) -> bool,
    emit_ctx: *mut core::ffi::c_void,
) {
    let hdrs = FOREIGN.with(|cell| {
        let fc = cell.borrow();
        let Some(k) = fc.active else {
            return sift_table_f2::col_delta::ScanHdrs::new();
        };
        let Some(log) = fc.logs.get(&k) else {
            return sift_table_f2::col_delta::ScanHdrs::new();
        };
        scan_matching_runs(log.runs.as_slice(), log.maxspan, tid)
    });
    for &h in hdrs.as_slice() {
        let ch = crate::cd::compact::CSiftColDeltaEntryHdr::from(h);
        if unsafe { emit(emit_ctx, &ch) } {
            break;
        }
    }
}
pub unsafe fn sift_rs_foreign_visit_page_recs(
    page: *const core::ffi::c_char,
    from_used: u32,
    part_gen: u64,
    granule: u32,
    tx_xmin: u32,
    xid_precedes: unsafe fn(u32, u32) -> bool,
) {
    unsafe {
        use crate::host::{
            sift_col_delta_rec_rows, sift_col_delta_recs_init_hdrs, sift_col_delta_recs_next,
        };
        use crate::types::CSiftColDeltaRecs;
        use sift_abi::SIFT_RS_BLCKSZ;
        use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
        use sift_host::SIFT_PAGE_DATA_OFFSET;
        let buf = opt_slice(page.cast::<u8>(), SIFT_RS_BLCKSZ);
        if buf.is_empty() {
            return;
        }
        let data_off = SIFT_PAGE_DATA_OFFSET as usize;
        let start_off = if from_used > 0 {
            data_off + from_used as usize
        } else {
            data_off + 64
        };
        let end_off =
            (data_off + sift_table_f2::col_delta::watch_page_used(buf) as usize).min(buf.len());
        let mut off = start_off;
        while let Some((rec_bytes, rec_pg, rec_gran, rec_xmin)) =
            sift_table_f2::col_delta::foreign::decode_foreign_rec_prefix(&buf[off..end_off])
        {
            if rec_pg != part_gen || rec_gran != granule || xid_precedes(rec_xmin, tx_xmin) {
                let rows = sift_col_delta_rec_rows(buf.as_ptr().add(off));
                sift_rs_foreign_advance_seq(u64::from(rows));
            } else {
                let mut recs: CSiftColDeltaRecs = FromZeros::new_zeroed();
                let (mut rec_ptr, mut row) = (ptr::null(), SiftColDeltaEntryHdr::default());
                sift_col_delta_recs_init_hdrs(
                    &mut recs,
                    buf.as_ptr().add(off),
                    buf.as_ptr().add(off + rec_bytes),
                );
                while sift_col_delta_recs_next(&mut recs, &mut rec_ptr, &mut row) {
                    let ch = CSiftColDeltaEntryHdr {
                        part_gen: row.part_gen,
                        granule_id: row.granule_id,
                        tid_blk: row.tid_blk,
                        tid_off: row.tid_off,
                        row_ordinal: row.row_ordinal,
                        rec_bytes: row.rec_bytes,
                        ncols: row.ncols,
                        flags: row.flags,
                        xmin: row.xmin,
                        cid: row.cid,
                    };
                    sift_rs_foreign_keep(&ch);
                }
            }
            off += rec_bytes;
        }
    }
}
