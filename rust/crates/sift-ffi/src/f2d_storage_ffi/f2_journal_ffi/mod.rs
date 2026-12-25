//! Format 2 key journal orchestration, held-record flush, creation, and trimming
//! (replaces `src/host_pg/f2_journal_pg{,_create,_trim}.c` and `flip3_f2_storage/key_journal_ffi.rs`).

pub mod host_ops;
pub mod identity;
pub mod lookup;
pub mod ops;
pub mod prims;

use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::journal::SiftKeyJrnlHeader;
use sift_f2_wire::key_journal::held::{Held, resolve_changes};
use sift_f2_wire::key_journal::read::{self, Cache as JrnlShmCache};
use sift_f2_wire::key_journal::write::{Append, Trimmer, Writer};
use sift_f2_wire::key_journal::{Pages, Xids};
use sift_f2_wire::page::SIFT_PAGE_PAYLOAD;
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::journal_pack_ffi::sift_rs_journal_read_header;
use crate::f2d_storage_ffi::err_from_buf;

use self::identity::resolve_identity;
use self::prims::{
    CJrnlColRelCache, CJrnlRelMeta, CJrnlXactInfo, SIFT_JID_OK, SIFT_KJ_HDR_EMPTY, SIFT_KJ_SLOTS,
    age_horizon_from, kj_hdr_key_att, sift_f2s3_jrnl_catmemo_try, sift_f2s3_jrnl_col_rel_get_try,
    sift_f2s3_jrnl_col_rel_set_try, sift_f2s3_jrnl_hear_check_try,
    sift_f2s3_jrnl_index_open_close_try, sift_f2s3_jrnl_lock_page_try,
    sift_f2s3_jrnl_raise_trim_try, sift_f2s3_jrnl_rel_meta_try, sift_f2s3_jrnl_store_page_try,
    sift_f2s3_jrnl_test_add, sift_f2s3_jrnl_unlock_buf, sift_f2s3_jrnl_visit,
    sift_f2s3_jrnl_xact_hook_try, sift_f2s3_jrnl_xid_info_try, sift_f2s3_jrnl_xid_status_try,
    xid_is_normal, xid_precedes,
};

const KJ_HOLD_MAX: usize = 65_536;
const TRACK_MEMO_N: usize = 8;

const XACT_EVENT_COMMIT: c_int = 0;
const XACT_EVENT_ABORT: c_int = 2;
const XACT_EVENT_PREPARE: c_int = 4;
const XACT_EVENT_PRE_COMMIT: c_int = 5;
const XACT_EVENT_PRE_PREPARE: c_int = 7;

const SUBXACT_EVENT_COMMIT_SUB: c_int = 1;
const SUBXACT_EVENT_ABORT_SUB: c_int = 2;

#[derive(Copy, Clone, Default)]
struct TrackMemoEntry {
    heap: u32,
    index: u32,
    key_att: i16,
    gen_val: u64,
    trackable: bool,
    ok: [bool; 2],
    witness: [u32; 2],
}

struct HeldState {
    recs: Vec<Held>,
    flushing: bool,
    flushed: usize,
}

impl HeldState {
    const fn new() -> Self {
        Self {
            recs: Vec::new(),
            flushing: false,
            flushed: 0,
        }
    }
}

thread_local! {
    static HELD: RefCell<HeldState> = const { RefCell::new(HeldState::new()) };
    static TRACK_MEMO: RefCell<([TrackMemoEntry; TRACK_MEMO_N], usize)> =
        const { RefCell::new(([TrackMemoEntry {
            heap: 0, index: 0, key_att: 0, gen_val: 0, trackable: false, ok: [false; 2], witness: [0; 2]
        }; TRACK_MEMO_N], 0)) };
}

pub(super) struct PgJournal<'a> {
    index: *mut c_void,
    hdr: &'a SiftKeyJrnlHeader,
    buf: c_int,
    page: *const u8,
}

impl<'a> PgJournal<'a> {
    pub(super) fn new(index: *mut c_void, hdr: &'a SiftKeyJrnlHeader) -> Self {
        Self {
            index,
            hdr,
            buf: 0,
            page: ptr::null(),
        }
    }
}

impl Drop for PgJournal<'_> {
    fn drop(&mut self) {
        if self.buf != 0 {
            let b = self.buf;
            self.buf = 0;
            self.page = ptr::null();
            // SAFETY: releases buffer locked by `Pages::lock`.
            unsafe { sift_f2s3_jrnl_unlock_buf(b) };
        }
    }
}

