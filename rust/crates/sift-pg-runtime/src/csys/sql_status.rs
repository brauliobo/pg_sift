use crate::abi::consts::SIFT_FORMAT_MINOR;
use crate::abi::consts::{SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED};
pub(crate) use crate::crt::host::sql::{
    sift_sql_host_derived_base_oid, sift_sql_host_derived_status, sift_sql_host_free_c_buf,
    sift_sql_host_inspect_status, sift_sql_host_l0_backlog_due_rel, sift_sql_host_may_inspect,
    sift_sql_host_percent_datum, sift_sql_host_ratio_datum, sift_sql_host_rel_nblocks,
    sift_sql_host_relation_close_share, sift_sql_host_scratch_create, sift_sql_host_scratch_reset,
    sift_sql_host_status_active_indexes, sift_sql_host_status_collect_candidates,
    sift_sql_host_status_emit_row, sift_sql_host_status_guarded, sift_sql_host_status_peek_and_ops,
    sift_sql_host_table_options_unapplied_rel, sift_sql_host_text_datum,
    sift_sql_host_try_open_listed,
};
use crate::csys::sql_api::{
    CApiRel, CApiSpace, SIFT_API_BM25, SIFT_API_COL, SIFT_API_TABLE, SIFT_FMT_BAD, SIFT_FMT_EMPTY,
    SIFT_FMT_OTHER, api_am_is_derived, sift_api_am_name, sift_rs_api_space,
};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::pg::BLCKSZ;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::PgMemCtx;
const ST_RELATION: usize = 0;
const ST_TABLE_NAME: usize = 1;
const ST_AM: usize = 2;
const ST_FORMAT_MAJOR: usize = 3;
const ST_FORMAT_MINOR: usize = 4;
const ST_FORMAT_NOTE: usize = 5;
const ST_STATE: usize = 6;
const ST_QUARANTINED: usize = 7;
const ST_QUARANTINE_REASON: usize = 8;
const ST_LIVE_ROWS: usize = 9;
const ST_DEAD_ROWS: usize = 10;
const ST_DIRTY_ROWS: usize = 11;
const ST_DEAD_PCT: usize = 12;
const ST_SIZE_BYTES: usize = 13;
const ST_HEAP_BYTES: usize = 14;
const ST_B_PER_ROW: usize = 15;
const ST_COMPRESSION_RATIO: usize = 16;
const ST_FREE_BYTES: usize = 22;
const ST_REUSABLE_BYTES: usize = 23;
const ST_VBLOCKS_LEFT: usize = 34;
const ST_MAINT_RUNNING: usize = 35;
use sift_abi::engine::MAINT_FAILURES_COLUMN as ST_MAINT_FAILURES;
const ST_LAST_SHRINK_AT: usize = 39;
const ST_SHRINK_BLOCKED_BY: usize = 40;
pub use crate::abi::consts_shared::ST_NCOLS;
/// Exact C-ABI mirror of `StatusRow` in `src/core/scan_types.h`.
#[repr(C)]
#[derive(Debug)]
pub struct CStatusResult {
    pub v: [usize; ST_NCOLS],
    pub nulls: [bool; ST_NCOLS],
    pub derived_lag: *const c_char,
    pub check_derived_lag: bool,
}
impl CStatusResult {
    fn reset(&mut self) {
        self.v = [0usize; ST_NCOLS];
        self.nulls = [true; ST_NCOLS];
        self.derived_lag = ptr::null();
    }
    #[inline]
    fn put(&mut self, col: usize, d: usize) {
        self.v[col] = d;
        self.nulls[col] = false;
    }
}
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CStatusCandidate {
    pub relid: u32,
    pub heap: u32,
    pub am: u32,
    pub valid: bool,
    pub building: bool,
}
fn put_text_checked(
    row: &mut CStatusResult,
    col: usize,
    s: *const c_char,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut d = 0usize;
    unsafe { sift_sql_host_text_datum(s, &mut d, err) }.into_result()?;
    row.put(col, d);
    Ok(())
}
fn row_begin(
    row: &mut CStatusResult,
    c: &CStatusCandidate,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    row.reset();
    row.put(ST_RELATION, c.relid as usize);
    row.put(ST_TABLE_NAME, c.heap as usize);
    put_text_checked(row, ST_AM, sift_api_am_name(c.am), err)
}
fn fill_heap_bytes(
    row: &mut CStatusResult,
    c: &CStatusCandidate,
    size: i64,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        if c.heap == c.relid {
            return Ok(());
        }
        let (mut heap, mut busy) = (ptr::null_mut(), false);
        sift_sql_host_try_open_listed(c.heap, &mut heap, &mut busy, err).into_result()?;
        if heap.is_null() {
            return Ok(());
        }
        let mut nblks = 0i64;
        let st = sift_sql_host_rel_nblocks(heap, &mut nblks, err);
        sift_sql_host_relation_close_share(heap);
        st.into_result()?;
        let heap_bytes = nblks * (BLCKSZ as i64);
        row.put(ST_HEAP_BYTES, heap_bytes as usize);
        if size > 0 {
            let mut d = 0usize;
            sift_sql_host_ratio_datum(heap_bytes.max(0) as u64, size as u64, &mut d, err)
                .into_result()?;
            row.put(ST_COMPRESSION_RATIO, d);
        }
        Ok(())
    }
}
fn fill_common(
    row: &mut CStatusResult,
    c: &CStatusCandidate,
    r: &CApiRel,
    sp: &CApiSpace,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let (size, live) = (sp.relation_blocks * (BLCKSZ as i64), sp.rows - sp.dead_rows);
        row.put(ST_LIVE_ROWS, live as usize);
        row.put(ST_DEAD_ROWS, sp.dead_rows as usize);
        if sp.has_buffered {
            row.put(ST_DIRTY_ROWS, sp.buffered_rows as usize);
        }
        if sp.rows > 0 {
            let mut d = 0usize;
            sift_sql_host_percent_datum(sp.dead_rows.max(0) as u64, sp.rows as u64, &mut d, err)
                .into_result()?;
            row.put(ST_DEAD_PCT, d);
        }
        row.put(ST_SIZE_BYTES, size as usize);
        fill_heap_bytes(row, c, size, err)?;
        if live > 0 {
            let mut d = 0usize;
            sift_sql_host_ratio_datum(size.max(0) as u64, live as u64, &mut d, err)
                .into_result()?;
            row.put(ST_B_PER_ROW, d);
        }
        row.put(ST_FREE_BYTES, (sp.free_blocks * (BLCKSZ as i64)) as usize);
        row.put(
            ST_REUSABLE_BYTES,
            (sp.reusable_blocks * (BLCKSZ as i64)) as usize,
        );
        if r.am == SIFT_API_TABLE {
            row.put(ST_VBLOCKS_LEFT, sp.vblocks_left as usize);
        }
        if sp.busy_known {
            row.put(ST_MAINT_RUNNING, sp.busy as usize);
        }
        if sp.last_shrink != 0 {
            row.put(ST_LAST_SHRINK_AT, sp.last_shrink as usize);
        }
        if !sp.shrink_blocked_by.is_null() {
            put_text_checked(row, ST_SHRINK_BLOCKED_BY, sp.shrink_blocked_by, err)?;
        }
        Ok(())
    }
}
fn put_format(
    row: &mut CStatusResult,
    r: &CApiRel,
    size: i64,
    inspect_note: *const c_char,
    is_scope_journal: bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    if !r.inspect.is_null() || r.peek.status == SIFT_FMT_OTHER {
        row.put(ST_FORMAT_MAJOR, (r.peek.major as i16) as u16 as usize);
        row.put(ST_FORMAT_MINOR, (r.peek.minor as i16) as u16 as usize);
    }
    if !row.nulls[ST_FORMAT_NOTE] {
        return Ok(());
    }
    let formatted: String;
    let note_ptr: *const c_char = if r.peek.status == SIFT_FMT_OTHER {
        formatted = format!(
            "Format {}.{}, written by a newer release\0",
            r.peek.major, r.peek.minor
        );
        formatted.as_ptr() as *const c_char
    } else if r.peek.status == SIFT_FMT_BAD {
        c"block 0 is not a metapage of pg_sift".as_ptr()
    } else if size == 0 || r.inspect.is_null() {
        c"empty".as_ptr()
    } else if !inspect_note.is_null() {
        if r.am == SIFT_API_COL && r.peek.major == SIFT_FORMAT_MAJOR && is_scope_journal {
            formatted = format!(
                "Format {}.{} (stays in Format 1)\0",
                r.peek.major, r.peek.minor
            );
            formatted.as_ptr() as *const c_char
        } else {
            inspect_note
        }
    } else if r.am == SIFT_API_BM25
        && r.peek.major == SIFT_FORMAT_MAJOR
        && r.peek.minor >= SIFT_FORMAT_MINOR
    {
        formatted = format!("Format {}.{} (current)\0", r.peek.major, r.peek.minor);
        formatted.as_ptr() as *const c_char
    } else {
        formatted = format!("Format {}.{}\0", r.peek.major, r.peek.minor);
        formatted.as_ptr() as *const c_char
    };
    put_text_checked(row, ST_FORMAT_NOTE, note_ptr, err)
}
#[inline]
fn state_of(busy: bool, failures: i64) -> *const c_char {
    if failures > 0 {
        c"failing".as_ptr()
    } else if busy {
        c"maintaining".as_ptr()
    } else {
        c"ready".as_ptr()
    }
}
pub(crate) unsafe fn sift_rs_status_one(
    cand: &CStatusCandidate,
    row: *mut CStatusResult,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let (c, row) = (cand, &mut *row);
        let mut may = false;
        sift_sql_host_may_inspect(c.heap, &mut may, err).into_result()?;
        if !may {
            return Ok(false);
        }
        row_begin(row, c, err)?;
        if !c.valid {
            let state = if c.building {
                c"building".as_ptr()
            } else {
                c"invalid".as_ptr()
            };
            put_text_checked(row, ST_STATE, state, err)?;
            return Ok(true);
        }
        let derived = api_am_is_derived(c.am);
        let (mut heap, mut base, mut busy) = (ptr::null_mut(), ptr::null_mut(), false);
        if derived {
            sift_sql_host_try_open_listed(c.heap, &mut heap, &mut busy, err).into_result()?;
            if heap.is_null() {
                if busy {
                    put_text_checked(row, ST_STATE, c"locked".as_ptr(), err)?;
                    return Ok(true);
                }
                return Ok(false);
            }
            let mut base_oid = 0u32;
            if let Err(st) =
                sift_sql_host_derived_base_oid(heap, c.relid, &mut base_oid, err).into_result()
            {
                sift_sql_host_relation_close_share(heap);
                return Err(st);
            }
            if base_oid == c.heap {
                base = heap;
            } else if base_oid != 0 {
                if let Err(st) =
                    sift_sql_host_try_open_listed(base_oid, &mut base, &mut busy, err).into_result()
                {
                    sift_sql_host_relation_close_share(heap);
                    return Err(st);
                }
                if base.is_null() && busy {
                    sift_sql_host_relation_close_share(heap);
                    put_text_checked(row, ST_STATE, c"locked".as_ptr(), err)?;
                    return Ok(true);
                }
            }
        }
        let mut r = CApiRel {
            am: c.am,
            ..CApiRel::default()
        };
        let mut rel_busy = false;
        if let Err(st) =
            sift_sql_host_try_open_listed(c.relid, &mut r.rel, &mut rel_busy, err).into_result()
        {
            close_derived_rels(base, heap);
            return Err(st);
        }
        if r.rel.is_null() {
            close_derived_rels(base, heap);
            if rel_busy {
                put_text_checked(row, ST_STATE, c"locked".as_ptr(), err)?;
                return Ok(true);
            }
            return Ok(false);
        }
        let res: Result<(), SiftStatus> = (|| {
            let (mut compat, mut index_quar, mut quar_reason) = (false, false, ptr::null());
            let (mut inspect_note, mut is_scope_journal) = (ptr::null(), false);
            sift_sql_host_status_peek_and_ops(
                &mut r,
                &mut compat,
                &mut index_quar,
                &mut quar_reason,
                &mut inspect_note,
                &mut is_scope_journal,
                err,
            )
            .into_result()?;
            let mut nblks = 0i64;
            sift_sql_host_rel_nblocks(r.rel, &mut nblks, err).into_result()?;
            let size = nblks * (BLCKSZ as i64);
            let quarantined = (r.peek.status != SIFT_FMT_BAD
                && (r.peek.flags & SIFT_META_QUARANTINED) != 0)
                || index_quar;
            row.put(ST_QUARANTINED, quarantined as usize);
            if quarantined && !quar_reason.is_null() {
                put_text_checked(row, ST_QUARANTINE_REASON, quar_reason, err)?;
            }
            if r.peek.status == SIFT_FMT_OTHER
                || r.peek.status == SIFT_FMT_BAD
                || quarantined
                || !compat
            {
                let state = if quarantined {
                    c"quarantined".as_ptr()
                } else {
                    c"invalid".as_ptr()
                };
                put_text_checked(row, ST_STATE, state, err)?;
                row.put(ST_SIZE_BYTES, size as usize);
            } else if derived {
                row.put(ST_SIZE_BYTES, size as usize);
                fill_heap_bytes(row, c, size, err)?;
                if r.peek.status == SIFT_FMT_EMPTY {
                    put_text_checked(row, ST_STATE, c"building".as_ptr(), err)?;
                } else {
                    sift_sql_host_derived_status(row, heap, base.cast(), r.rel, err)
                        .into_result()?;
                }
            } else {
                let sp = sift_rs_api_space(&r, err)?;
                fill_common(row, c, &r, &sp, err)?;
                if !r.inspect.is_null() {
                    sift_sql_host_inspect_status(row, &r, &sp, err).into_result()?;
                }
                let failures = if row.nulls[ST_MAINT_FAILURES] {
                    0i64
                } else {
                    (row.v[ST_MAINT_FAILURES] as i32) as i64
                };
                put_text_checked(row, ST_STATE, state_of(sp.busy, failures), err)?;
            }
            put_format(row, &r, size, inspect_note, is_scope_journal, err)
        })();
        sift_sql_host_relation_close_share(r.rel);
        close_derived_rels(base, heap);
        res.map(|()| true)
    }
}
#[inline]
fn close_derived_rels(base: *mut HostRel, heap: *mut HostRel) {
    unsafe {
        if !base.is_null() && base != heap {
            sift_sql_host_relation_close_share(base);
        }
        if !heap.is_null() {
            sift_sql_host_relation_close_share(heap);
        }
    }
}
pub(crate) unsafe fn sift_rs_status_row_unreadable(
    row: *mut CStatusResult,
    cand: &CStatusCandidate,
    msg: *const c_char,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let (row, c) = (&mut *row, cand);
        row_begin(row, c, err)?;
        put_text_checked(row, ST_STATE, c"invalid".as_ptr(), err)?;
        let text = if msg.is_null() {
            "unreadable: \0".to_owned()
        } else {
            let s = CStr::from_ptr(msg).to_string_lossy();
            format!("unreadable: {s}\0")
        };
        put_text_checked(row, ST_FORMAT_NOTE, text.as_ptr() as *const c_char, err)
    }
}
pub(crate) unsafe fn sift_rs_status_run(
    has_relid: bool,
    relid: u32,
    with_health: bool,
    rsi: *mut sift_abi::handles::ReturnSetInfo,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let (mut cands_ptr, mut ncands) = (ptr::null_mut(), 0usize);
        sift_sql_host_status_collect_candidates(has_relid, relid, &mut cands_ptr, &mut ncands, err)
            .into_result()?;
        let mut cands: Vec<CStatusCandidate> = if ncands > 0 && !cands_ptr.is_null() {
            let s = core::slice::from_raw_parts(cands_ptr, ncands).to_vec();
            sift_sql_host_free_c_buf((cands_ptr as *mut u8).cast());
            s
        } else {
            Vec::new()
        };
        let mut scratch_raw = ptr::null_mut();
        sift_sql_host_scratch_create(c"sift status".as_ptr(), &mut scratch_raw, err)
            .into_result()?;
        let _scratch = PgMemCtx::from_raw(scratch_raw);
        let mut active_builds: Option<Vec<u32>> = None;
        for c in &mut cands {
            crate::crt::host::sift_r3_host_check_interrupts(err).into_result()?;
            if !c.valid {
                if active_builds.is_none() {
                    let (mut oids_ptr, mut noids) = (ptr::null_mut(), 0usize);
                    sift_sql_host_status_active_indexes(&mut oids_ptr, &mut noids, err)
                        .into_result()?;
                    let vec = if noids > 0 && !oids_ptr.is_null() {
                        let v = core::slice::from_raw_parts(oids_ptr, noids).to_vec();
                        sift_sql_host_free_c_buf((oids_ptr as *mut u8).cast());
                        v
                    } else {
                        Vec::new()
                    };
                    active_builds = Some(vec);
                }
                if let Some(ref builds) = active_builds {
                    c.building = builds.contains(&c.relid);
                }
            }
            let mut row = CStatusResult {
                v: [0usize; ST_NCOLS],
                nulls: [true; ST_NCOLS],
                derived_lag: ptr::null(),
                check_derived_lag: with_health,
            };
            let mut emit = false;
            sift_sql_host_status_guarded(c, &mut row, scratch_raw, &mut emit, err).into_result()?;
            if emit {
                sift_sql_host_status_emit_row(rsi.cast(), &row, with_health, err).into_result()?;
            }
            sift_sql_host_scratch_reset(scratch_raw);
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_derived_lag(
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<Option<usize>, SiftStatus> {
    unsafe {
        let (mut cands_ptr, mut ncands) = (ptr::null_mut(), 0usize);
        sift_sql_host_status_collect_candidates(true, relid, &mut cands_ptr, &mut ncands, err)
            .into_result()?;
        if ncands == 0 || cands_ptr.is_null() {
            return Ok(None);
        }
        let cand = *cands_ptr;
        sift_sql_host_free_c_buf((cands_ptr as *mut u8).cast());
        if !api_am_is_derived(cand.am) {
            return Ok(None);
        }
        let mut scratch_raw = ptr::null_mut();
        sift_sql_host_scratch_create(c"sift derived health".as_ptr(), &mut scratch_raw, err)
            .into_result()?;
        let _scratch = PgMemCtx::from_raw(scratch_raw);
        let mut row = CStatusResult {
            v: [0usize; ST_NCOLS],
            nulls: [true; ST_NCOLS],
            derived_lag: ptr::null(),
            check_derived_lag: true,
        };
        let mut emit = false;
        sift_sql_host_status_guarded(&cand, &mut row, scratch_raw, &mut emit, err).into_result()?;
        if emit && !row.derived_lag.is_null() {
            let mut d = 0usize;
            sift_sql_host_text_datum(row.derived_lag, &mut d, err).into_result()?;
            return Ok(Some(d));
        }
        Ok(None)
    }
}
fn inspect_rel_flag(relid: u32, which: c_int, err: &mut SiftErrBuf) -> Result<bool, SiftStatus> {
    unsafe {
        let mut may = false;
        sift_sql_host_may_inspect(relid, &mut may, err).into_result()?;
        if !may {
            return Ok(false);
        }
        let (mut rel, mut busy) = (ptr::null_mut(), false);
        sift_sql_host_try_open_listed(relid, &mut rel, &mut busy, err).into_result()?;
        if rel.is_null() {
            return Ok(false);
        }
        let mut res = false;
        let st = if which == 0 {
            sift_sql_host_table_options_unapplied_rel(rel, &mut res, err)
        } else {
            sift_sql_host_l0_backlog_due_rel(rel, &mut res, err)
        };
        sift_sql_host_relation_close_share(rel);
        st.into_result()?;
        Ok(res)
    }
}
pub(crate) unsafe fn sift_rs_table_options_unapplied(
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    inspect_rel_flag(relid, 0, err)
}
pub(crate) unsafe fn sift_rs_l0_backlog_due(
    relid: u32,
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    inspect_rel_flag(relid, 1, err)
}
