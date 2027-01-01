//! The registry of shared tables: which segment holds the table of a name, for this build of the library.

use crate::crt::vis_dsm::{self as host, AddinLock};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use core::sync::atomic::Ordering;
use sift_host::SiftError;
use sift_pg_base::backend_cell::StateCell;
pub use sift_pg_table::types::SiftDsmInitFn;
use sift_shm::SIFT_DSM_CODE_ID_BYTES;
use sift_shm::dsmreg::{
    DSM_DIR_ENTRIES, DSM_DIR_WARM_BITS, DSM_DIR_WARM_DSA, DSM_DIR_WARM_LEDGER, DSM_DYN_MAX, DSM_HANDLE_INVALID,
    DSM_NAME_LEN, DsmDir, DsmDirEnt, DsmDynBytes, dyn_bytes_lookup,
};
use std::ffi::CString;

const BAD_DIRECTORY: &CStr = c"the directory of the shared tables is not one this library can read";
const DIRECTORY_FULL: &CStr = c"the directory of the shared tables is full";
const HINT_FULL: &CStr = c"Every table is mapped by a backend; the tables are given back when their sessions end.";
pub(crate) const HINT_SHORTAGE: &CStr =
    c"Make room for dynamic shared memory (dynamic_shared_memory_type, the size of /dev/shm).";

/// Why this process got no table the last time.
#[derive(Clone, Debug)]
pub(crate) struct NoRoom {
    pub(crate) why: CString,
    pub(crate) hint: Option<CString>,
}

impl NoRoom {
    fn new(why: &CStr, hint: Option<&CStr>) -> Self {
        Self { why: why.into(), hint: hint.map(Into::into) }
    }
}

struct Local {
    no_room: Option<NoRoom>,
    directory: Option<&'static DsmDir>,
    #[cfg(feature = "testing")]
    last_held: Option<&'static DsmDirEnt>,
    /// `None` before the first use.
    mapped_bytes: Option<Option<&'static [DsmDynBytes; DSM_DYN_MAX]>>,
}

sift_pg_base::pg_backend_local! {
    static LOCAL: StateCell<Local> = const {
        StateCell::new(Local {
            no_room: None,
            directory: None,
            #[cfg(feature = "testing")]
            last_held: None,
            mapped_bytes: None,
        })
    };
}

/// How a table is found, and how long it stays.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DsmOpen {
    /// Take the table of the name whatever size it has.
    pub(crate) any_size: bool,
    /// The bits of `users` that keep the table while no process uses it.
    pub(crate) keep_warm: u32,
}

impl DsmOpen {
    /// Stays after its last user; `area` tells that its first word is the handle of an area.
    pub(crate) fn warm(area: bool) -> Self {
        Self { any_size: false, keep_warm: if area { DSM_DIR_WARM_DSA } else { DSM_DIR_WARM_LEDGER } }
    }
}

/// # Safety
/// `dir` must be null or point to a mapped directory.
pub(crate) unsafe fn sift_rs_dsm_dir_init(dir: *mut DsmDir) {
    // SAFETY: as the caller promises.
    if let Some(dir) = unsafe { dir.as_ref() } {
        sift_pg_base::ffi_catch_keep!((), dir.init());
    }
}

pub(crate) fn no_room() -> NoRoom {
    LOCAL.with_data(|local| local.no_room.clone()).unwrap_or_else(|| NoRoom::new(c"", None))
}

fn note_no_room(why: &CStr, hint: Option<&CStr>) {
    LOCAL.with_data(|local| local.no_room = Some(NoRoom::new(why, hint)));
}

/// The text stays valid until this process fails to get another table.
pub extern "C" fn sift_dsm_why() -> *const c_char {
    LOCAL.with_data(|local| local.no_room.as_ref().map_or(c"".as_ptr(), |no_room| no_room.why.as_ptr()))
}

fn directory_segment() -> Result<Option<&'static DsmDir>, SiftError> {
    if let Some(directory) = LOCAL.with_data(|local| local.directory) {
        return Ok(Some(directory));
    }
    match host::directory_segment()? {
        Ok(directory) => {
            LOCAL.with_data(|local| local.directory = Some(directory));
            Ok(Some(directory))
        }
        Err(why) => {
            note_no_room(&why, Some(HINT_SHORTAGE));
            Ok(None)
        }
    }
}

