use super::{INVALID_OID, cstr_or_empty, sift_r3_host_rel_name};
pub(crate) use crate::abi::consts::SIFT_FORMAT2_MAJOR;
use crate::abi::consts::SIFT_MAGIC;
pub use crate::abi::consts::{SIFT_FMT_BAD, SIFT_FMT_EMPTY, SIFT_FMT_KNOWN, SIFT_FMT_OTHER};
use crate::abi::consts::{SIFT_FORMAT_MAJOR, SIFT_META_QUARANTINED};
pub(crate) use crate::crt::host::io_meta::{
    sift_r3_host_api_am_is_derived, sift_r3_host_col_f1_track_step, sift_r3_host_col_is_index,
    sift_r3_host_col_meta_note_failure, sift_r3_host_f2_maint_step, sift_r3_host_f2_quarantine_info,
    sift_r3_host_meta_base_size, sift_r3_host_meta_format_version, sift_r3_host_meta_format_write_ceiling,
    sift_r3_host_meta_major_memo_slot, sift_r3_host_meta_module_version, sift_r3_host_meta_new_format_journal,
    sift_r3_host_meta_peek_block0, sift_r3_host_meta_rel_info, sift_r3_host_meta_test_create_f1,
    sift_r3_host_tbl_is_table,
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
            memo: [MajorMemo { relid: INVALID_OID, file: 0, major: 0, minor: 0 }; MAJOR_MEMO_N],
        }
    }
}
sift_pg_base::pg_backend_local! {
    static META_STATE: RefCell<MetaPeekState> = const { RefCell::new(MetaPeekState::new()) };
}
pub(crate) fn sift_rs_r3_meta_peek_page(
    is_new: bool,
    layout_ok: bool,
    page_type: u16,
    used: u32,
    data: &[u8],
) -> CMetaPeek {
    let mut peek = CMetaPeek { status: SIFT_FMT_BAD, ..Default::default() };
    let base_sz = sift_r3_host_meta_base_size();
    let min_len = (SIFT_F2_META_STATE_FLAGS_OFFSET + 4).max(base_sz as usize);
    if is_new || !layout_ok || page_type != SIFT_PT_META_SHORT || used < base_sz || data.len() < min_len {
        return peek;
    }
    let u32_at = |off: usize| u32::from_ne_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]);
    let u16_at = |off: usize| u16::from_ne_bytes([data[off], data[off + 1]]);
    let (magic, major, minor, f1_flags, f2_state_flags) =
        (u32_at(0), u16_at(4), u16_at(6), u32_at(20), u32_at(SIFT_F2_META_STATE_FLAGS_OFFSET));
    if magic != SIFT_MAGIC {
        peek.magic = magic;
        peek.used = used;
        return peek;
    }
    peek.major = major;
    peek.minor = minor;
    peek.status =
        if major == SIFT_FORMAT_MAJOR || major == SIFT_FORMAT2_MAJOR { SIFT_FMT_KNOWN } else { SIFT_FMT_OTHER };
    if major == SIFT_FORMAT_MAJOR {
        peek.flags = f1_flags & SIFT_META_QUARANTINED;
    } else if major == SIFT_FORMAT2_MAJOR && (f2_state_flags & SIFT_F2_META_PREFIX_QUARANTINED) != 0 {
        peek.flags = SIFT_META_QUARANTINED;
    }
    peek
}
pub fn sift_meta_inspect_compatible(peek: CMetaPeek, am: i32) -> bool {
    !sift_r3_host_api_am_is_derived(am) || peek.status != SIFT_FMT_KNOWN || peek.major == SIFT_FORMAT2_MAJOR
}
#[cfg(feature = "host-pg")]
#[repr(C)]
struct F1InspectOps {
    space: Option<unsafe extern "C-unwind" fn(*const u8, *mut u8)>,
    parts: Option<unsafe extern "C-unwind" fn(*mut u8, *mut HostRel)>,
    status: Option<unsafe extern "C-unwind" fn(*mut u8, *const u8, *const u8)>,
    maintain: Option<unsafe extern "C-unwind" fn(*const u8, *mut u8, bool)>,
    progress_total: Option<unsafe extern "C-unwind" fn(*mut HostRel, bool) -> i64>,
    quarantine_mark:
        Option<unsafe extern "C-unwind" fn(*mut HostRel, bool, core::ffi::c_int, *const core::ffi::c_char)>,
    quarantine_flags: Option<unsafe extern "C-unwind" fn(*mut HostRel) -> u32>,
    maintain_with_promote: bool,
    quarantine_on_write: bool,
    long_words: Option<unsafe extern "C-unwind" fn(*mut HostRel) -> bool>,
    l0_backlog_due: Option<unsafe extern "C-unwind" fn(*mut HostRel) -> bool>,
    format_note: [*const core::ffi::c_char; 6],
}
#[cfg(feature = "host-pg")]
unsafe impl Sync for F1InspectOps {}
#[cfg(feature = "host-pg")]
mod f1_inspect_cbs {
    use core::ffi::{c_char, c_int};
    use core::ptr;
    use sift_abi::HostRel;
    use sift_pg_base::pg::borrow::PgRef;
    unsafe fn cb(id: u32, p0: *mut u8, p1: *mut u8, p2: *mut u8, f: bool) -> i64 {
        unsafe {
            crate::f1::store::inspect_ops::sift_rs_f1_pg_cb(
                id,
                PgRef::from_raw(p0.cast()),
                PgRef::from_raw(p1.cast()),
                PgRef::from_raw(p2.cast()),
                0,
                f,
            )
        }
    }
    pub(super) unsafe extern "C-unwind" fn insp_sd(r: *const u8, s: *mut u8) {
        unsafe { cb(4, r.cast_mut(), s, ptr::null_mut(), false) };
    }
    pub(super) unsafe extern "C-unwind" fn insp_st(r: *const u8, s: *mut u8) {
        unsafe { cb(5, r.cast_mut(), s, ptr::null_mut(), false) };
    }
    pub(super) unsafe extern "C-unwind" fn insp_pc(row: *mut u8, rel: *mut HostRel) {
        unsafe { cb(6, row, rel.cast(), ptr::null_mut(), false) };
    }
    pub(super) unsafe extern "C-unwind" fn insp_pt(row: *mut u8, rel: *mut HostRel) {
        unsafe { cb(7, row, rel.cast(), ptr::null_mut(), false) };
    }
    pub(super) unsafe extern "C-unwind" fn insp_fl(row: *mut u8, r: *const u8, sp: *const u8) {
        unsafe { cb(8, row, r.cast_mut(), sp.cast_mut(), false) };
    }
    pub(super) unsafe extern "C-unwind" fn insp_md(r: *const u8, res: *mut u8, f: bool) {
        unsafe { cb(9, r.cast_mut(), res, ptr::null_mut(), f) };
    }
    pub(super) unsafe extern "C-unwind" fn insp_mt(r: *const u8, res: *mut u8, f: bool) {
        unsafe { cb(10, r.cast_mut(), res, ptr::null_mut(), f) };
    }
    pub(super) unsafe extern "C-unwind" fn insp_pr(idx: *mut HostRel, p: bool) -> i64 {
        unsafe { cb(11, idx.cast(), ptr::null_mut(), ptr::null_mut(), p) }
    }
    pub(super) unsafe extern "C-unwind" fn insp_qm(rel: *mut HostRel, al: bool, _c: c_int, _rsn: *const c_char) {
        unsafe { cb(12, rel.cast(), ptr::null_mut(), ptr::null_mut(), al) };
    }
    pub(super) unsafe extern "C-unwind" fn insp_qf(rel: *mut HostRel) -> u32 {
        unsafe { crate::f1::store::directory_exports::sift_store_meta_flags(rel.cast()) }
    }
    pub(super) unsafe extern "C-unwind" fn insp_lw(rel: *mut HostRel) -> bool {
        unsafe { cb(13, rel.cast(), ptr::null_mut(), ptr::null_mut(), false) != 0 }
    }
}
#[cfg(feature = "host-pg")]
static SIFT_DIRECTORY_INSPECT_OPS: F1InspectOps = F1InspectOps {
    space: Some(f1_inspect_cbs::insp_sd),
    parts: Some(f1_inspect_cbs::insp_pc),
    status: Some(f1_inspect_cbs::insp_fl),
    maintain: Some(f1_inspect_cbs::insp_md),
    progress_total: Some(f1_inspect_cbs::insp_pr),
    quarantine_mark: Some(f1_inspect_cbs::insp_qm),
    quarantine_flags: Some(f1_inspect_cbs::insp_qf),
    maintain_with_promote: false,
    quarantine_on_write: false,
    long_words: Some(f1_inspect_cbs::insp_lw),
    l0_backlog_due: None,
    format_note: [
        core::ptr::null(),
        c"Format 1.x (fully supported; optional REINDEX INDEX CONCURRENTLY upgrades to Format 2.0)".as_ptr(),
        core::ptr::null(),
        core::ptr::null(),
        core::ptr::null(),
        core::ptr::null(),
    ],
};
#[cfg(feature = "host-pg")]
static SIFT_F1_TABLE_INSPECT_OPS: F1InspectOps = F1InspectOps {
    space: Some(f1_inspect_cbs::insp_st),
    parts: Some(f1_inspect_cbs::insp_pt),
    status: Some(f1_inspect_cbs::insp_fl),
    maintain: Some(f1_inspect_cbs::insp_mt),
    progress_total: Some(f1_inspect_cbs::insp_pr),
    quarantine_mark: None,
    quarantine_flags: None,
    maintain_with_promote: false,
    quarantine_on_write: false,
    long_words: None,
    l0_backlog_due: None,
    format_note: [
        core::ptr::null(),
        core::ptr::null(),
        c"Format 1.x (fully supported; optional SELECT * FROM sift.upgrade_table(...) upgrades to Format 2.0)".as_ptr(),
        core::ptr::null(),
        core::ptr::null(),
        core::ptr::null(),
    ],
};
pub extern "C" fn sift_meta_inspect_ops(peek: CMetaPeek, table: bool) -> *const c_void {
    use crate::crt::host::pg_syms::sift_f2_inspect_ops;
    if peek.major == SIFT_FORMAT2_MAJOR {
        (&raw const sift_f2_inspect_ops).cast()
    } else if peek.major == SIFT_FORMAT_MAJOR {
        #[cfg(feature = "host-pg")]
        {
            if table {
                (&raw const SIFT_F1_TABLE_INSPECT_OPS).cast()
            } else {
                (&raw const SIFT_DIRECTORY_INSPECT_OPS).cast()
            }
        }
        #[cfg(not(feature = "host-pg"))]
        {
            let _ = table;
            core::ptr::null()
        }
    } else {
        core::ptr::null()
    }
}
pub extern "C" fn sift_meta_quarantine_ops(peek: CMetaPeek) -> *const c_void {
    if peek.status == SIFT_FMT_KNOWN { sift_meta_inspect_ops(peek, false) } else { core::ptr::null() }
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
        if s.override_depth > 0 { Some(s.override_stack[s.override_depth - 1]) } else { None }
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
    let info = sift_r3_host_meta_rel_info(unsafe { &*rel });
    META_STATE.with(|cell| {
        let mut s = cell.borrow_mut();
        for m in &mut s.memo {
            if m.relid == info.oid && m.file == info.loc.rel_number {
                m.relid = INVALID_OID;
            }
        }
    });
}
pub(crate) fn remember_version(relid: u32, file: u32, peek: CMetaPeek) {
    if peek.status == SIFT_FMT_KNOWN {
        let slot = sift_r3_host_meta_major_memo_slot() % MAJOR_MEMO_N;
        META_STATE.with(|cell| {
            cell.borrow_mut().memo[slot] = MajorMemo { relid, file, major: peek.major, minor: peek.minor };
        });
    }
}
pub(crate) fn resolve_version(rel: &HostRel) -> Result<(u16, u16), SiftError> {
    let info = sift_r3_host_meta_rel_info(rel);
    let hit = META_STATE.with(|cell| {
        cell.borrow()
            .memo
            .iter()
            .find_map(|m| (m.relid == info.oid && m.file == info.loc.rel_number).then_some((m.major, m.minor)))
    });
    if let Some(pair) = hit {
        return Ok(pair);
    }
    let peek = sift_r3_host_meta_peek_block0(rel)?;
    match peek.status {
        SIFT_FMT_EMPTY => {
            let major = if info.rk != b'i' as c_char && info.has_storage && info.pers != b't' as c_char {
                SIFT_FORMAT_MAJOR
            } else {
                sift_new_relation_format_major()
            };
            let minor = if major == SIFT_FORMAT2_MAJOR { sift_new_relation_format_minor() } else { 0 };
            Ok((major, minor))
        }
        SIFT_FMT_KNOWN => Ok((peek.major, peek.minor)),
        SIFT_FMT_OTHER => {
            let (rname, ver) = unsafe {
                (
                    cstr_or_empty(sift_r3_host_rel_name(rel.as_ptr())),
                    sift_r3_host_meta_module_version().to_string_lossy(),
                )
            };
            let msg = format!(
                "sift index \"{rname}\" has format major {}, which this build (pg_sift {ver}) does not read",
                peek.major
            );
            Err(SiftError::unsupported(msg, "Install the pg_sift release that wrote the index, or REINDEX it."))
        }
        _ => {
            let msg = if peek.used != 0 {
                format!("Bad metapage (magic 0x{:08x}, {} bytes).", peek.magic, peek.used)
            } else {
                "Block 0 is not a metapage.".to_owned()
            };
            Err(SiftError::corrupt_index(msg))
        }
    }
}
pub unsafe fn sift_rs_r3_meta_resolve_major(
    rel: *mut HostRel,
    out_major: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::crt::host::write_out_res(out_major.as_mut(), &mut *err, resolve_version(&*rel).map(|(m, _)| m)) }
}
pub unsafe fn sift_rs_r3_meta_resolve_minor(
    rel: *mut HostRel,
    out_minor: *mut u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { crate::crt::host::write_out_res(out_minor.as_mut(), &mut *err, resolve_version(&*rel).map(|(_, m)| m)) }
}
fn is_f2_storage(rel: &HostRel) -> Result<bool, SiftError> {
    let info = sift_r3_host_meta_rel_info(rel);
    if info.rk == b'i' as c_char {
        return Ok(sift_r3_host_meta_peek_block0(rel)?.major == SIFT_FORMAT2_MAJOR);
    }
    if info.rk == b'r' as c_char && sift_r3_host_tbl_is_table(rel) {
        return Ok(resolve_version(rel)?.0 == SIFT_FORMAT2_MAJOR);
    }
    Ok(false)
}
pub(crate) fn sift_rs_r3_maint_storage_failed(rel: &HostRel, ed: &sift_abi::PgErrorData) -> Result<(), SiftError> {
    if is_f2_storage(rel)? {
        sift_r3_host_col_meta_note_failure(rel, ed)?;
    }
    Ok(())
}
pub(crate) fn sift_rs_r3_maint_storage_step(
    rel: &HostRel,
    claim: &sift_abi::handles::SiftMaintClaim,
    is_track_seal: bool,
) -> Result<i32, SiftError> {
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
    unsafe {
        if !is_f2 {
            let rname = cstr_or_empty(sift_r3_host_rel_name(rel.as_ptr()));
            let msg = format!("\"{rname}\" is not an index of format major 2 or a sift_table of format major 2");
            return Err(SiftError::invalid(msg));
        }
        sift_r3_host_f2_maint_step(rel, claim)
    }
}
pub(crate) fn sift_rs_r3_quar_meta_info(
    index: &HostRel,
    sqlerrcode: &mut i32,
    reason: &mut [c_char],
) -> Result<bool, SiftError> {
    let peek = sift_r3_host_meta_peek_block0(index)?;
    if peek.major == SIFT_FORMAT2_MAJOR && (peek.flags & SIFT_META_QUARANTINED) != 0 {
        return sift_r3_host_f2_quarantine_info(index, sqlerrcode, reason);
    }
    Ok(false)
}
