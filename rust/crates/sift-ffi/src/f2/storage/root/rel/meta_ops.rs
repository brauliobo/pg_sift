//! Rust-owned Block 0 metapage read/write/upgrade/init operations (eliminates C meta boilerplate).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::INVALID_BUFFER;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::{SIFT_FIRST_SLAB_BLKNO, SIFT_FIRST_SLAB_BLOCKS, SiftColMetaPageData};
use sift_f2_wire::caps::{SIFT_COMPAT_PACK_OWNERS, SIFT_FORMAT2_MAJOR};
use sift_f2_wire::page::{
    BLCKSZ, PageReader, PageWriter, SIFT_FSM_BLKNO, SIFT_PAGE_DATA_OFFSET, SiftPageType,
};
use sift_host::SiftError;

use crate::f2_fsm_manifest_ffi::core_io_ops::sift_rs_f2_meta_seal;
use crate::f2_fsm_manifest_ffi::fsm_core::sift_fsm_build_root;
use crate::f2_fsm_manifest_ffi::manifest_core::sift_partdir_build_root;
use crate::f2_fsm_manifest_ffi::mf_io::CSiftStructRead;
use crate::f2_fsm_manifest_ffi::mf_rt_read::{
    sift_struct_read_meta, struct_read_end_inner, struct_read_push_inner,
};
use crate::f2_fsm_manifest_ffi::pg_io::{
    BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, PgBuf, PgXlog, pg_call_res, sift_f2_pg_buf_page,
    sift_f2_pg_buf_unlock_release, sift_f2_pg_rel_locator,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry;
use crate::f2d_storage_ffi::f2_meta_plan_ffi::{
    sift_col_meta_plan_get_inline, sift_col_meta_plan_get_meta, sift_col_meta_plan_put_page,
};
use crate::f2d_storage_ffi::f2_root_host::F2rCall;
use crate::f2d_storage_ffi::f2_root_rel_ffi::meta_api::copy_inline_inner;
use crate::guard::host_try;

use crate::f2::storage::abi::consts::SIFT_MAGIC;
const SIFT_META_OK_BURST_US: i64 = 5_000_000;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_JOB_ROLLUP;

struct StructReadEndGuard(CSiftStructRead);
impl Drop for StructReadEndGuard {
    fn drop(&mut self) {
        struct_read_end_inner(&self.0);
    }
}

pub(crate) fn read_meta_inner(rel: *mut c_void) -> Result<SiftColMetaPageData, SiftError> {
    let mut copy = SiftColMetaPageData::default();
    let loc = unsafe { sift_f2_pg_rel_locator(rel) };
    if unsafe { sift_col_meta_plan_get_meta(loc.cast(), (&raw mut copy).cast()) } {
        return Ok(copy);
    }
    let mut read: CSiftStructRead = unsafe { core::mem::zeroed() };
    struct_read_push_inner(rel, &mut read, true)?;
    let g = StructReadEndGuard(read);
    unsafe {
        let pg = sift_f2_pg_buf_page(g.0.meta);
        copy = ptr::read(pg.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>());
        sift_col_meta_plan_put_page(loc.cast(), pg);
    }
    Ok(copy)
}

pub(crate) fn read_meta_now_inner(
    rel: *mut c_void,
    out: *mut SiftColMetaPageData,
) -> Result<bool, SiftError> {
    let buf = unsafe { sift_struct_read_meta(rel) };
    if buf != INVALID_BUFFER {
        unsafe {
            let pg = sift_f2_pg_buf_page(buf);
            *out = ptr::read(pg.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>());
        }
        return Ok(true);
    }
    let loc = unsafe { sift_f2_pg_rel_locator(rel) };
    if unsafe { sift_col_meta_plan_get_meta(loc.cast(), out.cast()) } {
        return Ok(true);
    }
    let mut c = F2rCall::new();
    c.i[0] = 9;
    c.p[0] = rel;
    host_try(|eb| unsafe { c.r(27, eb) })?;
    if !c.b[0] {
        return Ok(false);
    }
    let b = c.i[1] as i32;
    let pg = unsafe { sift_f2_pg_buf_page(b) };
    unsafe {
        *out = ptr::read(pg.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>());
        sift_col_meta_plan_put_page(loc.cast(), pg);
        sift_f2_pg_buf_unlock_release(b);
    }
    Ok(true)
}

pub(crate) fn read_meta_inline_inner(
    rel: *mut c_void,
    inline_entries: *mut *mut CSiftPartitionEntry,
    n: *mut c_int,
) -> Result<SiftColMetaPageData, SiftError> {
    let mut copy = SiftColMetaPageData::default();
    let loc = unsafe { sift_f2_pg_rel_locator(rel) };
    if unsafe {
        sift_col_meta_plan_get_inline(loc.cast(), (&raw mut copy).cast(), inline_entries.cast(), n)
    } {
        return Ok(copy);
    }
    let mut read: CSiftStructRead = unsafe { core::mem::zeroed() };
    struct_read_push_inner(rel, &mut read, true)?;
    let g = StructReadEndGuard(read);
    unsafe {
        let pg = sift_f2_pg_buf_page(g.0.meta);
        copy = ptr::read(pg.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>());
        copy_inline_inner(pg, inline_entries, n)?;
        sift_col_meta_plan_put_page(loc.cast(), pg);
    }
    Ok(copy)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_read(rel: *mut c_void) -> SiftColMetaPageData {
    pg_call_res(rel, || read_meta_inner(rel))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_read_now(
    rel: *mut c_void,
    meta: *mut SiftColMetaPageData,
) -> bool {
    pg_call_res(rel, || read_meta_now_inner(rel, meta))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_read_inline(
    rel: *mut c_void,
    inline_entries: *mut *mut CSiftPartitionEntry,
    n: *mut c_int,
) -> SiftColMetaPageData {
    pg_call_res(rel, || read_meta_inline_inner(rel, inline_entries, n))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_open_meta(
    rel: *mut c_void,
    out: *mut SiftColMetaPageData,
) -> *const SiftColMetaPageData {
    pg_call_res(rel, || {
        let m = read_meta_inner(rel)?;
        unsafe { *out = m };
        Ok(out.cast_const())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_meta_note_ok(
    rel: *mut c_void,
    job: c_int,
    start: i64,
    burst: bool,
) {
    pg_call_res(rel, || {
        let mut c = F2rCall::new();
        c.i[0] = 10;
        c.p[0] = rel;
        host_try(|eb| unsafe { c.r(27, eb) })?;
        if c.b[0] {
            return Ok(());
        }
        let now = c.i[1];
        let mut is_derived = c.b[1];
        if burst {
            let cur = read_meta_inner(rel)?;
            if cur.failures_consec == 0
                && cur.maint_ok_at != 0
                && now.saturating_sub(cur.maint_ok_at) < SIFT_META_OK_BURST_US
            {
                return Ok(());
            }
            is_derived = (5..=7).contains(&cur.common.am_kind);
        }
        let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
        let buf = PgBuf::lock_meta(rel, BUFFER_LOCK_EXCLUSIVE)?;
        let pg = x.register_owned(buf, 0)?;
        unsafe {
            let m = &mut *pg.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
            m.maint_ok_at = now;
            m.maint_ok_job = job as u16;
            m.maint_ok_ms = ((now - start).max(0) / 1000).min(i64::from(u32::MAX)) as u32;
            m.failures_consec = 0;
            sift_rs_f2_meta_seal(pg, m.common.struct_size as usize);
        }
        x.finish()?;
        if job == SIFT_JOB_ROLLUP && is_derived {
            let mut cc = F2rCall::new();
            cc.i[0] = 11;
            cc.p[0] = rel;
            host_try(|eb| unsafe { cc.r(27, eb) })?;
        }
        Ok(())
    });
}

pub(crate) fn meta_upgrade_apply_inner(
    rel: *mut c_void,
    target_minor: u16,
    add_compat: u64,
) -> Result<(), SiftError> {
    let buf = PgBuf::lock_meta(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let cur = unsafe {
        ptr::read(
            buf.page
                .add(SIFT_PAGE_DATA_OFFSET)
                .cast::<SiftColMetaPageData>(),
        )
    };
    if (add_compat & !cur.common.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 {
        drop(buf);
        crate::f2_fsm_manifest_ffi::mf_rt_owners::require_owners_inner(rel)?;
        return Ok(());
    }
    if cur.common.format_minor >= target_minor
        && (cur.common.compat_flags & add_compat) == add_compat
    {
        return Ok(());
    }
    let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
    let p0 = x.register_owned(buf, 0)?;
    unsafe {
        let m = &mut *p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
        m.common.format_minor = m.common.format_minor.max(target_minor);
        m.common.compat_flags |= add_compat;
        sift_rs_f2_meta_seal(p0, m.common.struct_size as usize);
    }
    x.finish()?;
    unsafe { crate::r3_core_ffi::meta_peek::sift_meta_memo_inval(rel) };
    Ok(())
}

pub(crate) fn meta_copies_trigger_inner(rel: *mut c_void, trigger: u32) -> Result<bool, SiftError> {
    let buf = PgBuf::read(rel, 0, BUFFER_LOCK_SHARE)?;
    let page = unsafe { &*buf.page.cast::<[u8; BLCKSZ]>() };
    let Ok(pv) = PageReader::open(page) else {
        return Ok(false);
    };
    if pv.page_type() != Some(SiftPageType::Meta)
        || pv.payload().len() < size_of::<SiftColMetaPageData>()
    {
        return Ok(false);
    }
    let m = unsafe {
        &*page[SIFT_PAGE_DATA_OFFSET..]
            .as_ptr()
            .cast::<SiftColMetaPageData>()
    };
    Ok(m.common.magic == SIFT_MAGIC
        && m.common.format_major == SIFT_FORMAT2_MAJOR
        && (m.next_vblock as u32) == trigger)
}

pub(crate) fn meta_edit_inner(
    rel: *mut c_void,
    cb: unsafe extern "C" fn(*mut SiftColMetaPageData, *const c_void, bool) -> bool,
    arg: *const c_void,
    skip_rec: bool,
    try_lock: bool,
) -> Result<bool, SiftError> {
    if skip_rec {
        let mut rc = F2rCall::new();
        rc.i[0] = 10;
        rc.p[0] = rel;
        host_try(|eb| unsafe { rc.r(27, eb) })?;
        if rc.b[0] {
            return Ok(false);
        }
    }
    let buf = if try_lock {
        let mut tc = F2rCall::new();
        tc.i[0] = 1;
        tc.p[0] = rel;
        host_try(|eb| unsafe { tc.r(27, eb) })?;
        if !tc.b[0] {
            return Ok(false);
        }
        PgBuf {
            buf: tc.i[1] as i32,
            page: unsafe { sift_f2_pg_buf_page(tc.i[1] as i32) },
        }
    } else {
        PgBuf::lock_meta(rel, BUFFER_LOCK_EXCLUSIVE)?
    };
    let ok = unsafe { cb(buf.page.add(SIFT_PAGE_DATA_OFFSET).cast(), arg, true) };
    if !ok {
        return Ok(false);
    }
    let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
    let p0 = x.register_owned(buf, 0)?;
    unsafe {
        let m = p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
        cb(m, arg, false);
        sift_rs_f2_meta_seal(p0, (*m).common.struct_size as usize);
    }
    x.finish()?;
    Ok(true)
}

pub(crate) fn meta_set_schema_hash_inner(rel: *mut c_void, hash: u32) -> Result<(), SiftError> {
    let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
    let buf = PgBuf::lock_meta(rel, BUFFER_LOCK_EXCLUSIVE)?;
    let p0 = x.register_owned(buf, 0)?;
    unsafe {
        let m = &mut *p0.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>();
        m.schema_hash = hash;
        sift_rs_f2_meta_seal(p0, m.common.struct_size as usize);
    }
    x.finish()?;
    let mut uc = F2rCall::new();
    uc.i[0] = 3;
    uc.p[0] = rel;
    uc.u[0] = u64::from(hash);
    host_try(|eb| unsafe { uc.r(27, eb) })?;
    Ok(())
}

pub(crate) fn meta_init_inner(
    rel: *mut c_void,
    cb: unsafe extern "C" fn(*mut u8, *mut u8, *mut u8, *const c_void),
    arg: *const c_void,
) -> Result<(), SiftError> {
    let mut ec = F2rCall::new();
    ec.i[0] = 4;
    ec.p[0] = rel;
    ec.u[0] = u64::from(SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS);
    host_try(|eb| unsafe { ec.r(27, eb) })?;
    let mut x = PgXlog::start(rel, INVALID_BUFFER)?;
    let b0 = PgBuf::new_blk(rel, 0)?;
    let b1 = PgBuf::new_blk(rel, SIFT_FIRST_SLAB_BLKNO)?;
    let b2 = PgBuf::new_blk(rel, SIFT_FSM_BLKNO)?;
    let p0 = x.register_owned(b0, 1)?;
    let p1 = x.register_owned(b1, 1)?;
    let p2 = x.register_owned(b2, 1)?;
    unsafe { cb(p0, p1, p2, arg) };
    x.finish()
}

pub(crate) unsafe fn meta_init_three_pages(
    p0: *mut u8,
    p1: *mut u8,
    p2: *mut u8,
    tail_backed: bool,
) {
    unsafe {
        let _ = PageWriter::init(&mut *p0.cast::<[u8; BLCKSZ]>(), SiftPageType::Meta, 0, 0);
        sift_partdir_build_root(p1, tail_backed);
        sift_fsm_build_root(p2, SIFT_FIRST_SLAB_BLKNO);
    }
}

pub(crate) unsafe fn meta_read_direct_try(
    rel: *mut c_void,
    out: *mut SiftColMetaPageData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            *out = read_meta_inner(rel)?;
            Ok(())
        })
    }
}

pub(crate) unsafe fn meta_upgrade_apply_try(
    rel: *mut c_void,
    target_minor: u16,
    add_compat: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || {
            meta_upgrade_apply_inner(rel, target_minor, add_compat)
        })
    }
}
