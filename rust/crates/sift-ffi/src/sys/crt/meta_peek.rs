//! Rust cutover of `src/core/meta_peek.c`.

pub(crate) use crate::sys::crt::host::io_meta::{
    sift_r3_host_api_am_is_derived, sift_r3_host_col_f1_track_step, sift_r3_host_col_is_index,
    sift_r3_host_col_meta_note_failure, sift_r3_host_f2_maint_step,
    sift_r3_host_f2_quarantine_info, sift_r3_host_meta_base_size, sift_r3_host_meta_format_version,
    sift_r3_host_meta_format_write_ceiling, sift_r3_host_meta_inspect_ops_ptrs,
    sift_r3_host_meta_major_memo_slot, sift_r3_host_meta_module_version,
    sift_r3_host_meta_new_format_journal, sift_r3_host_meta_peek_block0,
    sift_r3_host_meta_rel_info, sift_r3_host_meta_test_create_f1, sift_r3_host_tbl_is_table,
};
use core::cell::RefCell;
use core::ffi::{c_char, c_void};
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{CRelFileLocator, INVALID_OID, cstr_or_empty, set_err, sift_r3_host_rel_name};
pub use crate::abi::consts::{SIFT_FMT_BAD, SIFT_FMT_EMPTY, SIFT_FMT_KNOWN, SIFT_FMT_OTHER};
use crate::abi::consts::{SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED};
use crate::r3_f1_ws_ffi::scan::check_status;

#[allow(unused_imports)]
pub(crate) use crate::abi::consts::SIFT_FORMAT2_MAJOR;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_MAGIC;
const SIFT_PT_META: u16 = 1;
const SIFT_F2_META_STATE_FLAGS_OFFSET: usize = 36;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_F2_META_PREFIX_QUARANTINED;
const SIFT_NEW_FORMAT_DEPTH: usize = 4;
const MAJOR_MEMO_N: usize = 16;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct CMetaPeek {
    pub status: u32,
    pub major: u16,
    pub minor: u16,
    pub flags: u32,
    pub magic: u32,
    pub used: u32,
}

#[derive(Clone, Copy, Default)]
struct MajorMemo {
    relid: u32,
    file: u32,
    major: u16,
    minor: u16,
}

struct MetaPeekState {
    override_stack: [u16; SIFT_NEW_FORMAT_DEPTH],
    override_depth: usize,
    memo: [MajorMemo; MAJOR_MEMO_N],
}

impl MetaPeekState {
    const fn new() -> Self {
        Self {
            override_stack: [0; SIFT_NEW_FORMAT_DEPTH],
            override_depth: 0,
            memo: [MajorMemo {
                relid: INVALID_OID,
                file: 0,
                major: 0,
                minor: 0,
            }; MAJOR_MEMO_N],
        }
    }
}

thread_local! {
    static META_STATE: RefCell<MetaPeekState> = const { RefCell::new(MetaPeekState::new()) };
}

/// Pure page parser for block 0 metapage (`peek_page` from `src/core/meta_peek.c`).
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_meta_peek_page(
    is_new: bool,
    layout_ok: bool,
    page_type: u16,
    used: u32,
    data: *const u8,
) -> CMetaPeek {
    let mut peek = CMetaPeek {
        status: SIFT_FMT_BAD,
        ..Default::default()
    };
    // SAFETY: reads compile-time offset constant.
    let base_sz = unsafe { sift_r3_host_meta_base_size() };
    if is_new || !layout_ok || page_type != SIFT_PT_META || used < base_sz || data.is_null() {
        return peek;
    }
    // SAFETY: `used >= base_sz` guarantees header prefix is readable.
    let (magic, major, minor, f1_flags, f2_state_flags) = unsafe {
        let magic = core::ptr::read_unaligned(data.cast::<u32>());
        let major = core::ptr::read_unaligned(data.add(4).cast::<u16>());
        let minor = core::ptr::read_unaligned(data.add(6).cast::<u16>());
        let f1_flags = core::ptr::read_unaligned(data.add(20).cast::<u32>());
        let f2_sf =
            core::ptr::read_unaligned(data.add(SIFT_F2_META_STATE_FLAGS_OFFSET).cast::<u32>());
        (magic, major, minor, f1_flags, f2_sf)
    };
    if magic != SIFT_MAGIC {
        peek.magic = magic;
        peek.used = used;
        return peek;
    }
    peek.major = major;
    peek.minor = minor;
    peek.status = if major == SIFT_FORMAT_MAJOR || major == SIFT_FORMAT2_MAJOR {
        SIFT_FMT_KNOWN
    } else {
        SIFT_FMT_OTHER
    };
    if major == SIFT_FORMAT_MAJOR {
        peek.flags = f1_flags & SIFT_META_QUARANTINED;
    } else if major == SIFT_FORMAT2_MAJOR && (f2_state_flags & SIFT_F2_META_PREFIX_QUARANTINED) != 0
    {
        peek.flags = SIFT_META_QUARANTINED;
    }
    peek
}

