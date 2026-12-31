pub use crate::abi::consts::{
    ACCESS_SHARE_LOCK, MAX_BLOCK_NUMBER, SIFT_API_COL, SIFT_API_PROJ, SIFT_API_SCOPE, SIFT_API_TABLE, SIFT_FMT_BAD,
    SIFT_FMT_EMPTY, SIFT_FMT_KNOWN, SIFT_FMT_OTHER, SIFT_MSTEP_BUSY, SIFT_MSTEP_DEFERRED, SIFT_MSTEP_DONE,
    SIFT_MSTEP_FAILED, SIFT_MSTEP_GONE, SIFT_MSTEP_MORE,
};
pub use crate::abi::consts_shared::{
    SIFT_API_BM25, SIFT_COL_FORMAT_MAX_READ, SIFT_COL_FORMAT_MIN_READ, SIFT_SHRINK_OPEN,
};
pub(crate) use crate::crt::host::sql::{
    sift_sql_host_api_close, sift_sql_host_api_open, sift_sql_host_derived_maintain, sift_sql_host_get_am_name,
    sift_sql_host_inspect_long_words, sift_sql_host_inspect_maintain, sift_sql_host_inspect_space,
    sift_sql_host_maintain_f2_probe, sift_sql_host_maintain_fg_pace_enter, sift_sql_host_maintain_fg_pace_leave,
    sift_sql_host_maintain_fg_pace_pay, sift_sql_host_note_maintain_obs, sift_sql_host_now_and_wal,
    sift_sql_host_parts_run, sift_sql_host_prevent_ro_or_recovery, sift_sql_host_raise_bm25_no_parts,
    sift_sql_host_recovery_in_progress, sift_sql_host_rel_am, sift_sql_host_rel_nblocks,
    sift_sql_host_relid_is_derived, sift_sql_host_resolve_format, sift_sql_host_shrink_block_name,
    sift_sql_host_text_datum,
};
use core::ffi::{CStr, c_char, c_void};
use core::ops::Deref;
use core::ptr;
use sift_abi::HostRel;
use sift_host::SiftError;
pub use sift_maint::csys_sql_api_wire_types::{
    SPC_AM, SPC_BYTES, SPC_DEAD_ROWS, SPC_FREE_BLOCKS, SPC_FREE_EXTENTS, SPC_HIGH_WATER, SPC_LARGEST_FREE_EXTENT,
    SPC_LAST_SHRINK, SPC_MAINTENANCE_BUSY, SPC_NCOLS, SPC_PARTS, SPC_PENDING_BLOCKS, SPC_RELATION_BLOCKS,
    SPC_REUSABLE_BLOCKS, SPC_ROWS, SPC_SHRINK_BLOCKED_BY, SPC_TAIL_BLOCKS, SPC_USED_BLOCKS, SPC_VBLOCKS_LEFT,
};
use sift_pg_base::cstr::cstring_lossy;
use sift_pg_base::zero::FromZeros;
use std::ffi::CString;
static AM_NAMES: [&CStr; 6] = [c"sift", c"sift_col", c"sift_table", c"sift_proj", c"sift_preagg", c"sift_scope"];
pub use crate::crt::meta_peek::CMetaPeek;
pub use sift_pg_f2_storage::manifest::rt::inspect::CMaintainResult;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CApiRel {
    pub rel: *mut HostRel,
    pub am: u32,
    pub peek: CMetaPeek,
    pub inspect: *const c_void,
}
impl CApiRel {
    pub(crate) fn version(&self) -> (u16, u16) {
        (self.peek.major, self.peek.minor)
    }
}
impl Default for CApiRel {
    fn default() -> Self {
        Self { rel: ptr::null_mut(), am: 0, peek: CMetaPeek::default(), inspect: ptr::null() }
    }
}
pub use sift_pg_base::abi::engine::CApiSpace;
/// A relation of pg_sift that a SQL function reads. It is open until this is dropped.
struct ApiRel(CApiRel);
impl ApiRel {
    fn open(relid: u32) -> Result<Self, SiftError> {
        let mut rel = Self(CApiRel::default());
        // SAFETY: it takes any object id, and the record is writable.
        unsafe { sift_sql_host_api_open(relid, ACCESS_SHARE_LOCK, &mut rel.0) }?;
        Ok(rel)
    }
    fn maintain(&self, force: bool) -> Result<CMaintainResult, SiftError> {
        let mut done = CMaintainResult::new_zeroed();
        // SAFETY: the relation is open, and the result is writable.
        unsafe { sift_sql_host_inspect_maintain(&self.0, &mut done, force) }?;
        Ok(done)
    }
}
impl Deref for ApiRel {
    type Target = CApiRel;
    fn deref(&self) -> &CApiRel {
        &self.0
    }
}
impl Drop for ApiRel {
    fn drop(&mut self) {
        // SAFETY: this value owns the open relation.
        unsafe { sift_sql_host_api_close(&mut self.0, ACCESS_SHARE_LOCK) }
    }
}
/// `text` as a value of SQL.
pub(crate) fn text_datum(text: &CStr) -> Result<usize, SiftError> {
    // SAFETY: the text ends with a zero byte.
    unsafe { sift_sql_host_text_datum(text.as_ptr()) }
}
#[inline]
pub const fn api_am_is_derived(am: u32) -> bool {
    am >= SIFT_API_PROJ && am <= SIFT_API_SCOPE
}
pub(crate) fn am_name(am: u32) -> &'static CStr {
    AM_NAMES[(am as usize).min(AM_NAMES.len() - 1)]
}
pub extern "C" fn sift_api_am_name(am: u32) -> *const c_char {
    am_name(am).as_ptr()
}
/// Finds the access method `amoid` of pg_sift.
///
/// # Safety
/// `am_out` must be writable.
pub unsafe extern "C" fn sift_api_am_by_oid(amoid: u32, am_out: *mut u32) -> bool {
    let name = if amoid == 0 { ptr::null() } else { sift_sql_host_get_am_name(amoid) };
    // SAFETY: the name is null or a C string.
    let known = unsafe { opt_cstr(name) }.and_then(|name| AM_NAMES.iter().position(|&known| known == name));
    if let Some(am) = known {
        // SAFETY: as the caller promises.
        unsafe { *am_out = am as u32 };
    }
    known.is_some()
}
/// # Safety
/// `rel` must be null or an open relation, and `am_out` writable.
pub unsafe extern "C" fn sift_api_am_of(rel: *mut HostRel, am_out: *mut u32) -> bool {
    // SAFETY: as the caller promises.
    unsafe { !rel.is_null() && sift_api_am_by_oid(sift_sql_host_rel_am(rel), am_out) }
}
/// `numerator / denominator` rounded to hundredths.
fn hundredths(numerator: i128, denominator: u64) -> CString {
    let rounded = (numerator * 100 + i128::from(denominator / 2)) / i128::from(denominator);
    cstring_lossy(format!("{}.{:02}", rounded / 100, rounded % 100))
}
pub(crate) fn percent_text(part: u64, whole: u64) -> CString {
    hundredths(i128::from(part) * 100, whole)
}
pub(crate) fn ratio_text(num: u64, den: u64) -> CString {
    hundredths(i128::from(num), den)
}
pub extern "C" fn sift_api_shrink_blocked_by(shrink_blocked: u16) -> *const c_char {
    if shrink_blocked == SIFT_SHRINK_OPEN {
        ptr::null()
    } else {
        sift_sql_host_shrink_block_name(shrink_blocked as i32)
    }
}
/// # Safety
/// `space` must be null or valid.
pub unsafe fn sift_inspect_set_busy(space: *mut CApiSpace, busy: bool) {
    // SAFETY: as the caller promises.
    if let Some(space) = unsafe { space.as_mut() } {
        space.busy_known = !sift_sql_host_recovery_in_progress();
        space.busy = space.busy_known && busy;
    }
}
/// How a relation uses its file.
///
/// # Safety
/// `r` must name an open relation.
pub(crate) unsafe fn space_of(r: &CApiRel) -> Result<CApiSpace, SiftError> {
    let mut space = CApiSpace::default();
    // SAFETY: as the caller promises.
    unsafe {
        space.relation_blocks = sift_sql_host_rel_nblocks(r.rel)?;
        if r.peek.status == SIFT_FMT_EMPTY {
            space.busy_known = true;
            space.has_vblocks = r.am == SIFT_API_TABLE;
            space.vblocks_left = i64::from(MAX_BLOCK_NUMBER);
        } else {
            sift_sql_host_inspect_space(r, &mut space)?;
        }
    }
    Ok(space)
}
pub(crate) fn maintain_status_name(step: u32, busy: bool) -> &'static CStr {
    match step {
        SIFT_MSTEP_DONE if busy => c"busy",
        SIFT_MSTEP_MORE => c"more",
        SIFT_MSTEP_BUSY => c"busy",
        SIFT_MSTEP_DEFERRED => c"deferred",
        SIFT_MSTEP_FAILED => c"failed",
        SIFT_MSTEP_GONE => c"gone",
        _ => c"done",
    }
}
pub(crate) fn sift_rs_index_format(relid: u32) -> Result<([usize; 4], [bool; 4]), SiftError> {
    let r = ApiRel::open(relid)?;
    let is_bm25 = r.am == SIFT_API_BM25;
    // SAFETY: the relation is open.
    let (major, minor) =
        if r.peek.status == SIFT_FMT_EMPTY { unsafe { sift_sql_host_resolve_format(r.rel) }? } else { r.version() };
    // SAFETY: as above.
    let long_words = is_bm25 && unsafe { sift_sql_host_inspect_long_words(&*r) }?;
    let readable = || cstring_lossy(format!("{SIFT_COL_FORMAT_MIN_READ} to {SIFT_COL_FORMAT_MAX_READ}"));
    let reads = if is_bm25 { 0 } else { text_datum(&readable())? };
    let values = [usize::from(major), usize::from(minor), usize::from(long_words), reads];
    Ok((values, [false, false, !is_bm25, is_bm25]))
}
/// # Safety
/// `row` must be the record that the entry of the function made for its rows.
pub(crate) unsafe fn sift_rs_parts_exec(relid: u32, row: *mut c_void) -> Result<(), SiftError> {
    let r = ApiRel::open(relid)?;
    // SAFETY: the relation is open, and the caller promises the rest.
    unsafe {
        if r.am == SIFT_API_BM25 {
            sift_sql_host_raise_bm25_no_parts(r.rel)
        } else {
            sift_sql_host_parts_run(&*r, row.cast())
        }
    }
}
pub(crate) fn sift_rs_space_exec(
    relid: u32,
    values: &mut [usize; SPC_NCOLS],
    nulls: &mut [bool; SPC_NCOLS],
) -> Result<(), SiftError> {
    let r = ApiRel::open(relid)?;
    // SAFETY: the relation is open.
    let s = unsafe { space_of(&r) }?;
    let mut put = |column: usize, value: Option<usize>| {
        (values[column], nulls[column]) = (value.unwrap_or(0), value.is_none());
    };
    put(SPC_AM, Some(text_datum(am_name(r.am))?));
    put(SPC_RELATION_BLOCKS, Some(s.relation_blocks as usize));
    put(SPC_HIGH_WATER, Some(s.high_water as usize));
    put(SPC_USED_BLOCKS, Some(s.used_blocks as usize));
    put(SPC_FREE_BLOCKS, Some(s.free_blocks as usize));
    put(SPC_REUSABLE_BLOCKS, Some(s.reusable_blocks as usize));
    put(SPC_PENDING_BLOCKS, Some(s.pending_blocks as usize));
    put(SPC_FREE_EXTENTS, Some(s.free_extents as usize));
    put(SPC_LARGEST_FREE_EXTENT, s.has_largest.then_some(s.largest_free_extent as usize));
    put(SPC_PARTS, Some(s.parts as u32 as usize));
    put(SPC_ROWS, Some(s.rows as usize));
    put(SPC_DEAD_ROWS, Some(s.dead_rows as usize));
    put(SPC_BYTES, Some(s.bytes as usize));
    put(SPC_MAINTENANCE_BUSY, s.busy_known.then_some(s.busy as usize));
    put(SPC_LAST_SHRINK, (s.last_shrink != 0).then_some(s.last_shrink as usize));
    // SAFETY: the reason is null or a C string that is never freed.
    let blocked_by = unsafe { opt_cstr(s.shrink_blocked_by) };
    put(SPC_SHRINK_BLOCKED_BY, blocked_by.map(text_datum).transpose()?);
    put(SPC_VBLOCKS_LEFT, s.has_vblocks.then_some(s.vblocks_left as usize));
    put(SPC_TAIL_BLOCKS, Some(s.tail_blocks as usize));
    Ok(())
}
/// Promotes and merges the parts of an index of format 2. `None` for every other relation.
///
/// # Safety
/// `what` must be a C string.
pub(crate) unsafe fn sift_rs_maintain_f2(
    relid: u32,
    what: *const c_char,
    force: bool,
) -> Result<Option<(i32, i32)>, SiftError> {
    // SAFETY: as the caller promises.
    unsafe {
        if !sift_sql_host_maintain_f2_probe(relid)? {
            return Ok(None);
        }
        sift_sql_host_prevent_ro_or_recovery(what)?;
    }
    let done = ApiRel::open(relid)?.maintain(force)?;
    Ok(Some((done.promoted, done.merged)))
}
/// The pace of a job that a user waits for. It ends when this is dropped.
struct ForegroundPace;
impl Drop for ForegroundPace {
    fn drop(&mut self) {
        sift_sql_host_maintain_fg_pace_leave();
    }
}
pub(crate) fn sift_rs_maintain_exec(relid: u32) -> Result<CMaintainResult, SiftError> {
    // SAFETY: these functions take any object id.
    let (pace, is_derived) = unsafe {
        let pace = sift_sql_host_maintain_fg_pace_enter(relid)?.then_some(ForegroundPace);
        (pace, sift_sql_host_relid_is_derived(relid)?)
    };
    let mut done = CMaintainResult::new_zeroed();
    if is_derived {
        // SAFETY: the result is writable.
        unsafe { sift_sql_host_derived_maintain(relid, &mut done) }?;
    } else {
        let r = ApiRel::open(relid)?;
        let (start, wal_before) = now_and_wal();
        if !r.inspect.is_null() {
            done = r.maintain(false)?;
        }
        drop(r);
        let (end, wal_after) = now_and_wal();
        let duration_ms = (end.saturating_sub(start) / 1000).max(0) as u64;
        let step = if done.busy && done.step == SIFT_MSTEP_DONE { SIFT_MSTEP_BUSY } else { done.step };
        sift_sql_host_note_maintain_obs(relid, start, wal_after.saturating_sub(wal_before), duration_ms, &done, step);
    }
    if pace.is_some() {
        // SAFETY: waits on the backend thread.
        unsafe { sift_sql_host_maintain_fg_pace_pay() }?;
    }
    Ok(done)
}
fn now_and_wal() -> (i64, u64) {
    let (mut now, mut wal) = (0, 0);
    // SAFETY: both are writable.
    unsafe { sift_sql_host_now_and_wal(&mut now, &mut wal) };
    (now, wal)
}
/// # Safety
/// `text` must be null or a C string that lives for `'a`.
pub(crate) unsafe fn opt_cstr<'a>(text: *const c_char) -> Option<&'a CStr> {
    // SAFETY: as the caller promises.
    (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) })
}
