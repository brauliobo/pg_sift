//! Visibility host, DSM/DSA segment, tablespace, and BM25 warning helpers ported from `postgres/rt/hooks.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::engine::{CSiftVis, SiftVisNextFn};
use sift_pg_base::guard::{opt_slice_mut, write_error};
use sift_pg_base::pg::error::pg_ereport;
use sift_pg_base::pg::{SqlState, pg_try_call};
use sift_pg_sys::pg as pg_sys;
use sift_pg_table::f2::ops_vtable::SiftTableFormatOps;

const HEAP_XMIN_COMMITTED: u16 = 0x0100;
const HEAP_XMIN_INVALID: u16 = 0x0200;
const HEAP_XMIN_FROZEN: u16 = HEAP_XMIN_COMMITTED | HEAP_XMIN_INVALID;
const HEAP_XMAX_INVALID: u16 = 0x0800;
const MAXALIGN_PAGE_HDR: usize = 24;
const READ_STREAM_DEFAULT: c_int = 0;
const CLASS_TBLSPC_RELFILENODE_INDEX_ID: pg_sys::Oid = 3455;
const ANUM_PG_CLASS_RELFILENODE: pg_sys::AttrNumber = 8;
const ANUM_PG_CLASS_RELTABLESPACE: pg_sys::AttrNumber = 9;
const BT_EQUAL_STRATEGY: u16 = 3;
const ERRCODE_INTERNAL_ERROR: SqlState = SqlState::new(b"XX000");
const ERRCODE_OBJECT_NOT_IN_PREREQ: c_int = 0x0700_0005;

#[cfg(feature = "testing")]
static TEST_MASKS: core::sync::atomic::AtomicI32 = core::sync::atomic::AtomicI32::new(0);

#[repr(C)]
struct SiftTblFetchHeader {
    base: pg_sys::IndexFetchTableData,
    ops: *const SiftTableFormatOps,
}

unsafe extern "C-unwind" {
    fn sift_tbl_ops(rel: pg_sys::Relation) -> *const SiftTableFormatOps;
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    static sift_test_vis_pause: c_int;
    static sift_test_vis_jitter_us: c_int;
}

fn write_err_status(res: Result<(), SiftError>, err: *mut SiftErrBuf) -> SiftStatus {
    match res {
        Ok(()) => SiftStatus::Ok,
        Err(e) => {
            // SAFETY: `err` is an optional caller-provided `SiftErrBuf` out-pointer.
            unsafe { write_error(err, &e) };
            e.status()
        }
    }
}