impl Pages for PgJournal<'_> {
    type Error = SiftError;

    fn lock(&mut self, slot: usize, exclusive: bool) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        let blk = self.hdr.slot_blk[slot];
        // SAFETY: `sift_f2s3_jrnl_lock_page_try` uses `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2s3_jrnl_lock_page_try(
                self.index,
                blk,
                exclusive,
                &mut self.buf,
                &mut self.page,
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }

    fn page(&self) -> &[u8] {
        // SAFETY: `self.page` is valid for `SIFT_PAGE_PAYLOAD` bytes while `self.buf` is locked.
        unsafe { slice::from_raw_parts(self.page, SIFT_PAGE_PAYLOAD) }
    }

    fn release(&mut self) {
        if self.buf != 0 {
            let b = self.buf;
            self.buf = 0;
            self.page = ptr::null();
            // SAFETY: releases buffer locked by `Pages::lock`.
            unsafe { sift_f2s3_jrnl_unlock_buf(b) };
        }
    }
}

impl Xids for PgJournal<'_> {
    type Error = SiftError;

    fn aborted(&mut self, xid: u32) -> Result<bool, SiftError> {
        let mut out = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_f2s3_jrnl_xid_status_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2s3_jrnl_xid_status_try(xid, &mut out, ptr::null_mut(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(out)
    }
}

impl PgJournal<'_> {
    fn store_buf(&self, buf: c_int, payload: &[u8]) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe {
            sift_f2s3_jrnl_store_page_try(self.index, buf, payload.as_ptr(), payload.len(), &mut eb)
        };
        crate::f2d_storage_ffi::check_eb(st, &eb)
    }
}

impl Writer for PgJournal<'_> {
    fn horizon(&mut self) -> Result<u32, SiftError> {
        let mut info = CJrnlXactInfo::default();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_f2s3_jrnl_xid_info_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2s3_jrnl_xid_info_try(false, false, false, &mut info, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(age_horizon_from(info.next_xid))
    }

    fn wrote(&mut self, payload: Option<&[u8]>, compared: u32) -> Result<(), SiftError> {
        // SAFETY: testing phase counters.
        unsafe {
            sift_f2s3_jrnl_visit(1, 1);
            sift_f2s3_jrnl_visit(8, compared);
        }
        let buf = self.buf;
        self.buf = 0;
        self.page = ptr::null();
        if let Some(bytes) = payload {
            self.store_buf(buf, bytes)?;
        } else if buf != 0 {
            // SAFETY: releases buffer without writing.
            unsafe { sift_f2s3_jrnl_unlock_buf(buf) };
        }
        Ok(())
    }
}

impl Trimmer for PgJournal<'_> {
    fn committed(&mut self, xid: u32) -> Result<bool, SiftError> {
        let mut out = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_f2s3_jrnl_xid_status_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2s3_jrnl_xid_status_try(xid, ptr::null_mut(), &mut out, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(out)
    }

    fn store(&mut self, payload: &[u8]) -> Result<(), SiftError> {
        let buf = self.buf;
        self.buf = 0;
        self.page = ptr::null();
        self.store_buf(buf, payload)
    }
}

#[inline]
pub(super) fn is_trimmed(trim: u32, xmin: u32) -> bool {
    xid_is_normal(trim) && xid_precedes(xmin, trim)
}

pub(super) unsafe fn read_header(
    index: *mut c_void,
) -> Result<Option<SiftKeyJrnlHeader>, SiftError> {
    let mut hdr = SiftKeyJrnlHeader {
        magic: 0,
        version: 0,
        nslots: 0,
        crc32c: 0,
        flags: 0,
        trim: 0,
        witness: [0; 2],
        baseline_xid: 0,
        lineage: 0,
        slot_blk: [0; SIFT_KJ_SLOTS],
    };
    let mut present = false;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_journal_read_header` is non-throwing Rust using `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_rs_journal_read_header(index.cast::<HostRel>(), &mut hdr, &mut present, &mut eb)
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    Ok(present.then_some(hdr))
}