/// Replaces `sift_meta_inspect_compatible` from `src/core/meta_peek.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_meta_inspect_compatible(peek: CMetaPeek, am: i32) -> bool {
    // SAFETY: checks derived AM enum.
    !unsafe { sift_r3_host_api_am_is_derived(am) }
        || peek.status != SIFT_FMT_KNOWN
        || peek.major == SIFT_FORMAT2_MAJOR
}

/// Replaces `sift_meta_inspect_ops` from `src/core/meta_peek.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_meta_inspect_ops(peek: CMetaPeek, table: bool) -> *const c_void {
    let (mut f2, mut f1_tbl, mut f1_dir) =
        (core::ptr::null(), core::ptr::null(), core::ptr::null());
    // SAFETY: reads constant vtable pointers.
    unsafe { sift_r3_host_meta_inspect_ops_ptrs(&mut f2, &mut f1_tbl, &mut f1_dir) };
    if peek.major == SIFT_FORMAT2_MAJOR {
        f2
    } else if peek.major == SIFT_FORMAT_MAJOR {
        if table { f1_tbl } else { f1_dir }
    } else {
        core::ptr::null()
    }
}

/// Replaces `sift_meta_quarantine_ops` from `src/core/meta_peek.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_meta_quarantine_ops(peek: CMetaPeek) -> *const c_void {
    if peek.status == SIFT_FMT_KNOWN {
        sift_meta_inspect_ops(peek, false)
    } else {
        core::ptr::null()
    }
}

/// Replaces `sift_tbl_push_new_format` from `src/core/meta_peek.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_push_new_format(major: u16) {
    META_STATE.with(|cell| {
        let mut s = cell.borrow_mut();
        let d = s.override_depth;
        if d < SIFT_NEW_FORMAT_DEPTH {
            s.override_stack[d] = major;
            s.override_depth = d + 1;
        }
    });
}

/// Replaces `sift_tbl_pop_new_format` from `src/core/meta_peek.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tbl_pop_new_format() {
    META_STATE.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.override_depth > 0 {
            s.override_depth -= 1;
        }
    });
}

/// Replaces `sift_new_relation_format_major` from `src/core/meta_peek.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_new_relation_format_major() -> u16 {
    // SAFETY: reads global bool flags.
    if unsafe { sift_r3_host_meta_new_format_journal() } {
        return SIFT_FORMAT_MAJOR;
    }
    let ov = META_STATE.with(|c| {
        let s = c.borrow();
        if s.override_depth > 0 {
            Some(s.override_stack[s.override_depth - 1])
        } else {
            None
        }
    });
    if let Some(m) = ov {
        return m;
    }
    // SAFETY: reads test flag.
    if unsafe { sift_r3_host_meta_test_create_f1() } {
        return SIFT_FORMAT_MAJOR;
    }
    SIFT_FORMAT2_MAJOR
}

/// Replaces `sift_new_relation_format_minor` from `src/core/meta_peek.c`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_new_relation_format_minor() -> u16 {
    // SAFETY: reads format version GUCs.
    unsafe {
        sift_r3_host_meta_format_version().min(sift_r3_host_meta_format_write_ceiling()) as u16
    }
}

