//! PostgreSQL host operations for the scope key store, ported from `postgres/am/table/f1_store.c`.

use crate::abi::consts::SIFT_PT_SEGHEADER;
use crate::col::ks::KeyDirectory;
use crate::consts::{DICT_LOOKUP, SIFT_MAX_EXTENTS};
use crate::host::{
    sift_cache_commit, sift_cache_create_context_in, sift_cache_delete_context, sift_cache_register,
    sift_cache_resync_context, sift_cache_room, sift_extension_lock, sift_extension_unlock, sift_mem_allocset_create,
    sift_sr_get, sift_sr_init, sift_sr_release, sift_store_init_meta_ex, sift_subxact_callback, sift_sw_begin,
    sift_sw_finish, sift_sw_write, sift_wt_abort, sift_wt_expect, sift_wt_write_seghdr, sift_xact_callback,
};
use crate::ks::rel::{sift_rs_ks_drop_subxact, sift_rs_ks_layout_xact};
use crate::ks::run::sift_rs_ks_run_cache_bytes;
use crate::ks::run_write::sift_rs_ks_dir_edit_apply;
use crate::ks::view::{sift_rs_ks_cache_evict, sift_rs_ks_cache_oldest};
use crate::store::directory_exports::sift_dir_alloc;
use crate::store::entry::sift_store_check_page;
use crate::store::ops::CSiftDirChange;
use crate::store::space_ops::sift_maint_file_is_new;
use crate::store::types::CSiftSegEntry;
use crate::store::upd_run::try_dir_update;
use crate::table::col::dict::{SiftCDictC, sift_cdict_create, sift_rs_cdict_intern};
use crate::table::col::dict_parse::sift_rs_cdict_parse;
use crate::table::col::dict_ser::sift_cdict_serialize;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr::{self, NonNull};
use sift_abi::ffi::{CSiftExtent, CStringInfoData};
use sift_abi::handles::{SiftCDict, SiftCcPolicy, SiftDirectoryData, SiftMetaPageData, SiftSegHeaderData};
use sift_abi::{HostMemCtx, HostRel, HostWriteTarget, SIFT_RS_BLCKSZ, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_host::page_guard::SIFT_PAGE_DATA_OFFSET;
use sift_host::pg_consts_shared::SIFT_SEG_VALRUN;
use sift_pg_base::abi::engine::{CSiftDirSnapshot, CStreamReader};
use sift_pg_base::abi::shared_types::{CCacheKind, SyncCacheKind};
use sift_pg_base::guard::{ErrorText, host_out, opt_slice, opt_slice_mut, run_ffi};
use sift_pg_base::host_result;
use sift_pg_base::pg::{self, RelFields, guard};
use sift_pg_base::zero::FromZeros;
use sift_pg_col::host::types::{CDICT_HEADER_U32S, CDictInfo, VRUN_HEAD_SIZE};
use sift_pg_sys::pg as pg_sys;
#[cfg(feature = "testing")]
use std::sync::OnceLock;

use sift_pg_base::c::sift_host_limit_get;

const KS_SEGHDR_NEXTENTS_OFF: usize = 128;
const KS_SEGHDR_EXTENTS_OFF: usize = 136;
const KS_DIR_NSEGS_OFF: usize = 4;
const KS_DIR_SEGS_OFF: usize = 8;
const KS_DROP_PAGE_EVENTS: i64 = 1024;

#[repr(C)]
struct KsDirEditArg {
    neu: CSiftSegEntry,
    old: [u64; 4],
    nold: i32,
}

unsafe extern "C" fn ks_oldest_cb(_ctx: *mut c_void) -> u64 {
    sift_rs_ks_cache_oldest()
}

unsafe extern "C" fn ks_evict_cb(_ctx: *mut c_void) -> bool {
    sift_rs_ks_cache_evict()
}

static KS_RUNS_KIND: SyncCacheKind = SyncCacheKind(CCacheKind {
    name: c"col_keystore_view".as_ptr(),
    oldest: Some(ks_oldest_cb),
    evict_one: Some(ks_evict_cb),
    evict_all: None,
    counts: ptr::null_mut(),
    bytes: None,
    ctx: ptr::null_mut(),
});

unsafe extern "C" fn ks_layout_xact_cb(ev: i32, _a: *mut c_void) {
    unsafe {
        pg::frame::pg_rs_call(ptr::null_mut(), |eb| sift_rs_ks_layout_xact(ev, eb));
    }
}

unsafe extern "C" fn ks_drop_subxact_cb(ev: i32, s: u32, p: u32, _a: *mut c_void) {
    sift_rs_ks_drop_subxact(ev, s, p);
}

unsafe extern "C" fn ks_dir_edit_cb(
    m: *mut SiftMetaPageData,
    d: *mut SiftDirectoryData,
    _x: *mut c_void,
    arg: *mut c_void,
) {
    unsafe {
        let dir_bytes = d.cast::<u8>();
        let meta_bytes = m.cast::<u8>();
        let mut ns = ptr::read_unaligned(dir_bytes.add(KS_DIR_NSEGS_OFF).cast::<i32>());
        let mut ng = ptr::read_unaligned(meta_bytes.add(crate::store::ops::SIFT_META_OFF_NEXT_GEN).cast::<u64>());
        let segs = dir_bytes.add(KS_DIR_SEGS_OFF).cast::<CSiftSegEntry>();
        sift_rs_ks_dir_edit_apply(segs, &mut ns, &mut ng, arg);
        ptr::write_unaligned(dir_bytes.add(KS_DIR_NSEGS_OFF).cast::<i32>(), ns);
        ptr::write_unaligned(meta_bytes.add(crate::store::ops::SIFT_META_OFF_NEXT_GEN).cast::<u64>(), ng);
    }
}

#[cfg(feature = "testing")]
fn ks_visit_table() -> &'static [usize; 11] {
    static KS_VISITS: OnceLock<[usize; 11]> = OnceLock::new();
    KS_VISITS.get_or_init(|| {
        const SPECS: [(&[u8], &[u8]); 11] = [
            (b"col.keystore.lookup", b"kview_put.visits"),
            (b"col.keystore.lookup", b"refresh_runs.visits"),
            (b"col.keystore.lookup", b"merge_current.visits"),
            (b"col.keystore.lookup", b"merge_runs.visits"),
            (b"col.keystore.lookup", b"keystore_word_codes.visits"),
            (b"col.index.retire", b"write_page.visits"),
            (b"col.index.retire", b"read_page.visits"),
            (b"col.index.retire", b"merge_pair.visits"),
            (b"col.index.retire", b"merge_drops.visits"),
            (b"col.index.retire", b"clean_heaps.visits"),
            (b"col.index.retire", b"new_drops.visits"),
        ];
        pg::bounds::lookup_resource_ids(SPECS, usize::MAX)
    })
}