pub(super) unsafe fn track_state(
    heap: *mut c_void,
    index: *mut c_void,
    key_att: i16,
) -> Result<(bool, [bool; 2], [u32; 2]), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    let mut gen_val = 0u64;
    let mut dummy = false;
    let st = unsafe { sift_f2s3_jrnl_catmemo_try(0, false, 0, &mut gen_val, &mut dummy, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut hm = CJrnlRelMeta::default();
    let mut im = CJrnlRelMeta::default();
    let st = unsafe { sift_f2s3_jrnl_rel_meta_try(heap, ptr::null_mut(), false, &mut hm, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let st =
        unsafe { sift_f2s3_jrnl_rel_meta_try(ptr::null_mut(), index, false, &mut im, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let cached = TRACK_MEMO.with(|cell| {
        let (arr, _) = *cell.borrow();
        arr.iter()
            .find(|e| {
                e.heap == hm.relid
                    && e.index == im.relid
                    && e.key_att == key_att
                    && e.gen_val == gen_val
            })
            .copied()
    });
    if let Some(c) = cached {
        return Ok((c.trackable, c.ok, c.witness));
    }
    let id = unsafe { resolve_identity(heap, index, key_att, true)? };
    let mut deaf = true;
    let st = unsafe {
        sift_f2s3_jrnl_hear_check_try(
            heap,
            index,
            &mut deaf,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let trackable = id.status == SIFT_JID_OK && !deaf;
    let mut ok = [false; 2];
    let mut witness = [0u32; 2];
    if trackable {
        let st = unsafe {
            sift_f2s3_jrnl_hear_check_try(
                heap,
                index,
                ptr::null_mut(),
                ok.as_mut_ptr(),
                witness.as_mut_ptr(),
                ptr::null_mut(),
                &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    let mut valid = false;
    let st =
        unsafe { sift_f2s3_jrnl_catmemo_try(0, true, gen_val, &mut gen_val, &mut valid, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    if valid {
        let entry = TrackMemoEntry {
            heap: hm.relid,
            index: im.relid,
            key_att,
            gen_val,
            trackable,
            ok,
            witness,
        };
        TRACK_MEMO.with(|cell| {
            let (arr, pos) = &mut *cell.borrow_mut();
            arr[*pos % TRACK_MEMO_N] = entry;
            *pos = pos.wrapping_add(1);
        });
    }
    Ok((trackable, ok, witness))
}

pub(super) unsafe fn triggers_match(
    heap: *mut c_void,
    index: *mut c_void,
    h: &SiftKeyJrnlHeader,
) -> Result<bool, SiftError> {
    let (trackable, ok, witness) = unsafe { track_state(heap, index, kj_hdr_key_att(h.flags))? };
    Ok(trackable && ok[0] && ok[1] && witness[0] == h.witness[0] && witness[1] == h.witness[1])
}

pub(super) unsafe fn journal_trim_xid(
    index: *mut c_void,
    h: &SiftKeyJrnlHeader,
) -> Result<u32, SiftError> {
    if (h.flags & SIFT_KJ_HDR_EMPTY) != 0 {
        return Ok(h.trim);
    }
    let mut j = PgJournal::new(index, h);
    read::max_trim(&mut j, h.lineage, h.trim)
}

pub(super) unsafe fn append_run(
    index: *mut c_void,
    h: &SiftKeyJrnlHeader,
    start_slot: usize,
    run: &[Held],
    flushed: &mut i32,
) -> Result<(), SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    if (h.flags & SIFT_KJ_HDR_EMPTY) != 0 {
        let st = unsafe { sift_f2s3_jrnl_raise_trim_try(index, 0, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
    }
    let mut has = false;
    let mut rc = CJrnlColRelCache::default();
    let st = unsafe { sift_f2s3_jrnl_col_rel_get_try(index, false, &mut has, &mut rc, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let mut full_mask = if rc.hint_lineage != h.lineage {
        let st = unsafe { sift_f2s3_jrnl_col_rel_set_try(index, 2, h.lineage, 0, 0, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        0u16
    } else {
        rc.full_mask
    };
    let mut j = PgJournal::new(index, h);
    let mut app = Append {
        lineage: h.lineage,
        version: h.version,
        full_mask: &mut full_mask,
        flushed,
        probes: 0,
    };
    let res = app.run(&mut j, start_slot, run);
    let probes = app.probes;
    let st = unsafe { sift_f2s3_jrnl_col_rel_set_try(index, 3, 0, 0, full_mask, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    // SAFETY: bumps testing probe counter.
    unsafe { sift_f2s3_jrnl_test_add(0, probes) };
    res
}

pub(super) unsafe fn flush_held_impl() -> Result<(), SiftError> {
    let mut work = HELD.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.recs.is_empty() || st.flushing {
            return None;
        }
        st.flushing = true;
        st.flushed = 0;
        Some(core::mem::take(&mut st.recs))
    });
    let Some(ref mut recs) = work else {
        return Ok(());
    };
    // SAFETY: testing phase counter (`resolve_changes_visits`).
    unsafe { sift_f2s3_jrnl_visit(7, 1) };
    let n = resolve_changes(recs);
    recs.truncate(n);

    let mut flushed = 0i32;
    let mut eb = SiftErrBuf::zeroed();
    let flush_res = (|| -> Result<(), SiftError> {
        let mut i = 0usize;
        while i < recs.len() {
            let idx_oid = recs[i].index;
            let mut j = i;
            while j < recs.len() && recs[j].index == idx_oid {
                j += 1;
            }
            let mut rel = ptr::null_mut();
            let st = unsafe {
                sift_f2s3_jrnl_index_open_close_try(idx_oid, &mut rel, false, false, &mut eb)
            };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
            if rel.is_null() {
                flushed += (j - i) as i32;
            } else {
                let mut meta = CJrnlRelMeta::default();
                let ires = (|| -> Result<(), SiftError> {
                    let st = unsafe {
                        sift_f2s3_jrnl_rel_meta_try(ptr::null_mut(), rel, false, &mut meta, &mut eb)
                    };
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &eb));
                    }
                    if meta.skip_write {
                        flushed += (j - i) as i32;
                        return Ok(());
                    }
                    let Some(h) = (unsafe { read_header(rel)? }) else {
                        flushed += (j - i) as i32;
                        return Ok(());
                    };
                    let mut p = i;
                    while p < j {
                        let slot = recs[p].slot;
                        let mut q = p;
                        while q < j && recs[q].slot == slot {
                            q += 1;
                        }
                        unsafe { append_run(rel, &h, slot as usize, &recs[p..q], &mut flushed)? };
                        p = q;
                    }
                    Ok(())
                })();
                let ok_queue = ires.is_ok();
                let cst = unsafe {
                    sift_f2s3_jrnl_index_open_close_try(idx_oid, &mut rel, true, ok_queue, &mut eb)
                };
                ires?;
                if cst != SiftStatus::Ok {
                    return Err(err_from_buf(cst, &eb));
                }
            }
            i = j;
        }
        Ok(())
    })();

    let done = usize::try_from(flushed).unwrap_or(0).min(recs.len());
    recs.drain(0..done);
    HELD.with(|cell| {
        let mut st = cell.borrow_mut();
        // Prepend any remaining unflushed records ahead of anything newly held.
        if !recs.is_empty() {
            recs.append(&mut st.recs);
            st.recs = core::mem::take(recs);
        }
        st.flushing = false;
        st.flushed = 0;
    });
    flush_res
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn hold_edit_impl(
    index: u32,
    kind: u32,
    op: u8,
    domain: u8,
    edit_flags: u16,
    spec: u64,
    before_key: i64,
    after_key: i64,
    tid: u64,
    attrs: u64,
) -> Result<(), SiftError> {
    // SAFETY: testing phase counter (`hold_visits`).
    unsafe { sift_f2s3_jrnl_visit(6, 1) };
    let mut eb = SiftErrBuf::zeroed();
    let mut xinfo = CJrnlXactInfo::default();
    let st = unsafe { sift_f2s3_jrnl_xid_info_try(true, false, false, &mut xinfo, &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let st = unsafe { sift_f2s3_jrnl_xact_hook_try(&mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    let full = HELD.with(|cell| cell.borrow().recs.len() >= KJ_HOLD_MAX);
    if full {
        unsafe { flush_held_impl()? };
    }
    HELD.with(|cell| {
        cell.borrow_mut().recs.push(Held {
            index,
            slot: xinfo.cur_xid % (SIFT_KJ_SLOTS as u32),
            kind,
            xid: xinfo.cur_xid,
            subid: xinfo.cur_subid,
            key: before_key,
            after_key,
            spec,
            edit_flags,
            operation: op,
            domain,
            tid,
            attrs,
        });
    });
    Ok(())
}

/// # Safety
/// Called by PostgreSQL XactCallback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_jrnl_xact_cb_rs(event: c_int) {
    if event == XACT_EVENT_PRE_COMMIT || event == XACT_EVENT_PRE_PREPARE {
        // SAFETY: flushes held records, raising PG error cleanly if needed.
        unsafe { sift_f2_journal_flush() };
    } else if event == XACT_EVENT_COMMIT || event == XACT_EVENT_PREPARE || event == XACT_EVENT_ABORT
    {
        HELD.with(|cell| {
            let mut st = cell.borrow_mut();
            st.recs.clear();
            st.flushing = false;
            st.flushed = 0;
        });
    }
}

/// # Safety
/// Called by PostgreSQL SubXactCallback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s3_jrnl_subxact_cb_rs(
    event: c_int,
    mysubid: u32,
    parentsubid: u32,
) {
    // SAFETY: testing phase counter (`journal_subxact_visits`).
    unsafe { sift_f2s3_jrnl_visit(5, 1) };
    if event != SUBXACT_EVENT_ABORT_SUB && event != SUBXACT_EVENT_COMMIT_SUB {
        return;
    }
    HELD.with(|cell| {
        let mut st = cell.borrow_mut();
        st.recs.retain_mut(|r| {
            if r.subid == mysubid {
                if event == SUBXACT_EVENT_ABORT_SUB {
                    return false;
                }
                r.subid = parentsubid;
            }
            true
        });
    });
}

pub use ops::*;