/// Replaces `sift_meta_memo_inval` from `src/core/meta_peek.c`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_meta_memo_inval(rel: *mut c_void) {
    let (mut oid, mut loc, mut rk, mut pers, mut hs): (u32, CRelFileLocator, c_char, c_char, bool) =
        (0, CRelFileLocator::default(), 0, 0, false);
    // SAFETY: reads `Relation` fields.
    unsafe { sift_r3_host_meta_rel_info(rel, &mut oid, &mut loc, &mut rk, &mut pers, &mut hs) };
    META_STATE.with(|cell| {
        let mut s = cell.borrow_mut();
        for m in &mut s.memo {
            if m.relid == oid && m.file == loc.rel_number {
                m.relid = INVALID_OID;
            }
        }
    });
}

fn resolve_version(rel: *mut c_void, err: *mut SiftErrBuf) -> Result<(u16, u16), SiftStatus> {
    let (mut oid, mut loc, mut rk, mut pers, mut has_storage): (
        u32,
        CRelFileLocator,
        c_char,
        c_char,
        bool,
    ) = (0, CRelFileLocator::default(), 0, 0, false);
    // SAFETY: reads `Relation` fields.
    unsafe {
        sift_r3_host_meta_rel_info(
            rel,
            &mut oid,
            &mut loc,
            &mut rk,
            &mut pers,
            &mut has_storage,
        )
    };
    let hit = META_STATE.with(|cell| {
        let s = cell.borrow();
        for m in &s.memo {
            if m.relid == oid && m.file == loc.rel_number {
                return Some((m.major, m.minor));
            }
        }
        None
    });
    if let Some(pair) = hit {
        return Ok(pair);
    }
    let mut peek = CMetaPeek::default();
    // SAFETY: peeks block 0 inside `SIFT_HOST_TRY`.
    check_status(unsafe { sift_r3_host_meta_peek_block0(rel, &mut peek, err) })?;
    match peek.status {
        SIFT_FMT_EMPTY => {
            let major = if rk != b'i' as c_char && has_storage && pers != b't' as c_char {
                SIFT_FORMAT_MAJOR
            } else {
                sift_new_relation_format_major()
            };
            let minor = if major == SIFT_FORMAT2_MAJOR {
                sift_new_relation_format_minor()
            } else {
                0
            };
            Ok((major, minor))
        }
        SIFT_FMT_KNOWN => {
            // SAFETY: allocates next ring slot with `SIFT_RING_SLOT` test instrumentation.
            let slot = unsafe { sift_r3_host_meta_major_memo_slot() } % MAJOR_MEMO_N;
            META_STATE.with(|cell| {
                let mut s = cell.borrow_mut();
                s.memo[slot] = MajorMemo {
                    relid: oid,
                    file: loc.rel_number,
                    major: peek.major,
                    minor: peek.minor,
                };
            });
            Ok((peek.major, peek.minor))
        }
        SIFT_FMT_OTHER => {
            // SAFETY: reads relation name and module version.
            let (rname, ver) = unsafe {
                (
                    cstr_or_empty(sift_r3_host_rel_name(rel)),
                    cstr_or_empty(sift_r3_host_meta_module_version()),
                )
            };
            let msg = format!(
                "sift index \"{rname}\" has format major {}, which this build (pg_sift {ver}) does not read",
                peek.major
            );
            // SAFETY: sets unsupported error.
            Err(unsafe {
                set_err(
                    err,
                    SiftStatus::ErrUnsupported,
                    &msg,
                    None,
                    Some("Install the pg_sift release that wrote the index, or REINDEX it."),
                )
            })
        }
        _ => {
            let msg = if peek.used != 0 {
                format!(
                    "Bad metapage (magic 0x{:08x}, {} bytes).",
                    peek.magic, peek.used
                )
            } else {
                "Block 0 is not a metapage.".to_owned()
            };
            // SAFETY: sets corrupt index error.
            Err(unsafe { set_err(err, SiftStatus::ErrCorruptIndex, &msg, None, None) })
        }
    }
}