pub(crate) fn sift_ks_cache_register() {
    unsafe { sift_cache_register(&KS_RUNS_KIND.0) };
}

pub(crate) unsafe fn sift_ks_cache_resync_commit(mcxt: *mut HostMemCtx) -> bool {
    unsafe {
        sift_cache_resync_context(mcxt);
        sift_cache_commit()
    }
}

pub(crate) fn sift_ks_visit(which: i32) {
    #[cfg(feature = "testing")]
    {
        let k = if which >= 10 { which - 5 } else { which };
        if let Ok(idx) = usize::try_from(k)
            && let Some(&rid) = ks_visit_table().get(idx)
            && rid < 4096
        {
            unsafe {
                pg::bounds::sift_backend_visits[rid] = pg::bounds::sift_backend_visits[rid].wrapping_add(1);
            }
        }
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = which;
    }
}

pub(crate) fn sift_ks_register_callbacks() {
    unsafe {
        let _ = sift_xact_callback(Some(ks_layout_xact_cb));
        sift_subxact_callback(Some(ks_drop_subxact_cb));
    }
}

pub(crate) fn sift_ks_limit_dict_entry(def: i64) -> i64 {
    unsafe { sift_host_limit_get(c"dict_entry".as_ptr(), def) }
}

pub(crate) fn sift_ks_limit_codes(def: i64) -> i64 {
    unsafe { sift_host_limit_get(c"key_store_codes".as_ptr(), def) }
}

pub(crate) fn sift_ks_drop_page_events() -> i32 {
    unsafe { sift_host_limit_get(c"drop_events".as_ptr(), KS_DROP_PAGE_EVENTS) as i32 }
}

pub(crate) fn sift_ks_cdict_info(dict: &SiftCDict, out: &mut CDictInfo) {
    let d = unsafe { &*ptr::from_ref(dict).cast::<SiftCDictC>() };
    *out = CDictInfo { mcxt: d.mcxt, n: d.n, stored_order: d.stored_order, nbytes: d.nbytes };
}

