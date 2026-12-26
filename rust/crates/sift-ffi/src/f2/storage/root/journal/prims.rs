//! Shared C-ABI structs and thin PG leaf imports for `f2_journal_ffi`.

use core::ffi::{CStr, c_char, c_int, c_void};

pub use sift_abi::format::SIFT_F2_FMT_2_1;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::journal::SiftKeyJrnlHeader;
use sift_f2_wire::key_journal::Edit;

use crate::f2d_storage_ffi::abi::CRelFileLocator;
use crate::f2d_storage_ffi::err_from_buf;
pub(crate) use crate::f2d_storage_ffi::f2_journal_ffi::host_ops::{
    sift_f2s3_jrnl_added_extract_try, sift_f2s3_jrnl_check_drop_nn_try,
    sift_f2s3_jrnl_consumer_key_try, sift_f2s3_jrnl_discover_specs_try,
    sift_f2s3_jrnl_ended_keys_try, sift_f2s3_jrnl_heap_fetch_map_try, sift_f2s3_jrnl_ident_ops_try,
    sift_f2s3_jrnl_shm_lookup, sift_f2s3_jrnl_shm_publish, sift_f2s3_jrnl_sole_unique_cands_try,
    sift_f2s3_jrnl_tuple_map_hash_try,
};
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use sift_host::SiftError;

pub const SIFT_KJ_SLOTS: usize = 16;
pub const SIFT_KJ_HDR_EMPTY: u32 = 1 << 0;
pub const SIFT_KJ_AGE_MAX: u32 = 1 << 30;
pub const SIFT_KJ_VERSION_LEGACY: u16 = 1;
pub const SIFT_KJ_VERSION_V2: u16 = 2;

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CONN_NO_JOURNAL;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CONN_OK;
pub const SIFT_CONN_NOT_COMPLETE: c_int = 2;
pub const SIFT_CONN_LINEAGE: c_int = 3;
pub const SIFT_CONN_TRIMMED: c_int = 4;
pub const SIFT_CONN_SNAPSHOT: c_int = 5;
pub const SIFT_CONN_AGED: c_int = 7;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CONN_OVERFLOW;

pub const SIFT_JID_OK: c_int = 0;
pub const SIFT_JID_NONE: c_int = 1;
pub const SIFT_JID_NOT_INTEGER: c_int = 2;
pub const SIFT_JID_AMBIGUOUS: c_int = 3;
pub const SIFT_JID_CONFLICT: c_int = 4;

pub const SIFT_KJ_CHG: u32 = 1;
pub const SIFT_KJ_ADD: u32 = 2;
pub const SIFT_KJ_INS: u32 = 3;
pub const SIFT_KJ_MAP: u32 = 4;
pub const SIFT_KJ_MAP_COV: u32 = 5;
#[allow(unused_imports)]
pub use crate::f2::consts::SIFT_KJ_MULTI_SPEC;

pub const SIFT_KJ_OP_INSERT: u8 = 1;
pub const SIFT_KJ_OP_UPDATE: u8 = 2;
pub const SIFT_KJ_OP_DELETE: u8 = 3;

pub const SIFT_KJ_DOM_ENTITY: u8 = 1;
pub const SIFT_KJ_DOM_MAPPING: u8 = 2;
pub const SIFT_KJ_DOM_UNKEYED: u8 = 3;