#[inline]
unsafe fn vis_vm_blocks(heap: pg_sys::Relation) -> u32 {
    // SAFETY: `heap` is an open PostgreSQL `Relation`.
    unsafe {
        let smgr = pg_sys::RelationGetSmgr(heap);
        if pg_sys::smgrexists(smgr, pg_sys::ForkNumber::VISIBILITYMAP_FORKNUM) {
            pg_sys::smgrnblocks(smgr, pg_sys::ForkNumber::VISIBILITYMAP_FORKNUM)
        } else {
            0
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_vis_nblocks(heap: pg_sys::Relation) -> pg_sys::BlockNumber {
    // SAFETY: `heap` is an open PostgreSQL `Relation`.
    unsafe {
        if crate::crt::host::pg_syms::sift_tbl_is_table(heap.cast()) {
            let ops = &*sift_tbl_ops(heap);
            ops.nvblocks.map_or(0, |f| f(heap.cast::<HostRel>().as_ref()) as pg_sys::BlockNumber)
        } else {
            pg_sys::RelationGetNumberOfBlocks(heap)
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_relid(heap: *mut c_void) -> u32 {
    // SAFETY: `heap` is an open PostgreSQL `Relation`.
    unsafe { (*heap.cast::<pg_sys::RelationData>()).rd_id }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_nblocks(heap: *mut c_void, out: *mut u32, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        *out = sift_vis_nblocks(heap.cast());
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_vm_nblocks(
    heap: *mut c_void,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        *out = vis_vm_blocks(heap.cast());
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_read_vm_buf(
    heap: *mut c_void,
    mapblk: u32,
    out_buf: *mut i32,
    out_contents: *mut *const u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: output pointers are caller-provided.
    unsafe {
        *out_buf = 0;
        *out_contents = ptr::null();
    }
    let res = pg_try_call(|| unsafe {
        let buf = pg_sys::ReadBufferExtended(
            heap.cast(),
            pg_sys::ForkNumber::VISIBILITYMAP_FORKNUM,
            mapblk,
            pg_sys::ReadBufferMode::RBM_ZERO_ON_ERROR,
            ptr::null_mut(),
        );
        *out_contents = pg_sys::BufferGetPage(buf).byte_add(MAXALIGN_PAGE_HDR).cast();
        *out_buf = buf;
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_buf_contents(buf: i32) -> *const u8 {
    // SAFETY: `buf` is a pinned PostgreSQL buffer.
    unsafe { pg_sys::BufferGetPage(buf).byte_add(MAXALIGN_PAGE_HDR).cast() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_begin(
    heap: *mut c_void,
    snapshot: *mut c_void,
    out_use_vm: *mut bool,
    out_mcxt: *mut *mut c_void,
    out_fetch: *mut *mut c_void,
    out_heap_nblocks: *mut u32,
    out_vm_nblocks: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        #[cfg(feature = "testing")]
        TEST_MASKS.store(0, Ordering::Relaxed);
        let snap = &*snapshot.cast::<pg_sys::SnapshotData>();
        *out_use_vm = snap.snapshot_type == pg_sys::SnapshotType::SNAPSHOT_MVCC;
        *out_mcxt = pg_sys::CurrentMemoryContext.cast();
        *out_fetch = pg_sys::table_index_fetch_begin(heap.cast()).cast();
        *out_heap_nblocks = sift_vis_nblocks(heap.cast());
        *out_vm_nblocks = vis_vm_blocks(heap.cast());
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_dir_check(
    index: *mut c_void,
    dirbuf_inout: *mut i32,
    dir_version: u32,
    out_moved: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let buf = if *dirbuf_inout != INVALID_BUFFER {
            *dirbuf_inout
        } else {
            sift_pg_f1::store::directory_exports::sift_dir_pin(index.cast())
        };
        *out_moved = sift_pg_f1::store::directory_exports::sift_dir_version_peek(buf) != dir_version;
        *dirbuf_inout = buf;
    });
    write_err_status(res, err)
}

unsafe extern "C-unwind" fn stream_next_cb(
    _st: *mut pg_sys::ReadStream,
    arg: *mut c_void,
    pb: *mut c_void,
) -> pg_sys::BlockNumber {
    let mut blk = INVALID_BLOCK_NUMBER;
    let mut seq = 0u64;
    let mut eb = SiftErrBuf::zero();
    // SAFETY: `arg` is a live `CSiftVis` pointer and `pb` holds a `u64` per-buffer data slot.
    unsafe {
        let status = crate::csys::vis::sift_rs_vis_stream_next(
            arg.cast::<CSiftVis>().as_mut(),
            Some(&mut blk),
            Some(&mut seq),
            Some(&mut eb),
        );
        if status != SiftStatus::Ok {
            let err = sift_pg_base::guard::err_from_buf(status, &eb);
            pg_ereport(pg_sys::ERROR, ERRCODE_INTERNAL_ERROR, &err.to_string(), None);
        }
        if blk != INVALID_BLOCK_NUMBER {
            *pb.cast::<u64>() = seq;
        }
    }
    blk
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_stream_begin(
    v: *mut CSiftVis,
    out_stream: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        *out_stream = pg_sys::read_stream_begin_relation(
            READ_STREAM_DEFAULT,
            ptr::null_mut(),
            (*v).heap.cast(),
            pg_sys::ForkNumber::MAIN_FORKNUM,
            Some(stream_next_cb),
            v.cast(),
            core::mem::size_of::<u64>(),
        )
        .cast();
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_stream_next_buf(
    stream: *mut c_void,
    out_buf: *mut i32,
    out_seq: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: output pointers are caller-provided.
    unsafe {
        *out_buf = 0;
        *out_seq = 0;
    }
    let res = pg_try_call(|| unsafe {
        let mut seqp = ptr::null_mut();
        let buf = pg_sys::read_stream_next_buffer(stream.cast(), &raw mut seqp);
        *out_buf = buf;
        *out_seq = if buf != INVALID_BUFFER && !seqp.is_null() { *seqp.cast::<u64>() } else { 0 };
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_table_filter_page(
    fetch: *mut c_void,
    snapshot: *mut c_void,
    blk: u32,
    offmask: *mut u64,
    out_left: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let hdr = &*fetch.cast::<SiftTblFetchHeader>();
        let ops = &*hdr.ops;
        *out_left = ops.filter_page.map_or(0, |f| f(fetch.cast(), snapshot.cast(), blk, offmask));
    });
    write_err_status(res, err)
}

#[inline(always)]
unsafe fn vis_row_ok(
    v: &CSiftVis,
    buf: pg_sys::Buffer,
    page: *mut c_char,
    maxoff: pg_sys::OffsetNumber,
    quick: bool,
    blk: pg_sys::BlockNumber,
    off: pg_sys::OffsetNumber,
) -> bool {
    // SAFETY: `page` is share-locked and `v.heap` / `v.snapshot` are live.
    unsafe {
        if quick && off >= pg_sys::FirstOffsetNumber as u16 && off <= maxoff {
            let lp = pg_sys::PageGetItemId(page, off);
            if pg_sys::ItemIdIsNormal(&*lp) {
                let th = &*pg_sys::PageGetItem(page, lp).cast::<pg_sys::HeapTupleHeaderData>();
                let mask = th.t_infomask;
                if (mask & HEAP_XMAX_INVALID) != 0 && (mask & HEAP_XMIN_COMMITTED) != 0 {
                    let frozen = (mask & HEAP_XMIN_FROZEN) == HEAP_XMIN_FROZEN;
                    let xmin = th.t_choice.t_heap.t_xmin;
                    let snap_xmin = (*v.snapshot.cast::<pg_sys::SnapshotData>()).xmin;
                    if frozen || (xmin.wrapping_sub(snap_xmin) as i32) < 0 {
                        return true;
                    }
                }
            }
        }
        let mut tid = MaybeUninit::<pg_sys::ItemPointerData>::zeroed().assume_init();
        pg_sys::ItemPointerSet(&mut tid, blk, off);
        let mut tup = MaybeUninit::<pg_sys::HeapTupleData>::zeroed().assume_init();
        let mut all_dead = false;
        pg_sys::heap_hot_search_buffer(
            &raw mut tid,
            v.heap.cast(),
            buf,
            v.snapshot.cast(),
            &raw mut tup,
            &raw mut all_dead,
            true,
        )
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_heap_filter_page(
    v: *mut CSiftVis,
    blk: u32,
    buf_in: i32,
    full_scan: bool,
    out_vis_words: *mut u64,
    offmask: *mut u64,
    out_left: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out_left` is caller-provided.
    unsafe { *out_left = 0 };
    let res = pg_try_call(|| unsafe {
        let vis = &mut *v;
        let buf = if buf_in != INVALID_BUFFER { buf_in } else { pg_sys::ReadBuffer(vis.heap.cast(), blk) };
        let got_blk = pg_sys::BufferGetBlockNumber(buf);
        if got_blk != blk {
            pg_ereport(
                pg_sys::ERROR,
                ERRCODE_INTERNAL_ERROR,
                &format!("sift: the heap page stream is out of step (block {got_blk}, expected {blk})"),
                None,
            );
        }
        let snap = &*vis.snapshot.cast::<pg_sys::SnapshotData>();
        let quick = snap.snapshot_type == pg_sys::SnapshotType::SNAPSHOT_MVCC && !pg_sys::IsolationIsSerializable();
        pg_sys::LockBuffer(buf, pg_sys::BufferLockMode::BUFFER_LOCK_SHARE);
        let page = pg_sys::BufferGetPage(buf);
        let maxoff = pg_sys::PageGetMaxOffsetNumber(page);
        vis.heap_pages += 1;
        let mut left: c_int = 0;
        if full_scan {
            let words = opt_slice_mut(out_vis_words, SIFT_OFFMASK_WORDS);
            words.fill(0);
            let limit = maxoff.min((SIFT_OFFMASK_WORDS * 64) as u16);
            for off in (pg_sys::FirstOffsetNumber as u16)..=limit {
                if vis_row_ok(vis, buf, page, maxoff, quick, blk, off) {
                    let idx = usize::from(off - 1);
                    words[idx / 64] |= 1u64 << (idx % 64);
                }
            }
        } else {
            let mask_words = opt_slice_mut(offmask, SIFT_OFFMASK_WORDS);
            for (wd, word) in mask_words.iter_mut().enumerate() {
                let mut m = *word;
                while m != 0 {
                    let bit = m.trailing_zeros();
                    let off = (wd * 64) as u16 + (bit as u16) + 1;
                    if vis_row_ok(vis, buf, page, maxoff, quick, blk, off) {
                        left += 1;
                    } else {
                        *word &= !(1u64 << bit);
                    }
                    m &= m - 1;
                }
            }
        }
        pg_sys::UnlockReleaseBuffer(buf);
        *out_left = left;
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_fetch_tuple(
    fetch: *mut c_void,
    tid: *mut c_void,
    snapshot: *mut c_void,
    slot: *mut c_void,
    out_ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let mut again = false;
        let mut dead = false;
        *out_ok = pg_sys::table_index_fetch_tuple(
            fetch.cast(),
            tid.cast(),
            snapshot.cast(),
            slot.cast(),
            &raw mut again,
            &raw mut dead,
        );
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_call_next(
    next: SiftVisNextFn,
    arg: *mut c_void,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        *out_blk = next(arg);
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_fetch_reset(fetch: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let scan = fetch.cast::<pg_sys::IndexFetchTableData>();
        if let Some(reset) = (*(*(*scan).rel).rd_tableam).index_fetch_reset {
            reset(scan);
        }
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vis_host_fetch_end(fetch: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    let res = pg_try_call(|| unsafe { pg_sys::table_index_fetch_end(fetch.cast()) });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_visibility_gate(err: *mut SiftErrBuf) -> SiftStatus {
    #[cfg(feature = "testing")]
    {
        let res = pg_try_call(|| unsafe {
            if sift_test_vis_pause > 0 && TEST_MASKS.fetch_add(1, Ordering::Relaxed) + 1 == sift_test_vis_pause {
                crate::crt::host::hooks_pg::sift_test_wait(1);
            }
            if sift_test_vis_jitter_us > 0 {
                let us = crate::crt::host::pg_syms::pg_prng_uint64_range(
                    (&raw mut crate::crt::host::pg_syms::pg_global_prng_state).cast(),
                    0,
                    sift_test_vis_jitter_us as u64,
                );
                pg_sys::pg_usleep(us as core::ffi::c_long);
            }
        });
        write_err_status(res, err)
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = err;
        SiftStatus::Ok
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_tablespace(
    arg_u321: u32,
    arg_b0: *mut bool,
    arg_u322: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let spc = if arg_u321 == pg_sys::MyDatabaseTableSpace { pg_sys::InvalidOid } else { arg_u321 };
        *arg_b0 = pg_sys::RelidByRelfilenumber(spc, arg_u322) != pg_sys::InvalidOid;
        if !*arg_b0 {
            let pc = pg_sys::table_open(pg_sys::RelationRelationId, pg_sys::AccessShareLock);
            let mut sk = MaybeUninit::<[pg_sys::ScanKeyData; 2]>::zeroed().assume_init();
            pg_sys::ScanKeyInit(
                &raw mut sk[0],
                ANUM_PG_CLASS_RELTABLESPACE,
                BT_EQUAL_STRATEGY,
                pg_sys::F_OIDEQ,
                spc as pg_sys::Datum,
            );
            pg_sys::ScanKeyInit(
                &raw mut sk[1],
                ANUM_PG_CLASS_RELFILENODE,
                BT_EQUAL_STRATEGY,
                pg_sys::F_OIDEQ,
                arg_u322 as pg_sys::Datum,
            );
            let sc = pg_sys::systable_beginscan(
                pc,
                CLASS_TBLSPC_RELFILENODE_INDEX_ID,
                true,
                ptr::null_mut(),
                2,
                sk.as_mut_ptr(),
            );
            *arg_b0 = !pg_sys::systable_getnext(sc).is_null();
            pg_sys::systable_endscan(sc);
            pg_sys::table_close(pc, pg_sys::AccessShareLock);
        }
    });
    write_err_status(res, err)
}

unsafe extern "C-unwind" fn release_users(_s: *mut pg_sys::dsm_segment, u: pg_sys::Datum) {
    // SAFETY: `u` is a pointer to an atomic `u32` user counter in shared memory.
    unsafe {
        (*(u as *const AtomicU32)).fetch_sub(1, Ordering::SeqCst);
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_segment_open(
    arg_b0: bool,
    arg_i320: i32,
    arg_u320: u32,
    arg_p0: *mut c_void,
    arg_u640: u64,
    arg_p4: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: restores `CurrentMemoryContext` on both normal and error paths.
    let old = unsafe { pg_sys::CurrentMemoryContext };
    let res = pg_try_call(|| unsafe {
        if arg_b0 {
            pg_sys::CurrentMemoryContext = pg_sys::TopMemoryContext;
        }
        let seg = if arg_i320 == 0 {
            let s = pg_sys::dsm_attach(arg_u320);
            if s.is_null() {
                let name =
                    if arg_p0.is_null() { "" } else { core::ffi::CStr::from_ptr(arg_p0.cast()).to_str().unwrap_or("") };
                pg_ereport(
                    pg_sys::ERROR,
                    ERRCODE_INTERNAL_ERROR,
                    &format!("sift: the pinned shared table {name} is gone"),
                    None,
                );
            }
            s
        } else {
            pg_sys::dsm_create(arg_u640 as pg_sys::Size, 0)
        };
        pg_sys::dsm_pin_mapping(seg);
        *arg_p4 = seg.cast();
    });
    if arg_b0 {
        // SAFETY: restores the saved memory context.
        unsafe { pg_sys::CurrentMemoryContext = old };
    }
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_segment_pin(
    arg_b0: bool,
    arg_p4: *mut c_void,
    arg_p1: *mut c_void,
    arg_p2: *mut c_void,
    arg_b1: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { pg_sys::CurrentMemoryContext };
    let res = pg_try_call(|| unsafe {
        if arg_b0 {
            pg_sys::CurrentMemoryContext = pg_sys::TopMemoryContext;
        }
        let seg = arg_p4.cast::<pg_sys::dsm_segment>();
        if !arg_p1.is_null() {
            let addr = pg_sys::dsm_segment_address(seg);
            pg_sys::dsm_init_call(arg_p1, addr);
        } else {
            pg_sys::on_dsm_detach(seg, Some(release_users), arg_p2 as pg_sys::Datum);
            pg_sys::dsm_pin_mapping(seg);
            (*arg_p2.cast::<AtomicU32>()).fetch_add(1, Ordering::SeqCst);
            if arg_b1 {
                pg_sys::dsm_pin_segment(seg);
            }
        }
    });
    if arg_b0 {
        // SAFETY: restores the saved memory context.
        unsafe { pg_sys::CurrentMemoryContext = old };
    }
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_entry_pg_area_attach(
    arg_u320: u32,
    arg_p0: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        let seg = pg_sys::dsm_attach(arg_u320);
        let addr = pg_sys::dsm_segment_address(seg) as usize;
        let align = pg_sys::PG_CACHE_LINE_SIZE as usize;
        let aligned = (addr + align - 1) & !(align - 1);
        let ah = *(aligned as *const u32);
        pg_sys::dsm_detach(seg);
        *arg_p0 = if ah == pg_sys::DSA_HANDLE_INVALID { ptr::null_mut() } else { pg_sys::dsa_attach(ah) };
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_pg_warn_failure(
    kind: *const c_char,
    name: *const c_char,
    index: pg_sys::Relation,
    error: *mut pg_sys::ErrorData,
    damaged: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        if pg_sys::errstart(pg_sys::WARNING, ptr::null()) {
            if damaged {
                pg_sys::errcode(ERRCODE_OBJECT_NOT_IN_PREREQ);
                pg_sys::errmsg_internal(c"%s index \"%s\" is quarantined; maintenance stopped".as_ptr(), kind, name);
                if !index.is_null() {
                    let ident = crate::crt::host::memory_transactions::sift_index_ident(index.cast());
                    pg_sys::errhint(
                        c"Queries and maintenance run without it. Rebuild online: REINDEX INDEX CONCURRENTLY %s;"
                            .as_ptr(),
                        ident,
                    );
                }
            } else {
                pg_sys::errcode((*error).sqlerrcode);
                pg_sys::errmsg_internal(
                    c"%s index \"%s\": maintenance failed: %s".as_ptr(),
                    kind,
                    name,
                    (*error).message,
                );
                pg_sys::errdetail(c"It is retried later, after a growing delay.".as_ptr());
                if !index.is_null() {
                    let ident = crate::crt::host::memory_transactions::sift_index_ident(index.cast());
                    let q1 = pg_sys::quote_literal_cstr(ident);
                    let q2 = pg_sys::quote_literal_cstr(ident);
                    pg_sys::errhint(
                        c"Inspect SELECT * FROM sift.health(%s); or retry with SELECT sift.merge(%s);".as_ptr(),
                        q1,
                        q2,
                    );
                }
            }
            pg_sys::errfinish(c"vis_pg.rs".as_ptr(), 0, c"bm25_pg_warn_failure".as_ptr());
        }
    });
    write_err_status(res, err)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn bm25_pg_warn_exhausted(
    index: pg_sys::Relation,
    bytes: u64,
    count: i64,
    total: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let res = pg_try_call(|| unsafe {
        if pg_sys::errstart(pg_sys::WARNING, ptr::null()) {
            let relname = (*(*index).rd_rel).relname.data.as_ptr();
            pg_sys::errmsg_internal(
                c"sift index \"%s\" merge exhausted: %d/%d segments irreducible under the merge size cap (%llu B)"
                    .as_ptr(),
                relname,
                count as c_int,
                total as c_int,
                bytes as core::ffi::c_ulonglong,
            );
            pg_sys::errdetail(
                c"Remaining directory entries exceed the merge pressure threshold, but no pair fits within the merge size cap.".as_ptr(),
            );
            pg_sys::errhint(
                c"Run VACUUM to reclaim dead documents, raise temp_file_limit if set, or REINDEX the index.".as_ptr(),
            );
            pg_sys::errfinish(c"vis_pg.rs".as_ptr(), 0, c"bm25_pg_warn_exhausted".as_ptr());
        }
    });
    write_err_status(res, err)
}