unsafe fn ks_hdr_extents_pg(rel: pg_sys::Relation, e: &CSiftSegEntry, out: *mut CSiftExtent) -> Result<i32, SiftError> {
    unsafe {
        let buf = guard(|| pg_sys::ReadBuffer(rel, e.header_blk))?;
        guard(|| pg_sys::LockBuffer(buf, pg_sys::BufferLockMode(pg_sys::BUFFER_LOCK_SHARE as i32)))?;
        let check = guard(|| {
            sift_store_check_page(rel.cast(), buf, u32::from(SIFT_PT_SEGHEADER), e.generation);
            let page = pg_sys::BufferGetPage(buf).cast::<u8>();
            let hdr = page.add(usize::from(SIFT_PAGE_DATA_OFFSET));
            let nextents = ptr::read_unaligned(hdr.add(KS_SEGHDR_NEXTENTS_OFF).cast::<u32>()) as usize;
            let n = nextents.min(SIFT_MAX_EXTENTS);
            if n > 0 && !out.is_null() {
                let ext_ptr: *const CSiftExtent = hdr.add(KS_SEGHDR_EXTENTS_OFF).cast();
                let src = opt_slice(ext_ptr, n);
                opt_slice_mut(out, n).copy_from_slice(src);
            }
            n as i32
        });
        pg_sys::UnlockReleaseBuffer(buf);
        check.map_err(SiftError::from)
    }
}

pub(crate) unsafe fn sift_ks_open_rel_try(
    store: u32,
    lock: i32,
    rel_out: *mut *mut HostRel,
    view_cx_out: *mut *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let exists = guard(|| {
                let tup = pg_sys::SearchSysCache1(pg_sys::SysCacheIdentifier::RELOID, pg_sys::ObjectIdGetDatum(store));
                if tup.is_null() {
                    false
                } else {
                    pg_sys::ReleaseSysCache(tup);
                    true
                }
            })?;
            if !exists {
                return Err(SiftError::host_sqlstate(
                    pg_sys::ERRCODE_UNDEFINED_TABLE as u32,
                    format!("relation with OID {store} does not exist"),
                ));
            }
            let rel = guard(|| pg_sys::table_open(store, lock))?;
            if !sift_pg_col::ks_catalog::sift_keystore_is_store(store) {
                let name = (&*rel.cast::<HostRel>()).name().to_owned();
                let _ = guard(|| pg_sys::table_close(rel, lock));
                return Err(SiftError::host_sqlstate(
                    pg_sys::ERRCODE_WRONG_OBJECT_TYPE as u32,
                    format!("\"{name}\" is not a scope key store"),
                ));
            }
            let cx = guard(|| {
                pg_sys::AllocSetContextCreateInternal(
                    pg_sys::CurrentMemoryContext,
                    c"sift key view".as_ptr(),
                    0,
                    1024,
                    8 * 1024,
                )
            })?;
            *rel_out = rel.cast();
            *view_cx_out = cx.cast();
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_ks_close_rel_try(
    rel: *mut HostRel,
    view_cx: *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            guard(|| {
                sift_cache_delete_context(view_cx);
                pg_sys::table_close(rel.cast(), pg_sys::NoLock as i32);
            })?;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_ks_rel_uninitialized_try(
    rel: &HostRel,
    uninitialized: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            *uninitialized =
                guard(|| sift_maint_file_is_new(rel) && pg_sys::RelationGetNumberOfBlocks(rel.as_ptr().cast()) == 0)?;
            Ok(())
        })
    }
}

pub(crate) fn empty_key_dir() -> Result<KeyDirectory, SiftError> {
    unsafe {
        let snap = guard(|| sift_dir_alloc(0))?;
        let snap_nn =
            NonNull::new(snap.cast()).ok_or_else(|| SiftError::invariant("empty key directory allocation"))?;
        let segs = snap.cast::<u8>().add(size_of::<CSiftDirSnapshot>()).cast::<CSiftSegEntry>();
        Ok(KeyDirectory::from_raw(snap_nn, segs, (*snap).nsegs.max(0) as usize, (*snap).version))
    }
}

