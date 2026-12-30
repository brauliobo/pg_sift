use super::{INVALID_OID, cstr_or_empty, sift_r3_host_rel_name};
pub(crate) use crate::abi::consts::SIFT_FORMAT2_MAJOR;
use crate::abi::consts::SIFT_MAGIC;
pub use crate::abi::consts::{SIFT_FMT_BAD, SIFT_FMT_EMPTY, SIFT_FMT_KNOWN, SIFT_FMT_OTHER};
use crate::abi::consts::{SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED};
pub(crate) use crate::crt::host::io_meta::{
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
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
const SIFT_PT_META_SHORT: u16 = 1;
const SIFT_F2_META_STATE_FLAGS_OFFSET: usize = 36;
use crate::abi::consts::SIFT_F2_META_PREFIX_QUARANTINED;
const SIFT_NEW_FORMAT_DEPTH: usize = 4;
const MAJOR_MEMO_N: usize = 16;
pub use sift_pg_base::abi::engine::CMetaPeek;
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
sift_pg_base::pg_backend_local! {
    static META_STATE: RefCell<MetaPeekState> = const { RefCell::new(MetaPeekState::new()) };
}
pub(crate) unsafe fn sift_rs_r3_meta_peek_page(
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
    let base_sz = sift_r3_host_meta_base_size();
    if is_new || !layout_ok || page_type != SIFT_PT_META_SHORT || used < base_sz || data.is_null() {
        return peek;
    }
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
pub fn sift_meta_inspect_compatible(peek: CMetaPeek, am: i32) -> bool {
    !sift_r3_host_api_am_is_derived(am)
        || peek.status != SIFT_FMT_KNOWN
        || peek.major == SIFT_FORMAT2_MAJOR
}
pub extern "C" fn sift_meta_inspect_ops(peek: CMetaPeek, table: bool) -> *const c_void {
    let (f2, f1_tbl, f1_dir) = unsafe { sift_r3_host_meta_inspect_ops_ptrs() };
    if peek.major == SIFT_FORMAT2_MAJOR {
        f2.cast()
    } else if peek.major == SIFT_FORMAT_MAJOR {
        if table { f1_tbl.cast() } else { f1_dir.cast() }
    } else {
        core::ptr::null()
    }
}
pub extern "C" fn sift_meta_quarantine_ops(peek: CMetaPeek) -> *const c_void {
    if peek.status == SIFT_FMT_KNOWN {
        sift_meta_inspect_ops(peek, false)
    } else {
        core::ptr::null()
    }
}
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
pub extern "C" fn sift_tbl_pop_new_format() {
    META_STATE.with(|cell| {
        let mut s = cell.borrow_mut();
        if s.override_depth > 0 {
            s.override_depth -= 1;
        }
    });
}
pub fn sift_new_relation_format_major() -> u16 {
    if sift_r3_host_meta_new_format_journal() {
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
    if sift_r3_host_meta_test_create_f1() {
        return SIFT_FORMAT_MAJOR;
    }
    SIFT_FORMAT2_MAJOR
}
pub extern "C" fn sift_new_relation_format_minor() -> u16 {
    sift_r3_host_meta_format_version().min(sift_r3_host_meta_format_write_ceiling()) as u16
}
pub unsafe extern "C" fn sift_meta_memo_inval(rel: *mut HostRel) {
    let info = unsafe { sift_r3_host_meta_rel_info(rel) };
    META_STATE.with(|cell| {
        let mut s = cell.borrow_mut();
        for m in &mut s.memo {
            if m.relid == info.oid && m.file == info.loc.rel_number {
                m.relid = INVALID_OID;
            }
        }
    });
}
pub(crate) fn resolve_version(rel: *mut HostRel) -> Result<(u16, u16), SiftError> {
    unsafe {
        let info = sift_r3_host_meta_rel_info(rel);
        let hit = META_STATE.with(|cell| {
            cell.borrow().memo.iter().find_map(|m| {
                (m.relid == info.oid && m.file == info.loc.rel_number).then_some((m.major, m.minor))
            })
        });
        if let Some(pair) = hit {
            return Ok(pair);
        }
        let peek = sift_r3_host_meta_peek_block0(rel)?;
        match peek.status {
            SIFT_FMT_EMPTY => {
                let major =
                    if info.rk != b'i' as c_char && info.has_storage && info.pers != b't' as c_char
                    {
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
                let slot = sift_r3_host_meta_major_memo_slot() % MAJOR_MEMO_N;
                META_STATE.with(|cell| {
                    let mut s = cell.borrow_mut();
                    s.memo[slot] = MajorMemo {
                        relid: info.oid,
                        file: info.loc.rel_number,
                        major: peek.major,
                        minor: peek.minor,
                    };
                });
                Ok((peek.major, peek.minor))
            }
            SIFT_FMT_OTHER => {
                let (rname, ver) = (
                    cstr_or_empty(sift_r3_host_rel_name(rel)),
                    cstr_or_empty(sift_r3_host_meta_module_version()),
                );
                let msg = format!(
                    "sift index \"{rname}\" has format major {}, which this build (pg_sift {ver}) does not read",
                    peek.major
                );
                Err(SiftError::unsupported(
                    msg,
                    "Install the pg_sift release that wrote the index, or REINDEX it.",
                ))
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
                Err(SiftError::corrupt_index(msg))
            }
        }
    }
}
pub unsafe fn sift_rs_r3_meta_resolve_major(
    rel: *mut HostRel,
    out_major: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::crt::host::write_out_res(out_major, err, resolve_version(rel).map(|(m, _)| m)) }
}
pub unsafe fn sift_rs_r3_meta_resolve_minor(
    rel: *mut HostRel,
    out_minor: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::crt::host::write_out_res(out_minor, err, resolve_version(rel).map(|(_, m)| m)) }
}
fn is_f2_storage(rel: *mut HostRel) -> Result<bool, SiftError> {
    let info = unsafe { sift_r3_host_meta_rel_info(rel) };
    if info.rk == b'i' as c_char {
        return Ok(unsafe { sift_r3_host_meta_peek_block0(rel)? }.major == SIFT_FORMAT2_MAJOR);
    }
    if info.rk == b'r' as c_char && unsafe { sift_r3_host_tbl_is_table(rel) } {
        return Ok(resolve_version(rel)?.0 == SIFT_FORMAT2_MAJOR);
    }
    Ok(false)
}
pub(crate) unsafe fn sift_rs_r3_maint_storage_failed(
    rel: *mut HostRel,
    ed: *const c_void,
) -> Result<(), SiftError> {
    if is_f2_storage(rel)? {
        unsafe { sift_r3_host_col_meta_note_failure(rel, ed.cast())? };
    }
    Ok(())
}
pub(crate) unsafe fn sift_rs_r3_maint_storage_step(
    rel: *mut HostRel,
    claim: *const c_void,
    is_track_seal: bool,
) -> Result<i32, SiftError> {
    unsafe {
        let is_f2 = is_f2_storage(rel)?;
        if is_track_seal && !is_f2 {
            if sift_r3_host_col_is_index(rel) {
                let peek = sift_r3_host_meta_peek_block0(rel)?;
                if peek.major == SIFT_FORMAT_MAJOR {
                    return sift_r3_host_col_f1_track_step(rel);
                }
            }
            return Ok(0);
        }
        if !is_f2 {
            let rname = cstr_or_empty(sift_r3_host_rel_name(rel));
            let msg = format!(
                "\"{rname}\" is not an index of format major 2 or a sift_table of format major 2"
            );
            return Err(SiftError::invalid(msg));
        }
        sift_r3_host_f2_maint_step(rel, claim.cast())
    }
}
pub(crate) unsafe fn sift_rs_r3_quar_meta_info(
    index: *mut HostRel,
    sqlerrcode: *mut i32,
    reason: *mut c_char,
    reason_len: usize,
) -> Result<bool, SiftError> {
    unsafe {
        let peek = sift_r3_host_meta_peek_block0(index)?;
        if peek.major == SIFT_FORMAT2_MAJOR && (peek.flags & SIFT_META_QUARANTINED) != 0 {
            return sift_r3_host_f2_quarantine_info(index, sqlerrcode, reason, reason_len);
        }
        Ok(false)
    }
}