/// Fallible Rust core of `sift_meta_resolve_major`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_meta_resolve_major(
    rel: *mut c_void,
    out_major: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match resolve_version(rel, err) {
        Ok((maj, _)) => {
            // SAFETY: `out_major` is writable.
            unsafe { *out_major = maj };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

/// Fallible Rust core of `sift_meta_resolve_minor`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_meta_resolve_minor(
    rel: *mut c_void,
    out_minor: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match resolve_version(rel, err) {
        Ok((_, min)) => {
            // SAFETY: `out_minor` is writable.
            unsafe { *out_minor = min };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

fn is_f2_storage(rel: *mut c_void, err: *mut SiftErrBuf) -> Result<bool, SiftStatus> {
    let (mut oid, mut loc, mut rk, mut pers, mut hs): (u32, CRelFileLocator, c_char, c_char, bool) =
        (0, CRelFileLocator::default(), 0, 0, false);
    // SAFETY: reads `Relation` metadata.
    unsafe { sift_r3_host_meta_rel_info(rel, &mut oid, &mut loc, &mut rk, &mut pers, &mut hs) };
    if rk == b'i' as c_char {
        let mut peek = CMetaPeek::default();
        // SAFETY: peeks block 0.
        check_status(unsafe { sift_r3_host_meta_peek_block0(rel, &mut peek, err) })?;
        return Ok(peek.major == SIFT_FORMAT2_MAJOR);
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    if rk == b'r' as c_char && unsafe { sift_r3_host_tbl_is_table(rel) } {
        let (maj, _) = resolve_version(rel, err)?;
        return Ok(maj == SIFT_FORMAT2_MAJOR);
    }
    Ok(false)
}

/// Fallible Rust core of `sift_maint_storage_failed`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_maint_storage_failed(
    rel: *mut c_void,
    ed: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match is_f2_storage(rel, err) {
        Ok(true) => {
            // SAFETY: notes failure inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_host_col_meta_note_failure(rel, ed, err) }
        }
        Ok(false) => SiftStatus::Ok,
        Err(st) => st,
    }
}

/// Fallible Rust core of `sift_maint_storage_step`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_maint_storage_step(
    rel: *mut c_void,
    claim: *const c_void,
    is_track_seal: bool,
    out_step: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let is_f2 = match is_f2_storage(rel, err) {
        Ok(v) => v,
        Err(st) => return st,
    };
    if is_track_seal && !is_f2 {
        // SAFETY: checks if F1 column index.
        if unsafe { sift_r3_host_col_is_index(rel) } {
            let mut peek = CMetaPeek::default();
            // SAFETY: peeks block 0.
            st_try!(unsafe { sift_r3_host_meta_peek_block0(rel, &mut peek, err) });
            if peek.major == SIFT_FORMAT_MAJOR {
                // SAFETY: executes F1 track step inside `SIFT_HOST_TRY`.
                return unsafe { sift_r3_host_col_f1_track_step(rel, out_step, err) };
            }
        }
        // SAFETY: `out_step` is writable; `0` == `SIFT_MSTEP_DONE`.
        unsafe { *out_step = 0 };
        return SiftStatus::Ok;
    }
    if !is_f2 {
        // SAFETY: reads relation name.
        let rname = unsafe { cstr_or_empty(sift_r3_host_rel_name(rel)) };
        let msg = format!(
            "\"{rname}\" is not an index of format major 2 or a sift_table of format major 2"
        );
        // SAFETY: returns error status.
        return unsafe { set_err(err, SiftStatus::ErrInvalidParam, &msg, None, None) };
    }
    // SAFETY: dispatches to `sift_f2_maint_step` inside `SIFT_HOST_TRY`.
    unsafe { sift_r3_host_f2_maint_step(rel, claim, out_step, err) }
}

/// Fallible Rust core of `sift_quar_meta_info`.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub(crate) unsafe extern "C" fn sift_rs_r3_quar_meta_info(
    index: *mut c_void,
    sqlerrcode: *mut i32,
    reason: *mut c_char,
    reason_len: usize,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut peek = CMetaPeek::default();
    // SAFETY: peeks block 0.
    st_try!(unsafe { sift_r3_host_meta_peek_block0(index, &mut peek, err) });
    if peek.major == SIFT_FORMAT2_MAJOR && (peek.flags & SIFT_META_QUARANTINED) != 0 {
        // SAFETY: queries F2 quarantine info inside `SIFT_HOST_TRY`.
        return unsafe {
            sift_r3_host_f2_quarantine_info(index, sqlerrcode, reason, reason_len, out_ok, err)
        };
    }
    // SAFETY: `out_ok` is writable.
    unsafe { *out_ok = false };
    SiftStatus::Ok
}