pub(crate) unsafe fn sift_ks_seg_extents_try(
    rel: &HostRel,
    e: &CSiftSegEntry,
    ext_out: *mut CSiftExtent,
    n_out: &mut i32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            *n_out = ks_hdr_extents_pg(rel.as_ptr().cast(), e, ext_out)?;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_ks_read_run_try(
    rel: &HostRel,
    e: &CSiftSegEntry,
    view_cx: *mut HostMemCtx,
    head: &mut [u8; VRUN_HEAD_SIZE],
    header: &mut [u32; CDICT_HEADER_U32S],
    dict: *mut *mut SiftCDict,
    info: &mut CDictInfo,
    admitted: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut sr = CStreamReader::new_zeroed();
            let res = (|| -> Result<(), SiftError> {
                let mut ext = vec![CSiftExtent { start: 0, nblocks: 0 }; SIFT_MAX_EXTENTS];
                let next = ks_hdr_extents_pg(rel.as_ptr().cast(), e, ext.as_mut_ptr())?;
                let bytes = e.bytes.saturating_sub(32) as usize;
                let mut sh = [0u8; 32];
                let mut sc = [0u32; 4];
                guard(|| {
                    sift_sr_init(&raw mut sr, rel.as_ptr(), ext.as_ptr(), next, e.generation);
                    let p0 = sift_sr_get(&raw mut sr, 0, 32, sh.as_mut_ptr().cast());
                    head.copy_from_slice(opt_slice(p0.cast::<u8>(), 32));
                    let p1 = sift_sr_get(&raw mut sr, 32, 16, sc.as_mut_ptr().cast());
                    let hdr_bytes = opt_slice(p1.cast::<u8>(), 16);
                    for (dst, chunk) in header.iter_mut().zip(hdr_bytes.chunks_exact(4)) {
                        *dst = u32::from_ne_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    }
                    sift_sr_release(&mut sr);
                })?;
                let nc = u32::from_ne_bytes([head[24], head[25], head[26], head[27]]);
                *admitted =
                    guard(|| sift_cache_room(sift_rs_ks_run_cache_bytes(size_of::<SiftCDictC>(), nc, header[3])))?;
                let scratch = guard(|| pg_sys::MemoryContextAllocHuge(pg_sys::CurrentMemoryContext, bytes.max(1)))?;
                let cx = guard(|| sift_cache_create_context_in(view_cx, c"sift cache scope key store run".as_ptr()))?;
                let mut used = 0usize;
                let raw_ptr = guard(|| sift_sr_get(&raw mut sr, 32, bytes, scratch));
                let parsed = match raw_ptr {
                    Ok(data_ptr) => {
                        let mut parse_eb = SiftErrBuf::zero();
                        let d = sift_rs_cdict_parse(cx, data_ptr.cast(), bytes, &mut used, &mut parse_eb);
                        guard(|| {
                            sift_sr_release(&mut sr);
                            pg_sys::pfree(scratch);
                        })?;
                        if d.is_null() && !parse_eb.msg_str().is_empty() {
                            return Err(SiftError::corrupt_index(parse_eb.msg_str().to_owned()));
                        }
                        d
                    }
                    Err(e) => {
                        let _ = guard(|| pg_sys::pfree(scratch));
                        return Err(e.into());
                    }
                };
                *dict = parsed.cast();
                if let Some(d_ref) = parsed.cast::<SiftCDict>().as_ref() {
                    sift_ks_cdict_info(d_ref, info);
                } else {
                    *info = CDictInfo { mcxt: cx, n: 0, stored_order: false, nbytes: 0 };
                }
                Ok(())
            })();
            if res.is_err() && !sr.index.is_null() {
                sift_sr_release(&mut sr);
            }
            res
        })
    }
}

pub(crate) unsafe fn sift_ks_cdict_create_try(
    name: *const c_char,
    cx: *mut *mut HostMemCtx,
    dict: *mut *mut SiftCDict,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let c = guard(|| sift_mem_allocset_create(pg_sys::CurrentMemoryContext.cast(), name))?;
            let d = guard(|| sift_cdict_create(c))?;
            *cx = c;
            *dict = d.cast();
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_ks_cdict_intern_try(
    dict: &mut SiftCDict,
    s: *const c_char,
    len: u32,
    code: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut eb = SiftErrBuf::zero();
            let c = guard(|| sift_rs_cdict_intern(ptr::from_mut(dict).cast(), s, len, &mut eb))?;
            if c == u32::MAX && !eb.msg_str().is_empty() {
                return Err(SiftError::limit(eb.msg_str().to_owned(), ""));
            }
            *code = c;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_ks_lock_extend_try(rel: &HostRel, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            guard(|| {
                let _ = pg_sys::GetCurrentTransactionId();
                sift_extension_lock(rel.as_ptr());
            })?;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_ks_drop_file_open_try(fd: &mut i32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let saved = pg_sys::CurrentResourceOwner;
            guard(|| pg_sys::PrepareTempTablespaces())?;
            pg_sys::CurrentResourceOwner = pg_sys::TopTransactionResourceOwner;
            let res = guard(|| pg_sys::OpenTemporaryFile(false));
            pg_sys::CurrentResourceOwner = saved;
            *fd = res?;
            Ok(())
        })
    }
}