fn directory() -> Result<Option<&'static DsmDir>, SiftError> {
    let Some(directory) = directory_segment()? else { return Ok(None) };
    if directory.is_unfinished() {
        let _held = AddinLock::exclusive();
        if directory.is_unfinished() {
            directory.init();
        }
    }
    if !directory.is_ready() {
        note_no_room(BAD_DIRECTORY, None);
        return Ok(None);
    }
    Ok(Some(directory))
}

/// Gives back the tables of other builds and sizes that no process uses any more.
fn reap(directory: &DsmDir, name: &[u8], build: &[u8], size: u64) -> Result<(), SiftError> {
    for entry in &directory.ent {
        let Some(handle) = entry.segment().filter(|_| !entry.is_mapped()) else { continue };
        if !entry.is_idle() && !entry.build.is(build) {
            let stale: Vec<u8> = entry.build.text().collect();
            host::reap_warm(&directory.idle_warm_build(&stale))?;
        } else if entry.is_stale(name, build, size) {
            host::unpin_segment(handle)?;
            entry.free();
        }
    }
    Ok(())
}

fn hold(entry: &'static DsmDirEnt) -> Result<*mut c_void, SiftError> {
    let at = host::map_entry(entry)?;
    note_held(entry);
    Ok(at)
}

fn note_held(_entry: &'static DsmDirEnt) {
    #[cfg(feature = "testing")]
    LOCAL.with_data(|local| local.last_held = Some(_entry));
}

/// The table `name` of `size` bytes, made if there is none. Null when the server has no room for it; [`no_room`]
/// tells why.
///
/// # Safety
/// `init` must make a valid table from `size` zeroed bytes.
pub(crate) unsafe fn open(
    name: &CStr,
    size: usize,
    init: SiftDsmInitFn,
    how: DsmOpen,
) -> Result<*mut c_void, SiftError> {
    let Some(directory) = directory()? else { return Ok(ptr::null_mut()) };
    let build = host::code_id();
    let (key, build) = (name.to_bytes(), build.to_bytes());
    if key.len() >= DSM_NAME_LEN || build.len() >= SIFT_DSM_CODE_ID_BYTES {
        let name = name.to_string_lossy();
        return Err(SiftError::invariant(format!("the name or the build of the shared table {name} is too long")));
    }
    let limit = host::shared_tables_limit().min(DSM_DIR_ENTRIES);
    let wanted = if how.any_size { 0 } else { size as u64 };
    {
        let _held = AddinLock::shared();
        let found = directory.find(key, build, wanted, limit);
        if let Some(entry) = found.filter(|entry| entry.segment().is_some_and(host::is_mapped)) {
            return hold(entry);
        }
    }
    let _held = AddinLock::exclusive();
    if let Some(entry) = directory.find(key, build, wanted, limit) {
        let at = hold(entry)?;
        reap(directory, key, build, entry.size.load(Ordering::Relaxed))?;
        return Ok(at);
    }
    reap(directory, key, build, size as u64)?;
    let Some(entry) = directory.claim(limit) else {
        note_no_room(DIRECTORY_FULL, Some(HINT_FULL));
        return Ok(ptr::null_mut());
    };
    if let Some(handle) = entry.segment() {
        host::unpin_segment(handle)?;
        entry.free();
    }
    // SAFETY: as the caller promises.
    match unsafe { host::create_entry(entry, name, size, init) }? {
        Ok((handle, at)) => {
            entry.users.fetch_or(how.keep_warm, Ordering::AcqRel);
            entry.fill(key, build, size as u64, handle);
            note_held(entry);
            Ok(at)
        }
        Err(why) => {
            note_no_room(&why, Some(HINT_SHORTAGE));
            Ok(ptr::null_mut())
        }
    }
}

/// Lets go of the table `name`, and gives it back when no other process uses it.
///
/// # Safety
/// Nothing in this process may use the table any more.
pub(crate) unsafe fn unmap(name: &CStr, size: usize) -> Result<(), SiftError> {
    let Some(directory) = directory()? else { return Ok(()) };
    let limit = host::shared_tables_limit().min(DSM_DIR_ENTRIES);
    let _held = AddinLock::exclusive();
    if let Some(entry) = directory.find(name.to_bytes(), host::code_id().to_bytes(), size as u64, limit)
        && let Some(handle) = entry.segment()
        // SAFETY: as the caller promises.
        && unsafe { host::detach_mapping(handle) }
        && entry.is_idle()
    {
        host::unpin_segment(handle)?;
        entry.free();
    }
    Ok(())
}

