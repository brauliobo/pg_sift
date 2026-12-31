use crate::f2::manifest::edit::{Lock, PgBuf, PgXlog, edit_index_meta};
use crate::f2::manifest::mf::io::CSiftStructRead;
use crate::f2::manifest::mf::rt_read::{sift_struct_read_meta, struct_read_end_inner, struct_read_push_inner};
use crate::f2::manifest::pg_io::{pg_call_res, sift_f2_pg_buf_page, sift_f2_pg_buf_unlock_release};
use crate::f2::storage::abi::consts::SIFT_MAGIC;
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::meta::plan::{
    sift_col_meta_plan_get_inline, sift_col_meta_plan_get_meta, sift_col_meta_plan_put_page,
};
use crate::f2::storage::root::leaf;
use crate::f2::storage::root::rel::meta_api::{BuildPagesArg, build_pages, copy_inline_inner};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BUFFER;
use sift_f2_manifest::meta::edit::MetaEdit;
use sift_f2_manifest::wire::{SIFT_FIRST_SLAB_BLKNO, SIFT_FIRST_SLAB_BLOCKS, SiftColMetaPageData};
use sift_f2_wire::caps::{SIFT_COMPAT_PACK_OWNERS, SIFT_FORMAT2_MAJOR};
use sift_f2_wire::page::{PageReader, SIFT_FSM_BLKNO, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
const SIFT_META_OK_BURST_US: i64 = 5_000_000;
use crate::abi::consts::SIFT_JOB_ROLLUP;
struct StructReadEndGuard(CSiftStructRead);
impl Drop for StructReadEndGuard {
    fn drop(&mut self) {
        struct_read_end_inner(&self.0);
    }
}
pub(crate) fn read_meta_inner(rel: &HostRel) -> Result<SiftColMetaPageData, SiftError> {
    unsafe {
        let mut copy = SiftColMetaPageData::default();
        let at = rel.locator();
        let loc = &raw const at;
        if sift_col_meta_plan_get_meta(loc, (&raw mut copy).cast()) {
            return Ok(copy);
        }
        let mut read = CSiftStructRead::default();
        struct_read_push_inner(rel, &mut read, true)?;
        let g = StructReadEndGuard(read);
        {
            let pg = sift_f2_pg_buf_page(g.0.meta);
            copy = ptr::read(pg.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>());
            sift_col_meta_plan_put_page(loc, pg);
        }
        Ok(copy)
    }
}
pub(crate) fn read_meta_now_inner(rel: &HostRel, out: *mut SiftColMetaPageData) -> Result<bool, SiftError> {
    unsafe {
        let buf = sift_struct_read_meta(rel.as_ptr());
        if buf != INVALID_BUFFER {
            {
                let pg = sift_f2_pg_buf_page(buf);
                *out = ptr::read(pg.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>());
            }
            return Ok(true);
        }
        let at = rel.locator();
        let loc = &raw const at;
        if sift_col_meta_plan_get_meta(loc, out.cast()) {
            return Ok(true);
        }
        let mut c = leaf::RootTryMetaLock::default();
        (sift_pg_base::host_result!(leaf::f2r_try_meta_lock(rel.as_ptr(), false, &mut c)))?;
        if !c.locked {
            return Ok(false);
        }
        let b = c.buf;
        let pg = sift_f2_pg_buf_page(b);
        *out = ptr::read(pg.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>());
        sift_col_meta_plan_put_page(loc, pg);
        sift_f2_pg_buf_unlock_release(b);
        Ok(true)
    }
}
pub(crate) fn read_meta_inline_inner(
    rel: &HostRel,
    inline_entries: *mut *mut CSiftPartitionEntry,
    n: *mut c_int,
) -> Result<SiftColMetaPageData, SiftError> {
    unsafe {
        let mut copy = SiftColMetaPageData::default();
        let at = rel.locator();
        let loc = &raw const at;
        if sift_col_meta_plan_get_inline(loc, (&raw mut copy).cast(), inline_entries.cast(), n) {
            return Ok(copy);
        }
        let mut read = CSiftStructRead::default();
        struct_read_push_inner(rel, &mut read, true)?;
        let g = StructReadEndGuard(read);
        {
            let pg = sift_f2_pg_buf_page(g.0.meta);
            copy = ptr::read(pg.add(SIFT_PAGE_DATA_OFFSET).cast::<SiftColMetaPageData>());
            copy_inline_inner(pg, inline_entries, n)?;
            sift_col_meta_plan_put_page(loc, pg);
        }
        Ok(copy)
    }
}
pub unsafe extern "C" fn sift_col_meta_read(rel: *mut HostRel) -> SiftColMetaPageData {
    pg_call_res(rel, || read_meta_inner(unsafe { &*rel }))
}
pub unsafe fn sift_col_meta_read_now(rel: &HostRel, meta: *mut SiftColMetaPageData) -> bool {
    pg_call_res(rel.as_ptr(), || read_meta_now_inner(rel, meta))
}
pub unsafe extern "C" fn sift_col_meta_read_inline(
    rel: *mut HostRel,
    inline_entries: *mut *mut CSiftPartitionEntry,
    n: *mut c_int,
) -> SiftColMetaPageData {
    pg_call_res(rel, || read_meta_inline_inner(unsafe { &*rel }, inline_entries, n))
}
pub unsafe fn sift_col_open_meta(rel: &HostRel, out: *mut SiftColMetaPageData) -> *const SiftColMetaPageData {
    pg_call_res(rel.as_ptr(), || {
        let m = read_meta_inner(rel)?;
        unsafe { *out = m };
        Ok(out.cast_const())
    })
}
pub unsafe fn sift_col_meta_note_ok(rel: &HostRel, job: c_int, start: i64, burst: bool) {
    unsafe {
        pg_call_res(rel.as_ptr(), || {
            let mut c = leaf::RootRefreshInfo::default();
            (sift_pg_base::host_result!(leaf::f2r_refresh_info(rel.as_ptr(), &mut c)))?;
            if c.recovery {
                return Ok(());
            }
            let (now, mut is_derived) = (c.ts, c.derived);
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
            edit_index_meta(rel, PgBuf::lock_meta(rel, Lock::Exclusive)?, |m| {
                m.maint_ok_at = now;
                m.maint_ok_job = job as u16;
                m.maint_ok_ms = ((now - start).max(0) / 1000).min(i64::from(u32::MAX)) as u32;
                m.failures_consec = 0;
            })?;
            if job == SIFT_JOB_ROLLUP && is_derived {
                sift_pg_base::host_result!(leaf::f2r_clear_refresh_error(rel.as_ptr()))?;
            }
            Ok(())
        });
    }
}
pub(crate) fn meta_upgrade_apply_inner(rel: &HostRel, target_minor: u16, add_compat: u64) -> Result<(), SiftError> {
    let buf = PgBuf::lock_meta(rel, Lock::Exclusive)?;
    let cur = &buf.page().index_meta().common;
    if (add_compat & !cur.compat_flags & SIFT_COMPAT_PACK_OWNERS) != 0 {
        drop(buf);
        return crate::f2::manifest::mf::rt_owners::require_owners_inner(rel);
    }
    if cur.format_minor >= target_minor && (cur.compat_flags & add_compat) == add_compat {
        return Ok(());
    }
    edit_index_meta(rel, buf, |m| {
        m.common.format_minor = m.common.format_minor.max(target_minor);
        m.common.compat_flags |= add_compat;
    })?;
    unsafe { crate::host::sift_meta_memo_inval(rel.as_ptr()) };
    Ok(())
}
pub(crate) fn meta_copies_trigger_inner(rel: &HostRel, trigger: u32) -> Result<bool, SiftError> {
    let buf = PgBuf::read(rel, 0, Lock::Share)?;
    let Ok(pv) = PageReader::open(buf.page()) else {
        return Ok(false);
    };
    if pv.page_type() != Some(SiftPageType::Meta) || pv.payload().len() < size_of::<SiftColMetaPageData>() {
        return Ok(false);
    }
    let m = buf.page().index_meta();
    Ok(m.common.magic == SIFT_MAGIC && m.common.format_major == SIFT_FORMAT2_MAJOR && (m.next_vblock as u32) == trigger)
}
pub(crate) unsafe fn meta_edit_inner(rel: &HostRel, edit: MetaEdit<'_>) -> Result<bool, SiftError> {
    unsafe {
        if matches!(edit, MetaEdit::CopyTrigger(_) | MetaEdit::Failure { .. }) {
            let mut rc = leaf::RootRefreshInfo::default();
            (sift_pg_base::host_result!(leaf::f2r_refresh_info(rel.as_ptr(), &mut rc)))?;
            if rc.recovery {
                return Ok(false);
            }
        }
        let buf = if matches!(edit, MetaEdit::TryHeard { .. }) {
            let mut tc = leaf::RootTryMetaLock::default();
            (sift_pg_base::host_result!(leaf::f2r_try_meta_lock(rel.as_ptr(), true, &mut tc)))?;
            if !tc.locked {
                return Ok(false);
            }
            PgBuf::from_raw(tc.buf)
        } else {
            PgBuf::lock_meta(rel, Lock::Exclusive)?
        };
        if !edit.should_apply(buf.page().index_meta()) {
            return Ok(false);
        }
        edit_index_meta(rel, buf, |m| edit.apply(m))?;
        Ok(true)
    }
}
pub(crate) fn meta_set_schema_hash_inner(rel: &HostRel, hash: u32) -> Result<(), SiftError> {
    edit_index_meta(rel, PgBuf::lock_meta(rel, Lock::Exclusive)?, |m| m.schema_hash = hash)?;
    unsafe { sift_pg_base::host_result!(leaf::f2r_seal_init(rel.as_ptr(), hash)) }
}
pub(crate) fn meta_init_inner(rel: &HostRel, arg: &BuildPagesArg) -> Result<(), SiftError> {
    let blocks = SIFT_FIRST_SLAB_BLKNO + SIFT_FIRST_SLAB_BLOCKS;
    (unsafe { sift_pg_base::host_result!(leaf::f2r_extend_logged(rel.as_ptr(), blocks)) })?;
    let mut x = PgXlog::start(rel)?;
    let b0 = PgBuf::new_blk(rel, 0)?;
    let b1 = PgBuf::new_blk(rel, SIFT_FIRST_SLAB_BLKNO)?;
    let b2 = PgBuf::new_blk(rel, SIFT_FSM_BLKNO)?;
    let slots = [x.register_new(b0)?, x.register_new(b1)?, x.register_new(b2)?];
    build_pages(x.pages_mut(slots)?, arg)?;
    x.finish()
}
pub(crate) use self::meta_upgrade_apply_inner as meta_upgrade_apply_try;