unsafe fn ks_drop_file_io(fd: i32, d: *mut u64, n: usize, off: u64, write: bool, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let b =
                n.checked_mul(size_of::<u64>()).ok_or_else(|| SiftError::limit("drop file io size overflow", ""))?;
            let pos = (off as usize)
                .checked_mul(size_of::<u64>())
                .ok_or_else(|| SiftError::limit("drop file io offset overflow", ""))? as i64;
            let tr = guard(|| {
                if write {
                    pg_sys::FileWrite(fd, d.cast(), b, pos, pg_sys::WAIT_EVENT_BUFFILE_WRITE as u32)
                } else {
                    pg_sys::FileRead(fd, d.cast(), b, pos, pg_sys::WAIT_EVENT_BUFFILE_READ as u32)
                }
            })?;
            if tr as usize != b {
                let act = if write { "write" } else { "read" };
                return Err(SiftError::host_sqlstate(
                    pg_sys::ERRCODE_IO_ERROR as u32,
                    format!("could not {act} index drop events"),
                ));
            }
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_ks_drop_file_write_try(
    fd: i32,
    data: *const u64,
    n: usize,
    off: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ks_drop_file_io(fd, data.cast_mut(), n, off, true, err) }
}

pub(crate) unsafe fn sift_ks_drop_file_read_try(
    fd: i32,
    data: *mut u64,
    n: usize,
    off: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ks_drop_file_io(fd, data, n, off, false, err) }
}

pub(crate) unsafe fn sift_ks_note_drop_xid_try(xid: &mut u32, err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            *xid = guard(|| if pg_sys::IsSubTransaction() { pg_sys::GetCurrentTransactionId() } else { 0 })?;
            Ok(())
        })
    }
}

pub(crate) unsafe fn sift_ks_finish_drops_begin_try(err: &mut SiftErrBuf) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            guard(|| {
                pg_sys::PushActiveSnapshot(pg_sys::GetTransactionSnapshot());
                sift_pg_col::scope::tramps::sift_scope_journal_drop_unused();
            })?;
            Ok(())
        })
    }
}

pub(crate) struct KeyRun<'a> {
    pub rel: &'a HostRel,
    pub dict: &'a mut SiftCDict,
    pub pol: Option<&'a SiftCcPolicy>,
    pub header: &'a [u8; VRUN_HEAD_SIZE],
    pub bulk: bool,
    pub lo: u32,
    pub n: u32,
    pub old: &'a [CSiftSegEntry],
    pub format_minor: u8,
    pub meta_flag: u32,
}

