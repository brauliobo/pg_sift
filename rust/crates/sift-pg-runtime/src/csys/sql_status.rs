use crate::abi::consts::SIFT_FORMAT_MINOR;
use crate::abi::consts::{SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED};
pub use crate::abi::consts_shared::ST_NCOLS;
pub(crate) use crate::crt::host::sql::{
    sift_sql_host_derived_base_oid, sift_sql_host_derived_status, sift_sql_host_free_c_buf,
    sift_sql_host_inspect_status, sift_sql_host_l0_backlog_due_rel, sift_sql_host_may_inspect,
    sift_sql_host_percent_datum, sift_sql_host_ratio_datum, sift_sql_host_rel_nblocks, sift_sql_host_scratch_create,
    sift_sql_host_status_active_indexes, sift_sql_host_status_collect_candidates, sift_sql_host_status_emit_row,
    sift_sql_host_status_guarded, sift_sql_host_status_peek_and_ops, sift_sql_host_table_options_unapplied_rel,
    sift_sql_host_try_open_listed,
};
use crate::csys::sql_api::{
    CApiRel, CApiSpace, SIFT_API_BM25, SIFT_API_COL, SIFT_API_TABLE, SIFT_FMT_BAD, SIFT_FMT_EMPTY, SIFT_FMT_OTHER,
    am_name, api_am_is_derived, opt_cstr, space_of, text_datum,
};
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::engine::MAINT_FAILURES_COLUMN as ST_MAINT_FAILURES;
use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
pub use sift_maint::csys_sql_status_records::CStatusCandidate;
use sift_maint::csys_sql_status_records::{
    ST_AM, ST_B_PER_ROW, ST_COMPRESSION_RATIO, ST_DEAD_PCT, ST_DEAD_ROWS, ST_DIRTY_ROWS, ST_FORMAT_MAJOR,
    ST_FORMAT_MINOR, ST_FORMAT_NOTE, ST_FREE_BYTES, ST_HEAP_BYTES, ST_LAST_SHRINK_AT, ST_LIVE_ROWS, ST_MAINT_RUNNING,
    ST_QUARANTINE_REASON, ST_QUARANTINED, ST_RELATION, ST_REUSABLE_BYTES, ST_SHRINK_BLOCKED_BY, ST_SIZE_BYTES,
    ST_STATE, ST_TABLE_NAME, ST_VBLOCKS_LEFT,
};
use sift_pg_base::cstr::cstring_lossy;
use sift_pg_base::pg::{LockMode, McxtOps, McxtRef, OpenRel};
use std::ffi::CString;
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
    const fn new(check_derived_lag: bool) -> Self {
        Self { v: [0; ST_NCOLS], nulls: [true; ST_NCOLS], derived_lag: ptr::null(), check_derived_lag }
    }
    fn reset(&mut self) {
        self.v = [0usize; ST_NCOLS];
        self.nulls = [true; ST_NCOLS];
        self.derived_lag = ptr::null();
    }
    fn put(&mut self, col: usize, d: usize) {
        self.v[col] = d;
        self.nulls[col] = false;
    }
    fn put_text(&mut self, col: usize, text: &CStr) -> Result<(), SiftError> {
        self.put(col, text_datum(text)?);
        Ok(())
    }
    fn begin(&mut self, c: &CStatusCandidate) -> Result<(), SiftError> {
        self.reset();
        self.put(ST_RELATION, c.relid as usize);
        self.put(ST_TABLE_NAME, c.heap as usize);
        self.put_text(ST_AM, am_name(c.am))
    }
}
enum Seen {
    Gone,
    Locked,
    Whole,
}
/// Opens a relation without waiting for its lock.
fn open_listed(oid: u32) -> Result<Result<OpenRel, Seen>, SiftError> {
    // SAFETY: it takes any object id, and gives away one open of the relation with its lock.
    unsafe {
        let (rel, busy) = sift_sql_host_try_open_listed(oid)?;
        Ok(OpenRel::from_raw(rel, LockMode::ACCESS_SHARE).ok_or(if busy { Seen::Locked } else { Seen::Gone }))
    }
}
fn raw(rel: &HostRel) -> *mut HostRel {
    ptr::from_ref(rel).cast_mut()
}
fn size_of_rel(rel: &HostRel) -> Result<i64, SiftError> {
    // SAFETY: the relation is open.
    Ok(unsafe { sift_sql_host_rel_nblocks(raw(rel)) }? * BLCKSZ as i64)
}
fn ratio(num: i64, den: i64) -> Result<usize, SiftError> {
    // SAFETY: makes a value of SQL from two numbers.
    unsafe { sift_sql_host_ratio_datum(num.max(0) as u64, den as u64) }
}
fn fill_heap_bytes(row: &mut CStatusResult, c: &CStatusCandidate, size: i64) -> Result<(), SiftError> {
    if c.heap == c.relid {
        return Ok(());
    }
    let Ok(heap) = open_listed(c.heap)? else { return Ok(()) };
    let heap_bytes = size_of_rel(&heap)?;
    row.put(ST_HEAP_BYTES, heap_bytes as usize);
    if size > 0 {
        row.put(ST_COMPRESSION_RATIO, ratio(heap_bytes, size)?);
    }
    Ok(())
}
fn fill_common(row: &mut CStatusResult, c: &CStatusCandidate, r: &CApiRel, sp: &CApiSpace) -> Result<(), SiftError> {
    let (size, live) = (sp.relation_blocks * BLCKSZ as i64, sp.rows - sp.dead_rows);
    row.put(ST_LIVE_ROWS, live as usize);
    row.put(ST_DEAD_ROWS, sp.dead_rows as usize);
    if sp.has_buffered {
        row.put(ST_DIRTY_ROWS, sp.buffered_rows as usize);
    }
    if sp.rows > 0 {
        // SAFETY: makes a value of SQL from two numbers.
        let dead = unsafe { sift_sql_host_percent_datum(sp.dead_rows.max(0) as u64, sp.rows as u64) }?;
        row.put(ST_DEAD_PCT, dead);
    }
    row.put(ST_SIZE_BYTES, size as usize);
    fill_heap_bytes(row, c, size)?;
    if live > 0 {
        row.put(ST_B_PER_ROW, ratio(size, live)?);
    }
    row.put(ST_FREE_BYTES, (sp.free_blocks * BLCKSZ as i64) as usize);
    row.put(ST_REUSABLE_BYTES, (sp.reusable_blocks * BLCKSZ as i64) as usize);
    if r.am == SIFT_API_TABLE {
        row.put(ST_VBLOCKS_LEFT, sp.vblocks_left as usize);
    }
    if sp.busy_known {
        row.put(ST_MAINT_RUNNING, sp.busy as usize);
    }
    if sp.last_shrink != 0 {
        row.put(ST_LAST_SHRINK_AT, sp.last_shrink as usize);
    }
    // SAFETY: the reason is null or a C string that is never freed.
    if let Some(reason) = unsafe { opt_cstr(sp.shrink_blocked_by) } {
        row.put_text(ST_SHRINK_BLOCKED_BY, reason)?;
    }
    Ok(())
}
fn put_format(
    row: &mut CStatusResult,
    r: &CApiRel,
    size: i64,
    inspect_note: Option<&CStr>,
    is_scope_journal: bool,
) -> Result<(), SiftError> {
    let (major, minor) = r.version();
    if !r.inspect.is_null() || r.peek.status == SIFT_FMT_OTHER {
        row.put(ST_FORMAT_MAJOR, sift_abi::datum::from_i16(major as i16));
        row.put(ST_FORMAT_MINOR, sift_abi::datum::from_i16(minor as i16));
    }
    if !row.nulls[ST_FORMAT_NOTE] {
        return Ok(());
    }
    let version = |more: &str| -> CString { cstring_lossy(format!("Format {major}.{minor}{more}")) };
    let is_first = major == SIFT_FORMAT_MAJOR;
    let note = match (r.peek.status, inspect_note) {
        (SIFT_FMT_OTHER, _) => version(", written by a newer release"),
        (SIFT_FMT_BAD, _) => c"block 0 is not a metapage of pg_sift".to_owned(),
        _ if size == 0 || r.inspect.is_null() => c"empty".to_owned(),
        (_, Some(_)) if r.am == SIFT_API_COL && is_first && is_scope_journal => version(" (stays in Format 1)"),
        (_, Some(note)) => note.to_owned(),
        _ if r.am == SIFT_API_BM25 && is_first && minor >= SIFT_FORMAT_MINOR => version(" (current)"),
        _ => version(""),
    };
    row.put_text(ST_FORMAT_NOTE, &note)
}
fn state_of(busy: bool, failures: i32) -> &'static CStr {
    match (failures > 0, busy) {
        (true, _) => c"failing",
        (_, true) => c"maintaining",
        _ => c"ready",
    }
}
/// Reads what the list shows of a complete relation. A derived one also needs its heap and the index it derives from.
fn read(c: &CStatusCandidate, row: &mut CStatusResult) -> Result<Seen, SiftError> {
    let derived = api_am_is_derived(c.am);
    let (mut heap, mut other, mut base) = (None, None, ptr::null_mut());
    if derived {
        let open = match open_listed(c.heap)? {
            Ok(rel) => heap.insert(rel),
            Err(seen) => return Ok(seen),
        };
        // SAFETY: the relation is open.
        let base_oid = unsafe { sift_sql_host_derived_base_oid(raw(open), c.relid) }?;
        if base_oid == c.heap {
            base = raw(open);
        } else if base_oid != 0 {
            match open_listed(base_oid)? {
                Ok(rel) => base = raw(other.insert(rel)),
                Err(Seen::Locked) => return Ok(Seen::Locked),
                Err(_) => {}
            }
        }
    }
    let rel = match open_listed(c.relid)? {
        Ok(rel) => rel,
        Err(seen) => return Ok(seen),
    };
    let mut r = CApiRel { rel: raw(&rel), am: c.am, ..CApiRel::default() };
    // SAFETY: the relation is open, and the texts are null or C strings that live as long as it is.
    let (is_readable, index_quarantined, reason, note, is_scope_journal) = unsafe {
        let (is_readable, quarantined, reason, note, journal) = sift_sql_host_status_peek_and_ops(&mut r);
        (is_readable, quarantined, opt_cstr(reason), opt_cstr(note), journal)
    };
    let size = size_of_rel(&rel)?;
    let is_bad = r.peek.status == SIFT_FMT_BAD;
    let quarantined = (!is_bad && r.peek.flags & SIFT_META_QUARANTINED != 0) || index_quarantined;
    row.put(ST_QUARANTINED, quarantined as usize);
    if let Some(reason) = reason.filter(|_| quarantined) {
        row.put_text(ST_QUARANTINE_REASON, reason)?;
    }
    if r.peek.status == SIFT_FMT_OTHER || is_bad || quarantined || !is_readable {
        row.put_text(ST_STATE, if quarantined { c"quarantined" } else { c"invalid" })?;
        row.put(ST_SIZE_BYTES, size as usize);
    } else if derived {
        row.put(ST_SIZE_BYTES, size as usize);
        fill_heap_bytes(row, c, size)?;
        if r.peek.status == SIFT_FMT_EMPTY {
            row.put_text(ST_STATE, c"building")?;
        } else {
            let heap = heap.as_deref().map_or(ptr::null_mut(), raw);
            // SAFETY: the relations are open, or null.
            unsafe { sift_sql_host_derived_status(row, heap, base.cast(), r.rel) }?;
        }
    } else {
        // SAFETY: the relation is open.
        let sp = unsafe { space_of(&r) }?;
        fill_common(row, c, &r, &sp)?;
        if !r.inspect.is_null() {
            // SAFETY: as above.
            unsafe { sift_sql_host_inspect_status(row, &r, &sp) }?;
        }
        let failures = if row.nulls[ST_MAINT_FAILURES] { 0 } else { row.v[ST_MAINT_FAILURES] as i32 };
        row.put_text(ST_STATE, state_of(sp.busy, failures))?;
    }
    put_format(row, &r, size, note, is_scope_journal)?;
    Ok(Seen::Whole)
}
/// Fills the row of a relation. False when the list leaves it out.
pub(crate) fn sift_rs_status_one(c: &CStatusCandidate, row: &mut CStatusResult) -> Result<bool, SiftError> {
    // SAFETY: it takes any object id.
    if !unsafe { sift_sql_host_may_inspect(c.heap) }? {
        return Ok(false);
    }
    row.begin(c)?;
    if !c.valid {
        row.put_text(ST_STATE, if c.building { c"building" } else { c"invalid" })?;
        return Ok(true);
    }
    match read(c, row)? {
        Seen::Whole => {}
        Seen::Locked => row.put_text(ST_STATE, c"locked")?,
        Seen::Gone => return Ok(false),
    }
    Ok(true)
}
pub(crate) fn sift_rs_status_row_unreadable(
    row: &mut CStatusResult,
    c: &CStatusCandidate,
    message: &CStr,
) -> Result<(), SiftError> {
    row.begin(c)?;
    row.put_text(ST_STATE, c"invalid")?;
    row.put_text(ST_FORMAT_NOTE, &cstring_lossy(format!("unreadable: {}", message.to_string_lossy())))
}
/// Copies an array of PostgreSQL and frees it.
///
/// # Safety
/// `from` must be null or an array of `n` values in a memory context, which nobody else uses.
unsafe fn taken<T: Copy>((from, n): (*mut T, usize)) -> Vec<T> {
    // SAFETY: as the caller promises.
    unsafe {
        let values = sift_pg_base::guard::opt_slice(from, n).to_vec();
        sift_sql_host_free_c_buf(from.cast());
        values
    }
}
fn candidates(relid: Option<u32>) -> Result<Vec<CStatusCandidate>, SiftError> {
    // SAFETY: the function gives its array away.
    unsafe { Ok(taken(sift_sql_host_status_collect_candidates(relid.is_some(), relid.unwrap_or(0))?)) }
}
/// # Safety
/// `rsi` must be the result set of the function call.
pub(crate) unsafe fn sift_rs_status_run(
    relid: Option<u32>,
    with_health: bool,
    rsi: *mut sift_pg_sys::pg::ReturnSetInfo,
) -> Result<(), SiftError> {
    // SAFETY: null is the context of the caller.
    let mut scratch = sift_sql_host_scratch_create(unsafe { McxtRef::from_raw(ptr::null_mut()) }, c"sift status")?;
    let mut builds: Option<Vec<u32>> = None;
    for mut c in candidates(relid)? {
        sift_pg_base::pg::check_interrupts()?;
        if !c.valid {
            if builds.is_none() {
                // SAFETY: the function gives its array away.
                builds = Some(unsafe { taken(sift_sql_host_status_active_indexes()?) });
            }
            c.building = builds.as_ref().is_some_and(|builds| builds.contains(&c.relid));
        }
        let mut row = CStatusResult::new(with_health);
        // SAFETY: the row is writable, and the caller promises the result set.
        unsafe {
            if sift_sql_host_status_guarded(&c, &mut row, scratch.mcxt())? {
                sift_sql_host_status_emit_row(rsi.cast(), &row, with_health)?;
            }
        }
        scratch.reset()?;
    }
    Ok(())
}
pub(crate) fn sift_rs_derived_lag(relid: u32) -> Result<Option<usize>, SiftError> {
    let Some(c) = candidates(Some(relid))?.into_iter().next().filter(|c| api_am_is_derived(c.am)) else {
        return Ok(None);
    };
    let mut row = CStatusResult::new(true);
    // SAFETY: null is the context of the caller, and the text lives in the scratch context.
    unsafe {
        let scratch = sift_sql_host_scratch_create(McxtRef::from_raw(ptr::null_mut()), c"sift derived health")?;
        let is_shown = sift_sql_host_status_guarded(&c, &mut row, scratch.mcxt())?;
        opt_cstr(row.derived_lag).filter(|_| is_shown).map(text_datum).transpose()
    }
}
fn inspect_flag(relid: u32, flag: unsafe fn(*mut HostRel) -> Result<bool, SiftError>) -> Result<bool, SiftError> {
    // SAFETY: it takes any object id.
    if !unsafe { sift_sql_host_may_inspect(relid) }? {
        return Ok(false);
    }
    // SAFETY: the relation is open.
    open_listed(relid)?.map_or(Ok(false), |rel| unsafe { flag(raw(&rel)) })
}
pub(crate) fn sift_rs_table_options_unapplied(relid: u32) -> Result<bool, SiftError> {
    inspect_flag(relid, sift_sql_host_table_options_unapplied_rel)
}
pub(crate) fn sift_rs_l0_backlog_due(relid: u32) -> Result<bool, SiftError> {
    inspect_flag(relid, sift_sql_host_l0_backlog_due_rel)
}