/// The table `name` that a process of `build` made, and its size. `None` when there is none.
pub fn find(name: &CStr, build: &CStr) -> Result<Option<(*mut c_void, usize)>, SiftError> {
    let Some(directory) = directory()? else { return Ok(None) };
    let _held = AddinLock::shared();
    let Some(entry) = directory.find(name.to_bytes(), build.to_bytes(), 0, DSM_DIR_ENTRIES) else { return Ok(None) };
    Ok(Some((hold(entry)?, entry.size.load(Ordering::Relaxed) as usize)))
}

fn mapped_bytes() -> Option<&'static [DsmDynBytes; DSM_DYN_MAX]> {
    if let Some(found) = LOCAL.with_data(|local| local.mapped_bytes) {
        return found;
    }
    let table = host::mapped_bytes_table();
    LOCAL.with_data(|local| local.mapped_bytes = Some(table));
    table
}

/// Notes how many bytes the table `name` has mapped besides its segment.
pub fn note_mapped_bytes(name: &CStr, bytes: u64) {
    let (Some(table), name) = (mapped_bytes(), name.to_bytes()) else { return };
    if let Some(entry) = table.iter().find(|entry| entry.name.is(name)) {
        entry.bytes.store(bytes, Ordering::Relaxed);
        return;
    }
    let _held = AddinLock::exclusive();
    if let Some(entry) = table.iter().find(|entry| entry.name.is(name) || entry.name.is(b"")) {
        entry.name.set(name);
        entry.bytes.store(bytes, Ordering::Relaxed);
    }
}

/// The name and the bytes of the table in place `i`, with an empty name when the place holds no table of this
/// build. `None` after the last place.
pub fn listed_table(i: usize) -> Result<Option<(Vec<u8>, u64)>, SiftError> {
    let Some(entry) = directory()?.and_then(|directory| directory.ent.get(i)) else { return Ok(None) };
    let (name, size): (Vec<u8>, u64) = {
        let _held = AddinLock::shared();
        if entry.segment().is_none() || !entry.build.is(host::code_id().to_bytes()) {
            return Ok(Some((Vec::new(), 0)));
        }
        (entry.name.text().collect(), entry.size.load(Ordering::Relaxed))
    };
    let mapped = mapped_bytes().map_or(0, |table| dyn_bytes_lookup(table, &name));
    Ok(Some((name, size.max(mapped))))
}

/// The table in place `i` of the directory, also of a directory that this library cannot read.
pub(crate) fn entry_at(i: c_int) -> Result<Option<&'static DsmDirEnt>, SiftError> {
    let Ok(i) = usize::try_from(i) else { return Ok(None) };
    Ok(directory_segment()?.and_then(|directory| directory.ent.get(i)))
}

/// The processes that use a table, without this one when `others_only` is set.
pub(crate) fn users_of(entry: &DsmDirEnt, others_only: bool) -> u32 {
    let users = entry.users.load(Ordering::Relaxed) & !DSM_DIR_WARM_BITS;
    let mine = others_only && entry.segment().is_some_and(host::is_mapped);
    users.wrapping_sub(u32::from(mine))
}

pub(crate) fn handle_of(entry: &DsmDirEnt) -> u32 {
    entry.segment().unwrap_or(DSM_HANDLE_INVALID)
}

/// Counts one user too many for the last table. False when this process has none.
#[cfg(feature = "testing")]
pub(crate) fn test_leak_user() -> bool {
    let last = LOCAL.with_data(|local| local.last_held);
    last.inspect(|entry| _ = entry.users.fetch_add(1, Ordering::Relaxed)).is_some()
}

/// Changes the magic of the directory and returns the old one. `None` when there is no directory.
#[cfg(feature = "testing")]
pub(crate) fn test_magic(magic: u32) -> Result<Option<u32>, SiftError> {
    Ok(directory_segment()?.map(|directory| directory.magic.swap(magic, Ordering::AcqRel)))
}