pub(crate) fn write_run(
    KeyRun { rel, dict, pol, header, bulk, lo, n, old, format_minor, meta_flag }: KeyRun<'_>,
) -> Result<(), SiftError> {
    let nold = old.len() as i32;
    let index = rel;
    let rel_ptr = rel.as_ptr();
    unsafe {
        let mut out = sift_pg_col::common::init_strinfo()?;
        let res = (|| -> Result<(), SiftError> {
            let wt = host_out(ptr::null_mut(), |o, eb| {
                sift_pg_col::pg_prim::sift_cpg_wt_begin(&*rel_ptr, if bulk { 0 } else { 1 }, o, eb)
            })?;
            let gen_id = if bulk {
                1u64
            } else {
                host_out(1u64, |o, eb| sift_pg_col::pg_prim::sift_cpg_store_new_gen(&*rel_ptr, o, eb))?
            };
            let header_blk =
                write_segment(wt.cast(), dict, pol, header, &mut *(&raw mut out).cast(), bulk, gen_id, n, meta_flag)?;
            host_result!(sift_pg_col::pg_prim::sift_cpg_wt_finish(wt))?;
            let (mut ext_buf, mut nrel, mut old_gens) = (Vec::new(), 0i32, [0u64; 4]);
            let mut cur = true;
            if nold > 0 {
                ext_buf.resize((nold as usize) * 33, CSiftExtent { start: 0, nblocks: 0 });
                for (dst, entry) in old_gens.iter_mut().zip(old) {
                    *dst = entry.generation;
                }
                nrel = crate::ks::run_write::sift_rs_ks_collect_old_extents(
                    &*rel_ptr,
                    &old[..nold as usize],
                    &mut ext_buf,
                )? as i32;
                let _xid = guard(|| pg_sys::GetCurrentTransactionId())?;
                host_result!(sift_ks_lock_extend_try(&*rel_ptr))?;
                let snap = match KeyDirectory::read(index, false) {
                    Ok(snap) => snap,
                    Err(e) => {
                        sift_extension_unlock(rel_ptr);
                        return Err(e);
                    }
                };
                cur = crate::ks::run_write::sift_rs_ks_merge_current_check(snap.segments(), &old_gens[..nold as usize]);
            }
            let pub_res = if cur {
                publish_segment(
                    index,
                    if ext_buf.is_empty() { ptr::null_mut() } else { ext_buf.as_mut_ptr() },
                    nrel,
                    &old_gens,
                    nold,
                    gen_id,
                    header_blk,
                    format_minor,
                    n,
                    lo,
                    out.len as u32,
                )
            } else {
                guard(|| sift_wt_abort(&*wt.cast::<HostWriteTarget>())).map_err(SiftError::from)
            };
            if nold > 0 {
                sift_extension_unlock(rel_ptr);
            }
            pub_res
        })();
        pg_sys::pfree(out.data.cast());
        res
    }
}

unsafe fn write_segment(
    wt: *mut HostWriteTarget,
    dict: &mut SiftCDict,
    pol: Option<&SiftCcPolicy>,
    head: &[u8; VRUN_HEAD_SIZE],
    out: &mut CStringInfoData,
    bulk: bool,
    gen_id: u64,
    n: u32,
    flags: u32,
) -> Result<u32, SiftError> {
    unsafe {
        guard(|| pg_sys::appendBinaryStringInfo(ptr::from_mut(out).cast(), head.as_ptr().cast(), 32))?;
        let d = &mut *ptr::from_mut(dict).cast::<SiftCDictC>();
        d.packperm = true;
        let pol_c = pol.map(|p| &*ptr::from_ref(p).cast());
        sift_cdict_serialize(d, pol_c, DICT_LOOKUP, &mut *ptr::from_mut(out).cast())?;
        let blk = guard(|| {
            if bulk {
                sift_store_init_meta_ex(wt, 0.0, 0.0, 0, flags);
            }
            sift_wt_expect(wt, (out.len as u64) + (SIFT_RS_BLCKSZ as u64));
            let sw = sift_sw_begin(wt, gen_id);
            sift_sw_write(sw, out.data.cast(), out.len as usize);
            let mut next = 0i32;
            let ext = sift_sw_finish(sw, &mut next);
            let mut hdr = [0u8; KS_SEGHDR_EXTENTS_OFF];
            hdr[..8].copy_from_slice(&gen_id.to_ne_bytes());
            hdr[8..16].copy_from_slice(&u64::from(n).to_ne_bytes());
            sift_wt_write_seghdr(
                wt,
                hdr.as_ptr().cast::<SiftSegHeaderData>().cast(),
                ext.cast(),
                next as u32,
                ptr::null(),
                0,
            )
        })?;
        Ok(blk)
    }
}

unsafe fn publish_segment(
    rel: &HostRel,
    release: *mut CSiftExtent,
    nrelease: i32,
    old: &[u64; 4],
    nold: i32,
    gen_id: u64,
    blk: u32,
    format: u8,
    n: u32,
    lo: u32,
    bytes: u32,
) -> Result<(), SiftError> {
    let mut ed = KsDirEditArg {
        neu: CSiftSegEntry {
            generation: gen_id,
            header_blk: blk,
            kind: SIFT_SEG_VALRUN,
            format,
            ndocs: u64::from(n),
            sum_dl: u64::from(lo),
            bytes: u64::from(bytes),
            ..CSiftSegEntry::default()
        },
        old: *old,
        nold,
    };
    let chg = CSiftDirChange {
        fn_cb: Some(ks_dir_edit_cb),
        nadd: 1,
        arg: NonNull::new((&raw mut ed).cast()),
        release: NonNull::new(release.cast()),
        nrelease,
        ..CSiftDirChange::default()
    };
    try_dir_update(rel, &chg)
}