pub const SIFT_KJ_FL_BEFORE: u16 = 1 << 0;
pub const SIFT_KJ_FL_AFTER: u16 = 1 << 1;
pub const SIFT_KJ_FL_COMPLETE: u16 = 1 << 2;

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CConnStamp {
    pub lineage: u64,
    pub xmin: u32,
    pub reserved: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CConnKeys {
    pub keys: *mut i64,
    pub kept: *mut bool,
    pub added: *mut bool,
    pub n: u32,
    pub cap: u32,
    pub nkept: u64,
}

impl Default for CConnKeys {
    fn default() -> Self {
        Self {
            keys: core::ptr::null_mut(),
            kept: core::ptr::null_mut(),
            added: core::ptr::null_mut(),
            n: 0,
            cap: 0,
            nkept: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJournalDirty {
    pub ok: bool,
    pub unchanged: bool,
    pub has_unkeyed_add: bool,
    pub map_exact: bool,
    pub keys: CConnKeys,
    pub map_hashes: CConnKeys,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJournalIdentity {
    pub status: c_int,
    pub attnum: i16,
    pub unique_oid: u32,
    pub bound_attnum: i16,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJrnlXactInfo {
    pub cur_xid: u32,
    pub cur_subid: u32,
    pub top_xid: u32,
    pub next_xid: u32,
    pub latest_xmin: u32,
    pub in_recovery: bool,
    pub is_serializable: bool,
    pub is_par_worker: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJrnlSnapInfo {
    pub xmin: u32,
    pub is_mvcc: bool,
    pub baseline_in_snap: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJrnlRelMeta {
    pub relid: u32,
    pub locator: CRelFileLocator,
    pub nblocks: u32,
    pub quarantined: bool,
    pub skip_write: bool,
    pub track_on: bool,
    pub after_trig_pending: bool,
    pub minor: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CJrnlColRelCache {
    pub known: bool,
    pub lineage: u64,
    pub key_att: i16,
    pub hint_lineage: u64,
    pub full_mask: u16,
}

#[inline]
pub const fn xid_is_normal(xid: u32) -> bool {
    xid >= 3
}

#[inline]
pub const fn xid_precedes(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[inline]
pub const fn kj_hdr_key_att(flags: u32) -> i16 {
    ((flags >> 16) & 0x7FFF) as i16
}

#[inline]
pub const fn kj_hdr_key_flags(att: i16) -> u32 {
    if att > 0 {
        ((att as u32) & 0x7FFF) << 16
    } else {
        0
    }
}

#[inline]
pub const fn kj_make_kind(base: u32, tag: u32) -> u32 {
    (base & 0x3) | ((tag & 0x3FFF_FFFF) << 2)
}

#[inline]
pub const fn journal_attr_bit(att: i16) -> u64 {
    if att > 0 && att <= 64 {
        1u64 << ((att - 1) as u32)
    } else {
        u64::MAX
    }
}

#[inline]
pub const fn age_horizon_from(next_xid: u32) -> u32 {
    let h = next_xid.wrapping_sub(SIFT_KJ_AGE_MAX);
    if xid_is_normal(h) { h } else { u32::MAX }
}

pub unsafe fn rel_or_att_name(rel: *mut c_void, att: i16) -> Result<String, SiftError> {
    let mut buf = [0u8; 128];
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_f2s3_jrnl_attname_try` uses `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_f2s3_jrnl_attname_try(
            rel,
            att,
            buf.as_mut_ptr().cast::<c_char>(),
            buf.len(),
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    // SAFETY: NUL-terminated by `strlcpy`.
    Ok(unsafe { CStr::from_ptr(buf.as_ptr().cast::<c_char>()) }
        .to_string_lossy()
        .into_owned())
}

pub type EditFn = unsafe extern "C" fn(*mut c_void, *const Edit);

pub unsafe fn sift_f2s3_jrnl_visit(tag: c_int, count: u32) {
    let mut c = F2rCall::new();
    c.i[0] = i64::from(tag);
    c.u[0] = u64::from(count);
    unsafe { c.jt_void(40) };
}

pub unsafe fn sift_f2s3_jrnl_test_add(tag: c_int, delta: u64) {
    crate::f2d_storage_ffi::f2_journal_ffi::host_ops::jrnl_test_add_rs(tag, delta);
}

fn jrnl_slot_valid(page: &[u8; sift_f2_wire::page::BLCKSZ], used: usize) -> bool {
    use sift_f2_manifest::journal::{
        SIFT_KJ_CLEAN, SIFT_KJ_EDIT_SIZE, SIFT_KJ_PAGE_HDR_SIZE, SIFT_KJ_REC_SIZE, SIFT_KJ_SUMMARY,
        SIFT_KJ_SUMMARY_SIZE, SIFT_KJ_VER_MASK, SIFT_KJ_VERSION_LEGACY, SIFT_KJ_VERSION_V2,
        SiftKeyJrnlPageHdr,
    };
    let payload = &page[sift_f2_wire::page::SIFT_PAGE_DATA_OFFSET..];
    let jp = unsafe { &*payload.as_ptr().cast::<SiftKeyJrnlPageHdr>() };
    let ver = jp.version & SIFT_KJ_VER_MASK;
    let has = (jp.version & SIFT_KJ_SUMMARY) != 0;
    let rsz = if ver == SIFT_KJ_VERSION_V2 {
        SIFT_KJ_EDIT_SIZE
    } else {
        SIFT_KJ_REC_SIZE
    };
    let end = SIFT_KJ_PAGE_HDR_SIZE
        + (jp.nrec as usize) * rsz
        + if has { SIFT_KJ_SUMMARY_SIZE } else { 0 };
    (ver == SIFT_KJ_VERSION_LEGACY || ver == SIFT_KJ_VERSION_V2)
        && end <= sift_abi::format::SIFT_PAGE_PAYLOAD
        && end == used
        && (has || (jp.version & SIFT_KJ_CLEAN) == 0)
}

pub unsafe fn sift_f2s3_jrnl_lock_page_try(
    index: *mut c_void,
    blk: u32,
    exclusive: bool,
    buf_out: *mut c_int,
    payload_out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2_fsm_manifest_ffi::pg_io::{
        BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, PgBuf, sift_f2_pg_page_expect_try,
    };
    use sift_f2_manifest::journal::{
        SIFT_KJ_HEADER_SIZE, SIFT_KJ_MAGIC, SIFT_KJ_SLOTS as KJ_SLOTS, SIFT_KJ_VER_MASK,
        SIFT_KJ_VERSION_LEGACY, SIFT_KJ_VERSION_V2,
    };
    use sift_f2_wire::page::{BLCKSZ, PageReader, SIFT_PAGE_DATA_OFFSET, SiftPageType};
    unsafe {
        crate::guard::run_ffi(err, || {
            let mode = if exclusive {
                BUFFER_LOCK_EXCLUSIVE
            } else {
                BUFFER_LOCK_SHARE
            };
            let pbuf = PgBuf::read(index, blk, mode)?;
            crate::guard::host_try(|eb| {
                sift_f2_pg_page_expect_try(
                    index,
                    pbuf.page.cast_const(),
                    blk,
                    SiftPageType::KeyJrnl as u16,
                    1,
                    0,
                    eb,
                )
            })?;
            let page = &*pbuf.page.cast::<[u8; BLCKSZ]>();
            let pv = PageReader::open(page)?;
            let h = &*page[SIFT_PAGE_DATA_OFFSET..]
                .as_ptr()
                .cast::<SiftKeyJrnlHeader>();
            let ver = h.version & SIFT_KJ_VER_MASK;
            if h.magic != SIFT_KJ_MAGIC
                || (ver != SIFT_KJ_VERSION_LEGACY && ver != SIFT_KJ_VERSION_V2)
                || !pv.sum_ok()
            {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {blk}: the key journal page is damaged."),
                    detail: String::new(),
                });
            }
            let used = pv.payload().len();
            if !((h.nslots as usize) == KJ_SLOTS && used == SIFT_KJ_HEADER_SIZE)
                && !jrnl_slot_valid(page, used)
            {
                return Err(SiftError::CorruptIndex {
                    msg: format!("Block {blk}: invalid key journal slot length."),
                    detail: String::new(),
                });
            }
            *payload_out = pbuf.page.add(SIFT_PAGE_DATA_OFFSET);
            *buf_out = pbuf.into_raw();
            Ok(())
        })
    }
}

pub unsafe fn sift_f2s3_jrnl_unlock_buf(buf: c_int) {
    unsafe { crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_buf_unlock_release(buf) };
}

#[inline]
const fn later_xid(a: u32, b: u32) -> u32 {
    if !xid_is_normal(a) {
        b
    } else if !xid_is_normal(b) {
        a
    } else if xid_precedes(a, b) {
        b
    } else {
        a
    }
}

unsafe fn jrnl_write_page_inner(
    index: *mut c_void,
    buf: c_int,
    payload: *const u8,
    len: usize,
    is_hdr: bool,
    inval: bool,
    upgrade_v2: bool,
) -> Result<(), SiftError> {
    use crate::f2_fsm_manifest_ffi::pg_io::{PgXlog, sift_f2_pg_rel_locator};
    use sift_f2_wire::page::{BLCKSZ, PageWriter, SIFT_PAGE_DATA_OFFSET};
    let mut x = PgXlog::start(index, sift_abi::pg::INVALID_BUFFER)?;
    let pg = x.register_borrowed(buf, 0)?;
    unsafe {
        core::ptr::copy_nonoverlapping(payload, pg.add(SIFT_PAGE_DATA_OFFSET), len);
        let mut pw = PageWriter::from_existing(&mut *pg.cast::<[u8; BLCKSZ]>())?;
        pw.set_used(if is_hdr {
            core::mem::size_of::<SiftKeyJrnlHeader>()
        } else {
            len
        })?;
        let _ = pw.seal();
        if !is_hdr || inval {
            crate::f2d_storage_ffi::f2_journal_ffi::host_ops::sift_f2s3_jrnl_shm_inval_rs(
                sift_f2_pg_rel_locator(index).cast(),
            );
        }
    }
    x.finish()?;
    if upgrade_v2 {
        crate::guard::host_try(|eb| unsafe {
            crate::f2d_storage_ffi::f2_root_rel_ffi::prims::sift_f2s3_meta_upgrade_apply_try(
                index,
                sift_f2_wire::caps::SIFT_F2_FMT_2_3,
                sift_f2_wire::caps::SIFT_F23_LOOKUP_JOURNAL_V2,
                eb,
            )
        })?;
    }
    Ok(())
}

pub unsafe fn sift_f2s3_jrnl_store_page_try(
    index: *mut c_void,
    buf: c_int,
    payload: *const u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            jrnl_write_page_inner(index, buf, payload, len, false, false, false)
        })
    }
}

pub unsafe fn sift_f2s3_jrnl_create_pages_try(
    index: *mut c_void,
    h: *mut SiftKeyJrnlHeader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2_fsm_manifest_ffi::core_io_ops::sift_rs_f2_meta_seal;
    use crate::f2_fsm_manifest_ffi::fsm_rt_release::{
        alloc_meta_page_top_inner, sift_fsm_release_unpublished_blocks_quiet,
    };
    use crate::f2_fsm_manifest_ffi::journal_pack_ffi::sift_f2_journal_init_page;
    use crate::f2_fsm_manifest_ffi::pg_io::{
        BUFFER_LOCK_EXCLUSIVE, PgBuf, PgXlog, sift_f2_pg_newlog_write_try,
    };
    use sift_f2_manifest::wire::SiftColMetaPageData;
    use sift_f2_wire::caps::{SIFT_F2_FMT_2_3, SIFT_F23_LOOKUP_JOURNAL_V2};
    use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};
    unsafe {
        crate::guard::run_ffi(err, || {
            let mut pages = [0u32; 1 + SIFT_KJ_SLOTS];
            let mut nalloc: c_int = 0;
            let mut published = false;
            let res: Result<(), SiftError> = (|| {
                for p in &mut pages {
                    *p = alloc_meta_page_top_inner(index)?;
                    nalloc += 1;
                }
                (*h).slot_blk.copy_from_slice(&pages[1..]);
                let mut imgs = vec![0u8; pages.len() * BLCKSZ];
                for i in 0..pages.len() {
                    sift_f2_journal_init_page(imgs.as_mut_ptr().add(i * BLCKSZ), h, i == 0);
                }
                crate::guard::host_try(|eb| {
                    sift_f2_pg_newlog_write_try(
                        index,
                        pages.as_ptr(),
                        imgs.as_ptr(),
                        pages.len() as c_int,
                        eb,
                    )
                })?;
                let mut x = PgXlog::start(index, sift_abi::pg::INVALID_BUFFER)?;
                let b0 = PgBuf::lock_meta(index, BUFFER_LOCK_EXCLUSIVE)?;
                let p0 = x.register_owned(b0, 0)?;
                let m = &mut *p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
                m.jrnl_blk = pages[0];
                if (*h).version == SIFT_KJ_VERSION_V2 {
                    m.common.format_minor = m.common.format_minor.max(SIFT_F2_FMT_2_3);
                    m.common.compat_flags |= SIFT_F23_LOOKUP_JOURNAL_V2;
                }
                sift_rs_f2_meta_seal(p0, m.common.struct_size as usize);
                #[cfg(feature = "testing")]
                {
                    let mut fc = F2rCall::new();
                    crate::guard::host_try(|eb| fc.jt(47, eb))?;
                }
                x.finish()?;
                published = true;
                Ok(())
            })();
            if !published && nalloc > 0 {
                sift_fsm_release_unpublished_blocks_quiet(index, pages.as_ptr(), &mut nalloc);
            }
            res
        })
    }
}

unsafe fn jrnl_meta_blk(index: *mut c_void, err: *mut SiftErrBuf) -> Result<u32, SiftStatus> {
    let mut m = sift_f2_manifest::wire::SiftColMetaPageData::default();
    let st = unsafe {
        crate::f2d_storage_ffi::f2_root_rel_ffi::prims::sift_f2s3_meta_read_direct_try(
            index, &mut m, err,
        )
    };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    Ok(m.jrnl_blk)
}

pub unsafe fn sift_f2s3_jrnl_write_hdr_try(
    index: *mut c_void,
    h: *const SiftKeyJrnlHeader,
    is_v2: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let blk = match unsafe { jrnl_meta_blk(index, err) } {
        Ok(b) => b,
        Err(st) => return st,
    };
    let mut buf = 0;
    let mut pay = core::ptr::null();
    let st = unsafe { sift_f2s3_jrnl_lock_page_try(index, blk, true, &mut buf, &mut pay, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    unsafe {
        crate::guard::run_ffi(err, || {
            jrnl_write_page_inner(
                index,
                buf,
                h.cast(),
                core::mem::size_of::<SiftKeyJrnlHeader>(),
                true,
                false,
                is_v2,
            )
        })
    }
}

unsafe fn jrnl_edit_hdr_try(
    index: *mut c_void,
    err: *mut SiftErrBuf,
    edit: impl FnOnce(&mut SiftKeyJrnlHeader) -> bool,
) -> SiftStatus {
    let blk = match unsafe { jrnl_meta_blk(index, err) } {
        Ok(b) => b,
        Err(st) => return st,
    };
    let mut buf = 0;
    let mut pay = core::ptr::null();
    let st = unsafe { sift_f2s3_jrnl_lock_page_try(index, blk, true, &mut buf, &mut pay, err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut hdr = unsafe { *pay.cast::<SiftKeyJrnlHeader>() };
    if edit(&mut hdr) {
        unsafe {
            crate::guard::run_ffi(err, || {
                jrnl_write_page_inner(
                    index,
                    buf,
                    (&raw const hdr).cast(),
                    core::mem::size_of::<SiftKeyJrnlHeader>(),
                    true,
                    true,
                    false,
                )
            })
        }
    } else {
        unsafe { sift_f2s3_jrnl_unlock_buf(buf) };
        SiftStatus::Ok
    }
}

pub unsafe fn sift_f2s3_jrnl_raise_trim_try(
    index: *mut c_void,
    trim: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        jrnl_edit_hdr_try(index, err, |hdr| {
            if xid_is_normal(trim) {
                hdr.trim = later_xid(hdr.trim, trim);
            } else {
                hdr.flags &= !SIFT_KJ_HDR_EMPTY;
            }
            true
        })
    }
}

pub unsafe fn sift_f2s3_jrnl_restore_empty_try(
    index: *mut c_void,
    lineage: u64,
    max_trim: u32,
    restored_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *restored_out = false };
    let mut changed = false;
    let st = unsafe {
        jrnl_edit_hdr_try(index, err, |hdr| {
            if hdr.lineage == lineage && (hdr.flags & SIFT_KJ_HDR_EMPTY) == 0 {
                hdr.trim = later_xid(hdr.trim, max_trim);
                hdr.flags |= SIFT_KJ_HDR_EMPTY;
                changed = true;
                true
            } else {
                false
            }
        })
    };
    if st == SiftStatus::Ok && changed {
        unsafe { *restored_out = true };
    }
    st
}

pub unsafe fn sift_f2s3_jrnl_xid_info_try(
    need_cur: bool,
    need_top: bool,
    need_latest: bool,
    out: *mut CJrnlXactInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.b[0] = need_cur;
    c.b[1] = need_top;
    c.b[2] = need_latest;
    let st = unsafe { c.jt(51, err) };
    unsafe {
        *out = CJrnlXactInfo {
            cur_xid: c.u[0] as u32,
            cur_subid: c.u[1] as u32,
            top_xid: c.u[2] as u32,
            next_xid: c.u[3] as u32,
            latest_xmin: c.u[4] as u32,
            in_recovery: c.b[0],
            is_serializable: c.b[1],
            is_par_worker: c.b[2],
        };
    }
    st
}

pub unsafe fn sift_f2s3_jrnl_xid_status_try(
    xid: u32,
    aborted_out: *mut bool,
    committed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.u[0] = u64::from(xid);
    let st = unsafe { c.jt(52, err) };
    if !aborted_out.is_null() {
        unsafe { *aborted_out = c.b[0] };
    }
    if !committed_out.is_null() {
        unsafe { *committed_out = c.b[1] };
    }
    st
}

pub unsafe fn sift_f2s3_jrnl_snap_info_try(
    snap: *mut c_void,
    baseline_xid: u32,
    out: *mut CJrnlSnapInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = snap;
    c.u[0] = u64::from(baseline_xid);
    let st = unsafe { c.jt(53, err) };
    unsafe {
        *out = CJrnlSnapInfo {
            xmin: c.u[1] as u32,
            is_mvcc: c.b[0],
            baseline_in_snap: c.b[1],
        };
    }
    st
}

pub unsafe fn sift_f2s3_jrnl_rel_meta_try(
    heap: *mut c_void,
    index: *mut c_void,
    need_minor: bool,
    out: *mut CJrnlRelMeta,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = index;
    c.b[0] = need_minor;
    let st = unsafe { c.jt(54, err) };
    unsafe {
        *out = CJrnlRelMeta {
            relid: c.u[0] as u32,
            locator: c.loc(1),
            nblocks: c.u[4] as u32,
            quarantined: c.b[0],
            skip_write: c.b[1],
            track_on: c.b[2],
            after_trig_pending: c.b[3],
            minor: c.u[5] as u16,
        };
    }
    st
}

pub unsafe fn sift_f2s3_jrnl_col_rel_get_try(
    index: *mut c_void,
    built_only: bool,
    has_out: *mut bool,
    out: *mut CJrnlColRelCache,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.b[0] = built_only;
    let st = unsafe { c.jt(55, err) };
    unsafe {
        *has_out = c.b[1];
        *out = CJrnlColRelCache {
            known: c.b[0],
            lineage: c.u[0],
            key_att: c.i[0] as i16,
            hint_lineage: c.u[1],
            full_mask: c.u[2] as u16,
        };
    }
    st
}

pub unsafe fn sift_f2s3_jrnl_col_rel_set_try(
    index: *mut c_void,
    mode: c_int,
    lineage: u64,
    key_att: i16,
    full_mask: u16,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.i[0] = i64::from(mode);
    c.u[0] = lineage;
    c.i[1] = i64::from(key_att);
    c.u[1] = u64::from(full_mask);
    unsafe { c.jt(56, err) }
}

pub unsafe fn sift_f2s3_jrnl_xact_hook_try(err: *mut SiftErrBuf) -> SiftStatus {
    let mut c = F2rCall::new();
    unsafe { c.jt(57, err) }
}

pub unsafe fn sift_f2s3_jrnl_index_open_close_try(
    oid: u32,
    rel_out: *mut *mut c_void,
    do_close: bool,
    queue_derived: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.u[0] = u64::from(oid);
    c.p[0] = unsafe { *rel_out };
    c.b[0] = do_close;
    c.b[1] = queue_derived;
    let st = unsafe { c.jt(58, err) };
    unsafe { *rel_out = c.p[0] };
    st
}

pub unsafe fn sift_f2s3_jrnl_lock_rel_try(
    index: *mut c_void,
    unlock: bool,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.b[0] = unlock;
    let st = unsafe { c.jt(59, err) };
    if !got_out.is_null() {
        unsafe { *got_out = c.b[1] };
    }
    st
}

pub unsafe fn sift_f2s3_jrnl_catmemo_try(
    which: c_int,
    valid_check: bool,
    r#gen: u64,
    gen_out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.i[0] = i64::from(which);
    c.b[0] = valid_check;
    c.u[0] = r#gen;
    let st = unsafe { c.jt(60, err) };
    if !gen_out.is_null() {
        unsafe { *gen_out = c.u[1] };
    }
    if !ok_out.is_null() {
        unsafe { *ok_out = c.b[1] };
    }
    st
}

pub unsafe fn sift_f2s3_jrnl_hear_check_try(
    heap: *mut c_void,
    index: *mut c_void,
    deaf_out: *mut bool,
    ok: *mut bool,
    witness: *mut u32,
    swap_ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = heap;
    c.p[1] = index;
    c.p[2] = witness.cast();
    c.b[0] = !deaf_out.is_null();
    c.b[1] = !ok.is_null() && !witness.is_null();
    c.b[2] = !swap_ok_out.is_null();
    let st = unsafe { c.jt(61, err) };
    if !deaf_out.is_null() {
        unsafe { *deaf_out = c.b[0] };
    }
    if !ok.is_null() && !witness.is_null() {
        unsafe {
            *ok = c.b[1];
            *ok.add(1) = c.b[2];
        }
    }
    if !swap_ok_out.is_null() {
        unsafe { *swap_ok_out = c.b[3] };
    }
    st
}

pub unsafe fn sift_f2s3_jrnl_peek_pages_try(
    index: *mut c_void,
    blk: u32,
    page_out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::f2_fsm_manifest_ffi::pg_io::{BUFFER_LOCK_SHARE, PgBuf};
    use sift_f2_wire::page::BLCKSZ;
    unsafe {
        crate::guard::run_ffi(err, || {
            let pbuf = PgBuf::read(index, blk, BUFFER_LOCK_SHARE)?;
            core::ptr::copy_nonoverlapping(pbuf.page, page_out, BLCKSZ);
            Ok(())
        })
    }
}

pub unsafe fn sift_f2s3_jrnl_send_inval_try(
    index: *mut c_void,
    shared: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = index;
    c.b[0] = shared;
    unsafe { c.jt(67, err) }
}

pub unsafe fn sift_f2s3_jrnl_changed_attrs_try(
    desc: *mut c_void,
    old: *mut c_void,
    repl: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = desc;
    c.p[1] = old;
    c.p[2] = repl;
    let st = unsafe { c.jt(68, err) };
    unsafe { *out = c.u[0] };
    st
}

pub unsafe fn sift_f2s3_jrnl_strong_rand_u64_try(
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    let st = unsafe { c.jt(74, err) };
    unsafe { *out = c.u[0] };
    st
}

pub unsafe fn sift_f2s3_jrnl_attname_try(
    rel: *mut c_void,
    att: i16,
    buf: *mut c_char,
    cap: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut c = F2rCall::new();
    c.p[0] = rel;
    c.i[0] = i64::from(att);
    c.p[1] = buf.cast();
    c.u[0] = cap as u64;
    unsafe { c.jt(75, err) }
}
